//! Once a real saved thread opens, load only its exact versioned local draft.

use gpui::{App, Context, Div, EntityId, Task, Window, WindowId, div, prelude::*};
use wasabi_application::{
    desktop::DesktopRevision, desktop_draft::actor::DraftPrefill, local_workspace::SelectionTicket,
};

use crate::{
    WorkspaceView,
    composer::workspace_draft::{WorkspaceDraftMount, WorkspaceDraftSeed},
};

use super::{SelectedDraftPort, reviewed_queue};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct DraftAttempt {
    serial: u64,
    expected: DesktopRevision,
    viewport: EntityId,
    window: WindowId,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum DraftLoad {
    Loading(DraftAttempt),
    Unavailable,
}

impl WorkspaceView {
    pub(crate) fn load_selected_draft(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (Some(port), Some(ticket), Some(thread)) = (
            self.saved_inbox
                .as_ref()
                .filter(|inbox| inbox.current(self.snapshot.access, window, cx))
                .and_then(|inbox| inbox.port.draft.clone()),
            self.saved_selection
                .as_ref()
                .filter(|ticket| ticket.is_current())
                .cloned(),
            self.saved_thread.as_ref(),
        ) else {
            return;
        };
        if self.saved_draft.is_some()
            || matches!(self.draft_load, Some(DraftLoad::Loading(_)))
            || self.draft_departure.is_some()
        {
            return;
        }
        let Some(serial) = self.draft_load_serial.checked_add(1) else {
            return;
        };
        self.draft_load_serial = serial;
        let attempt = DraftAttempt {
            serial,
            expected: self.snapshot.revision,
            viewport: thread.entity_id(),
            window: window.window_handle().window_id(),
        };
        self.draft_load = Some(DraftLoad::Loading(attempt));
        self.saved_draft_task = Some(cx.spawn_in(window, async move |weak, cx| {
            let prefill = (port.prefill)(ticket.clone()).await;
            weak.update_in(cx, |view, window, cx| {
                view.resolve_draft_prefill(
                    attempt,
                    PrefillCompletion {
                        prefill,
                        ticket,
                        port,
                    },
                    window,
                    cx,
                );
            })
            .ok();
        }));
        cx.notify();
    }

    fn resolve_draft_prefill(
        &mut self,
        attempt: DraftAttempt,
        completed: PrefillCompletion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft_load != Some(DraftLoad::Loading(attempt)) {
            return;
        }
        let PrefillCompletion {
            prefill,
            ticket,
            port,
        } = completed;
        self.draft_load = Some(DraftLoad::Unavailable);
        let Some(thread) = self.saved_thread.as_ref() else {
            return;
        };
        if !ticket.is_current()
            || self.snapshot.revision != attempt.expected
            || thread.entity_id() != attempt.viewport
            || window.window_handle().window_id() != attempt.window
            || !self
                .saved_inbox
                .as_ref()
                .is_some_and(|inbox| inbox.current(self.snapshot.access, window, cx))
        {
            cx.notify();
            return;
        }
        let Some(prefill) = prefill else {
            cx.notify();
            return;
        };
        let seed =
            WorkspaceDraftSeed::for_requested_view(attempt.expected, attempt.viewport, prefill);
        let stop = self
            .saved_inbox
            .as_ref()
            .and_then(|inbox| inbox.port.owner.as_ref())
            .map(|owner| owner.stop.clone());
        let local_queue = port
            .reviewed_queue
            .zip(stop.clone())
            .map(|(queue, stop)| (ticket.clone(), reviewed_queue::for_owner(queue, stop)));
        let save = port.save;

        if WorkspaceDraftMount::install(
            &mut self.saved_draft,
            self.snapshot,
            thread,
            seed,
            move |request, cx: &mut App| {
                if !ticket.is_current() || stop.as_ref().is_some_and(|stop| stop.is_requested()) {
                    return Task::ready(None);
                }
                let result = save(ticket.clone(), request);
                let still = ticket.clone();
                let stop = stop.clone();
                cx.spawn(async move |_| {
                    let reply = result.await;
                    if !still.is_current() || stop.is_some_and(|stop| stop.is_requested()) {
                        None
                    } else {
                        reply
                    }
                })
            },
            window,
            cx,
        ) {
            self.draft_load = None;
            if let (Some(mount), Some((ticket, queue))) = (self.saved_draft.as_mut(), local_queue) {
                mount.install_local_queue(ticket, queue, window, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn supersede_pending_draft_load(&mut self) {
        if matches!(self.draft_load, Some(DraftLoad::Loading(_))) {
            self.saved_draft_task.take();
            self.draft_load = Some(DraftLoad::Unavailable);
        }
    }

    pub(crate) fn draft_load_status(&self, cx: &Context<Self>) -> Option<Div> {
        let active = self
            .saved_selection
            .as_ref()
            .is_some_and(SelectionTicket::is_current);
        if !active {
            return None;
        }
        let status = self.draft_load?;
        let line = div().p_2().text_sm().flex().items_center().gap_2();
        Some(match status {
            DraftLoad::Loading(_) => line.child("Loading saved draft…"),
            DraftLoad::Unavailable => line.child("The draft editor isn’t available.").child(
                div()
                    .id("retry-saved-draft")
                    .focusable()
                    .tab_stop(true)
                    .px_2()
                    .py_1()
                    .child("Retry loading draft")
                    .on_click(
                        cx.listener(|view, _, window, cx| view.load_selected_draft(window, cx)),
                    ),
            ),
        })
    }
}

struct PrefillCompletion {
    prefill: Option<DraftPrefill>,
    ticket: SelectionTicket,
    port: SelectedDraftPort,
}
