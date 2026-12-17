//! Confirmation for one deliberate navigation away from an edited draft.
//! This only guards Back and Inbox Open. Lock/retirement always clears.

use gpui::{Context, Div, Entity, EntityId, FocusHandle, Window, WindowId};
use wasabi_application::desktop::DesktopRevision;

use crate::{
    WorkspaceView,
    composer::workspace_draft::{DraftDepartureChoice, DraftDepartureKind, DraftDepartureReview},
    saved_inbox::{InboxAction, InboxRequest, SavedInboxNavigator},
};

enum ExitTarget {
    Back,
    Open {
        navigator: Entity<SavedInboxNavigator>,
        request: InboxRequest,
    },
}

pub(crate) struct PendingDeparture {
    serial: u64,
    viewport: EntityId,
    window: WindowId,
    revision: DesktopRevision,
    target: ExitTarget,
    review: DraftDepartureReview,
    keep_focus: FocusHandle,
    discard_focus: FocusHandle,
}

impl PendingDeparture {
    fn matches_view(&self, view: &WorkspaceView, window: &Window) -> bool {
        self.window == window.window_handle().window_id()
            && self.revision == view.snapshot.revision
            && view
                .saved_thread
                .as_ref()
                .is_some_and(|thread| thread.entity_id() == self.viewport)
    }

    fn controls_rendered(&self, window: &Window) -> bool {
        self.keep_focus.is_rendered(window) && self.discard_focus.is_rendered(window)
    }

    fn owns_open(&self, navigator: &Entity<SavedInboxNavigator>, event: &InboxRequest) -> bool {
        matches!(&self.target, ExitTarget::Open { navigator: original, request }
            if original.entity_id() == navigator.entity_id() && request.id == event.id)
    }

    fn cancel(self, cx: &mut Context<WorkspaceView>) {
        if let ExitTarget::Open { navigator, request } = self.target {
            navigator.update(cx, |list, cx| list.cancel(request.id, cx));
        }
    }
}

impl WorkspaceView {
    pub(crate) fn request_saved_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_local_outbox(window, cx) {
            return;
        }
        if self.draft_departure.is_some() {
            return;
        }
        if !self.review_draft_departure(ExitTarget::Back, window, cx) {
            self.finish_saved_back(window, cx);
        }
    }

    fn finish_saved_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_saved_thread(cx);
        if let Some(inbox) = &self.saved_inbox {
            inbox
                .navigator
                .update(cx, |list, cx| list.focus_rows(window, cx));
        }
    }

    // True means no request may be posted to the application owner yet.
    pub(crate) fn defer_inbox_open(
        &mut self,
        navigator: &Entity<SavedInboxNavigator>,
        event: &InboxRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(open) = &self.draft_departure {
            if !open.owns_open(navigator, event) {
                navigator.update(cx, |list, cx| list.cancel(event.id, cx));
            }
            return true;
        }
        matches!(&event.action, InboxAction::Open(_))
            && self.review_draft_departure(
                ExitTarget::Open {
                    navigator: navigator.clone(),
                    request: event.clone(),
                },
                window,
                cx,
            )
    }

    fn review_draft_departure(
        &mut self,
        target: ExitTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(thread) = self.saved_thread.as_ref() else {
            return false;
        };
        let Some(review) = self
            .saved_draft
            .as_ref()
            .and_then(|draft| draft.departure_review(cx))
        else {
            return false;
        };
        if review.kind() == DraftDepartureKind::Composing
            || self
                .saved_draft
                .as_ref()
                .is_some_and(|draft| draft.owns_marked_input(window, cx))
        {
            // Keep the input mounted and do not turn an IME focus transition
            // into an implicit cancellation under a warning panel.
            if let ExitTarget::Open { navigator, request } = target {
                navigator.update(cx, |list, cx| list.cancel(request.id, cx));
            }
            self.finish_composing_notice = true;
            self.restore_draft_focus(window, cx);
            cx.notify();
            return true;
        }
        self.finish_composing_notice = false;
        let Some(serial) = self.draft_departure_serial.checked_add(1) else {
            if let ExitTarget::Open { navigator, request } = target {
                navigator.update(cx, |list, cx| list.cancel(request.id, cx));
            }
            return true;
        };

        self.draft_departure_serial = serial;
        self.draft_departure = Some(PendingDeparture {
            serial,
            viewport: thread.entity_id(),
            window: window.window_handle().window_id(),
            revision: self.snapshot.revision,
            target,
            review,
            keep_focus: cx.focus_handle().tab_stop(true),
            discard_focus: cx.focus_handle().tab_stop(true),
        });
        // Remove editor focus, not its entity or contents. The deliberate
        // choices appear on the next frame, never on the initiating key.
        window.blur(cx);
        cx.notify();
        true
    }

    pub(crate) fn cancel_draft_departure(&mut self, cx: &mut Context<Self>) {
        if let Some(pending) = self.draft_departure.take() {
            pending.cancel(cx);
        }
    }

    pub(crate) fn finish_composing_message(
        &mut self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        if !self.finish_composing_notice {
            return None;
        }
        let still_composing = self.saved_draft.as_ref().is_some_and(|draft| {
            draft.owns_marked_input(window, cx)
                || draft
                    .departure_review(cx)
                    .is_some_and(|review| review.kind() == DraftDepartureKind::Composing)
        });
        if !still_composing {
            self.finish_composing_notice = false;
            return None;
        }
        use gpui::{div, prelude::*};
        Some(
            div()
                .p_2()
                .text_sm()
                .child("Finish composing before leaving this chat."),
        )
    }

    pub(crate) fn tab_draft_departure(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = &self.draft_departure else {
            return;
        };
        if !pending.matches_view(self, window) || !pending.controls_rendered(window) {
            return;
        }
        // Forward and back both cycle the two choices, never the rest of
        // the workspace. Focus entering from outside always lands on Keep.
        let next = if pending.keep_focus.is_focused(window) {
            &pending.discard_focus
        } else {
            &pending.keep_focus
        };
        next.focus(window, cx);
    }

    pub(crate) fn draft_departure_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let pending = self.draft_departure.as_ref()?;
        let serial = pending.serial;
        if pending.matches_view(self, window)
            && window
                .focused(cx)
                .is_none_or(|focus| !focus.is_rendered(window))
        {
            // The initiating key cannot see or activate a new prompt. Once
            // this same review has rendered, give its safe choice first focus.
            cx.defer_in(window, move |view, window, cx| {
                let Some(pending) = view.draft_departure.as_ref() else {
                    return;
                };
                if pending.serial == serial
                    && pending.matches_view(view, window)
                    && pending.controls_rendered(window)
                    && window
                        .focused(cx)
                        .is_none_or(|focus| !focus.is_rendered(window))
                {
                    pending.keep_focus.focus(window, cx);
                }
            });
        }
        let root = cx.weak_entity();
        Some(pending.review.panel_with_focus(
            window,
            Some((&pending.keep_focus, &pending.discard_focus)),
            move |choice, shown, window, cx| {
                root.update(cx, |ui, cx| {
                    ui.choose_draft_departure(serial, choice, shown, window, cx)
                })
                .ok();
            },
        ))
    }

    fn choose_draft_departure(
        &mut self,
        serial: u64,
        choice: DraftDepartureChoice,
        shown: &DraftDepartureReview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.draft_departure.take_if(|pending| {
            pending.serial == serial
                && pending.revision == self.snapshot.revision
                && pending.window == window.window_handle().window_id()
                && self
                    .saved_thread
                    .as_ref()
                    .is_some_and(|thread| thread.entity_id() == pending.viewport)
        }) else {
            return;
        };
        if choice == DraftDepartureChoice::KeepEditing {
            pending.cancel(cx);
            self.restore_draft_focus(window, cx);
            cx.notify();
            return;
        }
        if !self
            .saved_draft
            .as_ref()
            .is_some_and(|draft| draft.matches_departure_review(shown, cx))
        {
            // Input or an acknowledgement changed after the review. Do not
            // enqueue the old destination or discard newly changed text.
            pending.cancel(cx);
            self.restore_draft_focus(window, cx);
            cx.notify();
            return;
        }
        match pending.target {
            ExitTarget::Back => self.finish_saved_back(window, cx),
            ExitTarget::Open { navigator, request } => {
                self.admit_saved_inbox(&navigator, &request, window, cx);
                cx.notify();
            }
        }
    }

    fn restore_draft_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = &self.saved_draft {
            draft.restore_focus(window, cx);
        }
    }
}

#[cfg(test)]
mod tests;
