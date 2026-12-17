//! One explicitly opened, never-started local outbox for a saved chat.
//! The parent supplies the exact mounted selection and its existing owner.

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Role, Task, Window, WindowId, div,
    prelude::*, px, rgb,
};
use wasabi_application::{
    local_workspace::{
        SelectionTicket,
        bridge::{PendingQueueRequests, ReplyClosed, SubmitError, WorkspaceStop},
        pending_queue::{CancelledLocal, PAGE_SIZE, QueueChoice, QueueCursor, QueuedPage},
    },
    outbox::{self, OutboxError},
};

use crate::Palette;

pub(crate) struct LocalOutboxClosed;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Loading,
    Review(usize),
    Cancelling(usize),
    Retired,
}

#[derive(Clone, Copy)]
enum Action {
    Close,
    Refresh,
    Next,
    Review(usize),
    KeepQueued,
    ConfirmCancel,
}

/// A single private foreground pane, not an outbox dispatcher or worker.
/// Retire it before detaching the selected thread, switching or locking.
/// Closing discards this view's pending reply; an already admitted local
/// transaction can settle, but cannot report to another view.
pub(crate) struct LocalOutboxView {
    selected: SelectionTicket,
    requests: PendingQueueRequests,
    stop: WorkspaceStop,
    window: WindowId,
    phase: Phase,
    serial: u64,
    page: Option<QueuedPage>,
    hidden: [bool; PAGE_SIZE],
    message: Option<&'static str>,
    task: Option<Task<()>>,
    close: FocusHandle,
    refresh: FocusHandle,
    next: FocusHandle,
    keep: FocusHandle,
    confirm: FocusHandle,
    rows: [FocusHandle; PAGE_SIZE],
}

impl EventEmitter<LocalOutboxClosed> for LocalOutboxView {}

impl LocalOutboxView {
    /// Invoke only from the parent's explicit Local outbox action for the
    /// current saved chat. It starts exactly one first-page read, never a
    /// cancellation and never a read merely because a thread was selected.
    pub(crate) fn open(
        selected: SelectionTicket,
        requests: PendingQueueRequests,
        stop: WorkspaceStop,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        if stop.is_requested() || !selected.is_current() {
            return None;
        }
        let id = window.window_handle().window_id();
        let view = cx.new(|cx| Self {
            selected,
            requests,
            stop,
            window: id,
            phase: Phase::Idle,
            serial: 0,
            page: None,
            hidden: [false; PAGE_SIZE],
            message: None,
            task: None,
            close: cx.focus_handle().tab_stop(true),
            refresh: cx.focus_handle().tab_stop(true),
            next: cx.focus_handle().tab_stop(true),
            keep: cx.focus_handle().tab_stop(true),
            confirm: cx.focus_handle().tab_stop(true),
            rows: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
        });
        let accepted = view.update(cx, |view, cx| {
            if !view.is_current(window) {
                return false;
            }
            view.load(None, window, cx);
            window.focus(&view.close, cx);
            true
        });
        accepted.then_some(view)
    }

    pub(crate) fn is_current(&self, window: &Window) -> bool {
        self.window == window.window_handle().window_id()
            && self.phase != Phase::Retired
            && self.selected.is_current()
            && !self.stop.is_requested()
    }

    pub(crate) fn retire(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Retired;
        self.page = None;
        self.hidden.fill(false);
        self.message = None;
        self.task = None;
        cx.notify();
    }

    fn advance(&mut self, phase: Phase, cx: &mut Context<Self>) -> Option<u64> {
        let Some(serial) = self.serial.checked_add(1) else {
            self.retire(cx);
            return None;
        };
        self.serial = serial;
        self.phase = phase;
        cx.notify();
        Some(serial)
    }

    fn choose(&mut self, stamp: u64, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if stamp != self.serial || !self.is_current(window) {
            return;
        }
        match (self.phase, action) {
            (_, Action::Close) => {
                self.retire(cx);
                cx.emit(LocalOutboxClosed);
            }
            (Phase::Idle, Action::Refresh) => self.load(None, window, cx),
            (Phase::Idle, Action::Next) => {
                if let Some(after) = self.page.as_ref().and_then(|p| p.next_for(&self.selected)) {
                    self.load(Some(after), window, cx);
                }
            }
            (Phase::Idle, Action::Review(index)) if self.choice(index).is_some() => {
                self.message = None;
                if self.advance(Phase::Review(index), cx).is_some() {
                    // The focused default preserves the item. Confirmation
                    // needs a fresh action on the separate destructive control.
                    window.focus(&self.keep, cx);
                }
            }
            (Phase::Review(index), Action::KeepQueued) => {
                if self.advance(Phase::Idle, cx).is_some() {
                    window.focus(&self.rows[index], cx);
                }
            }
            (Phase::Review(index), Action::ConfirmCancel) => self.cancel(index, window, cx),
            _ => {}
        }
    }

    fn load(&mut self, after: Option<QueueCursor>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(stamp) = self.advance(Phase::Loading, cx) else {
            return;
        };
        self.message = None;
        let pending = match self.requests.try_list(self.selected.clone(), after.clone()) {
            Ok(pending) => pending,
            Err(error) => {
                self.message = Some(match error {
                    SubmitError::Busy => "The local outbox is busy. Refresh to try again.",
                    SubmitError::Closed => "The local outbox isn’t available.",
                });
                let _ = self.advance(Phase::Idle, cx);
                return;
            }
        };
        self.page = None;
        self.hidden.fill(false);
        self.task = Some(cx.spawn_in(window, async move |weak, cx| {
            let reply = pending.await;
            let _ = weak.update_in(cx, |view, window, cx| {
                if !view.finish(stamp, Phase::Loading, window, cx) {
                    return;
                }
                match reply {
                    Ok(Ok(page)) if page.matches_request(&view.selected, after.as_ref()) => {
                        view.page = Some(page);
                    }
                    Ok(Err(OutboxError::StaleScope)) => {
                        view.message =
                            Some("This saved chat’s local outbox is no longer available.");
                    }
                    _ => {
                        view.message =
                            Some("Couldn’t read this local outbox. Refresh to try again.");
                    }
                }
            });
        }));
    }

    fn choice(&self, index: usize) -> Option<&QueueChoice> {
        if *self.hidden.get(index)? {
            return None;
        }
        self.page
            .as_ref()?
            .rows_for(&self.selected)
            .get(index)?
            .choice_for(&self.selected)
    }

    fn cancel(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = self.choice(index).cloned() else {
            return;
        };
        let phase = Phase::Cancelling(index);
        let Some(stamp) = self.advance(phase, cx) else {
            return;
        };
        let pending = match self
            .requests
            .try_cancel(self.selected.clone(), choice.clone())
        {
            Ok(pending) => pending,
            Err(error) => {
                self.message = Some(match error {
                    SubmitError::Busy => "The local outbox is busy. No cancellation was requested.",
                    SubmitError::Closed => {
                        "The local outbox closed before requesting cancellation."
                    }
                });
                let _ = self.advance(Phase::Idle, cx);
                window.focus(&self.refresh, cx);
                return;
            }
        };
        window.focus(&self.close, cx);
        self.task = Some(cx.spawn_in(window, async move |weak, cx| {
            let reply = pending.await;
            let _ = weak.update_in(cx, |view, window, cx| {
                if view.finish(stamp, phase, window, cx) {
                    view.cancelled(index, &choice, reply);
                    window.focus(&view.refresh, cx);
                }
            });
        }));
    }

    fn finish(
        &mut self,
        stamp: u64,
        phase: Phase,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.window != window.window_handle().window_id()
            || stamp != self.serial
            || phase != self.phase
        {
            return false;
        }
        if !self.is_current(window) {
            self.retire(cx);
            return false;
        }
        self.task = None;
        self.advance(Phase::Idle, cx).is_some()
    }

    fn cancelled(
        &mut self,
        index: usize,
        original: &QueueChoice,
        reply: Result<outbox::Result<CancelledLocal>, ReplyClosed>,
    ) {
        self.message = Some(match reply {
            Ok(Ok(receipt)) if receipt.matches(&self.selected, original) => {
                self.hidden[index] = true;
                "Cancelled in the local outbox before it started."
            }
            Ok(Err(OutboxError::NotCancellable)) => {
                self.hidden[index] = true;
                "This item is no longer eligible for local cancellation."
            }
            Ok(Err(OutboxError::StaleScope)) => {
                self.page = None;
                "This saved chat’s local outbox is no longer available."
            }
            _ => {
                self.page = None;
                "Cancellation couldn’t be confirmed. Refresh to check the local outbox."
            }
        });
    }

    fn button(
        &self,
        id: (&'static str, usize),
        label: &'static str,
        action: Action,
        focus: &FocusHandle,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let stamp = self.serial;
        let accent = palette.accent;
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .track_focus(focus)
            .cursor_pointer()
            .rounded_md()
            .border_1()
            .border_color(rgb(palette.border))
            .focus_visible(move |style| style.border_color(rgb(accent)))
            .px_2()
            .py_1()
            .text_sm()
            .child(label)
            .on_click(
                cx.listener(move |view, _, window, cx| view.choose(stamp, action, window, cx)),
            )
            .into_any_element()
    }

    fn body(&self, palette: &Palette, cx: &Context<Self>) -> AnyElement {
        let status = |label| div().text_sm().text_color(rgb(palette.muted)).child(label);
        match self.phase {
            Phase::Loading => status("Reading this chat’s local outbox…").into_any_element(),
            Phase::Cancelling(_) => {
                status("Cancelling the selected local item…").into_any_element()
            }
            Phase::Review(index) => {
                let Some(body) = self.page.as_ref().and_then(|page| {
                    page.rows_for(&self.selected)
                        .get(index)?
                        .body_for(&self.selected)
                }) else {
                    return status("This saved item is no longer available.").into_any_element();
                };
                div()
                    .id("review-local-cancellation")
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().child("Cancel this queued item?"))
                    .child(status(
                        "This stops only the selected item if it hasn’t started. It doesn’t delete a message on WhatsApp.",
                    ))
                    .child(
                        div()
                            .id("review-local-cancellation-text")
                            .max_h(px(240.))
                            .overflow_y_scroll()
                            .px_2()
                            .py_2()
                            .child(body.as_str().to_owned()),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.button(
                                ("keep-local-queue-item", 0),
                                "Keep queued",
                                Action::KeepQueued,
                                &self.keep,
                                palette,
                                cx,
                            ))
                            .child(self.button(
                                ("confirm-local-queue-cancel", 0),
                                "Cancel queued item",
                                Action::ConfirmCancel,
                                &self.confirm,
                                palette,
                                cx,
                            )),
                    )
                    .into_any_element()
            }
            Phase::Idle => {
                let mut list = div()
                    .id("local-outbox-items")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll();
                let Some(page) = self
                    .page
                    .as_ref()
                    .filter(|p| p.is_current_for(&self.selected))
                else {
                    return list.into_any_element();
                };
                let mut any = false;
                for (index, row) in page.rows_for(&self.selected).iter().enumerate() {
                    if self.hidden[index] {
                        continue;
                    }
                    let Some(body) = row.body_for(&self.selected) else {
                        continue;
                    };
                    any = true;
                    list = list.child(
                        div()
                            .id(("local-outbox-item", index))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .px_2()
                            .py_2()
                            .border_b_1()
                            .border_color(rgb(palette.border))
                            .child(status("Not started"))
                            .child(div().text_sm().child(body.as_str().to_owned()))
                            .child(div().flex().child(self.button(
                                ("review-local-queue-cancel", index),
                                "Review cancellation",
                                Action::Review(index),
                                &self.rows[index],
                                palette,
                                cx,
                            ))),
                    );
                }
                if !any {
                    list = list.child(status("Nothing waiting to start on this page."));
                }
                list.into_any_element()
            }
            Phase::Retired => div().into_any_element(),
        }
    }
}

impl Render for LocalOutboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_current(window) {
            if self.window == window.window_handle().window_id() && self.phase != Phase::Retired {
                self.retire(cx);
            }
            return div();
        }
        let palette = Palette::for_window(window);
        let panel = div()
            .flex()
            .flex_col()
            .size_full()
            .min_h(px(0.))
            .gap_2()
            .p_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().child("Local outbox"))
                    .child(self.button(
                        ("close-local-outbox", 0),
                        "Close",
                        Action::Close,
                        &self.close,
                        &palette,
                        cx,
                    )),
            )
            .child(
                div().text_sm().text_color(rgb(palette.muted)).child(
                    "Only not-started items for this chat. Items that started or have an unknown outcome aren’t shown.",
                ),
            )
            .when_some(self.message, |panel, message| {
                panel.child(div().text_sm().child(message))
            })
            .child(self.body(&palette, cx))
            .when(self.phase == Phase::Idle, |panel| {
                let has_next = self
                    .page
                    .as_ref()
                    .and_then(|page| page.next_for(&self.selected))
                    .is_some();
                panel.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.button(
                            ("refresh-local-outbox", 0),
                            "Refresh from first page",
                            Action::Refresh,
                            &self.refresh,
                            &palette,
                            cx,
                        ))
                        .when(has_next, |footer| {
                            footer.child(self.button(
                                ("next-local-outbox-page", 0),
                                "Next page",
                                Action::Next,
                                &self.next,
                                &palette,
                                cx,
                            ))
                        }),
                )
            });
        if self.is_current(window) {
            panel
        } else {
            self.retire(cx);
            div()
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
