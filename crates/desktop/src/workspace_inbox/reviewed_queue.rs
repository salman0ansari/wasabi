//! Foreground delegate for reviewed local queue commands. It owns no storage.

use gpui::{App, Task};
use wasabi_application::local_workspace::{
    SelectionTicket,
    bridge::{Pending, QueueRequests, SubmitError, WorkspaceStop},
};

use crate::composer::workspace_draft::DraftQueuePort;

pub(super) fn for_owner(queue: QueueRequests, stop: WorkspaceStop) -> DraftQueuePort {
    let review_queue = queue.clone();
    let review_stop = stop.clone();
    DraftQueuePort::new(
        move |ticket, revision, cx| {
            for_current(ticket, &review_stop, cx, |ticket| {
                review_queue.try_review(ticket, revision)
            })
        },
        move |ticket, review, body, cx| {
            for_current(ticket, &stop, cx, |ticket| {
                queue.try_confirm(ticket, review, body)
            })
        },
    )
}

fn for_current<T: 'static>(
    ticket: SelectionTicket,
    stop: &WorkspaceStop,
    cx: &mut App,
    submit: impl FnOnce(SelectionTicket) -> Result<Pending<T>, SubmitError>,
) -> Task<Option<T>> {
    if !ticket.is_current() || stop.is_requested() {
        return Task::ready(None);
    }
    let Ok(pending) = submit(ticket.clone()) else {
        return Task::ready(None);
    };
    let stop = stop.clone();
    cx.spawn(async move |_| {
        let result = pending.await.ok()?;
        (ticket.is_current() && !stop.is_requested()).then_some(result)
    })
}
