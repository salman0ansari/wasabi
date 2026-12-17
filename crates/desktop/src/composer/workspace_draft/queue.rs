//! Optional native review of the exact already-saved draft, not transport.
//! The current launcher does not install this or supply an actor port.

use std::rc::{Rc, Weak};

use gpui::{
    AccessibleAction, App, Context, CursorStyle, Entity, Role, Subscription, Task, WeakEntity,
    Window, WindowId, div, prelude::*, px, rgb,
};
use wasabi_application::{
    local_workspace::{
        SelectionTicket,
        enqueue::{DraftQueueReview, QueueReceipt, QueuedDraft},
    },
    outbox::{OutboxError, Result},
};
use wasabi_domain::{DirectText, DraftRevision, OperationId, Scope};

use super::{WorkspaceDraftApproval, WorkspaceDraftMount};
use crate::composer::{Composer, buffer::Buffer};

type Prepare = dyn Fn(
    SelectionTicket,
    DraftRevision,
    &mut App,
) -> Task<Option<Result<(OperationId, DraftQueueReview)>>>;
type Confirm = dyn Fn(
    SelectionTicket,
    DraftQueueReview,
    DirectText,
    &mut App,
) -> Task<Option<Result<QueueReceipt>>>;

/// Supply callbacks only from the exact active workspace actor. Prepare does
/// not write; the actor allocates the opaque operation and returns its sealed
/// preview. Confirm must make one reviewed atomic local enqueue, not send.
pub struct DraftQueuePort {
    prepare: Rc<Prepare>,
    confirm: Rc<Confirm>,
}

impl DraftQueuePort {
    pub fn new(
        prepare: impl Fn(
            SelectionTicket,
            DraftRevision,
            &mut App,
        ) -> Task<Option<Result<(OperationId, DraftQueueReview)>>>
        + 'static,
        confirm: impl Fn(
            SelectionTicket,
            DraftQueueReview,
            DirectText,
            &mut App,
        ) -> Task<Option<Result<QueueReceipt>>>
        + 'static,
    ) -> Self {
        Self {
            prepare: Rc::new(prepare),
            confirm: Rc::new(confirm),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Source {
    scope: Scope,
    revision: DraftRevision,
    epoch: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Request {
    source: Source,
    serial: u64,
}

enum Phase {
    Idle,
    ReadUnavailable,
    Loading(Request),
    Preview(Request, OperationId, DraftQueueReview),
    Confirming {
        key: QueuedDraft,
        source: Source,
        _lease: Rc<()>,
    },
    Committed(DraftRevision),
    Settled(&'static str),
    Retired,
}

#[derive(Clone, Copy)]
enum Choice {
    Review(Source),
    Cancel(Request),
    Confirm(Request),
}

/// One optional child for one mounted editor and its original selection.
/// Keep it in only one slot per mounted draft, with the actor port bound to
/// the same workspace owner. Retiring the editor retires this child's effects.
pub struct WorkspaceDraftQueue {
    approval: Weak<WorkspaceDraftApproval>,
    editor: WeakEntity<Composer>,
    ticket: SelectionTicket,
    window: WindowId,
    port: DraftQueuePort,
    phase: Phase,
    serial: u64,
    task: Option<Task<()>>,
    _editor_changes: Subscription,
}

impl WorkspaceDraftQueue {
    pub fn install(
        slot: &mut Option<Entity<Self>>,
        mount: &WorkspaceDraftMount,
        ticket: SelectionTicket,
        port: DraftQueuePort,
        window: &Window,
        cx: &mut App,
    ) -> bool {
        let this_window = window.window_handle().window_id();
        if slot.is_some()
            || mount.approval.window != this_window
            || !mount.approval.current(cx)
            || !mount.approval.authority.owns_selected_thread(&ticket)
        {
            return false;
        }
        let Some(editor) = mount.editor.as_ref() else {
            return false;
        };
        *slot = Some(cx.new(|cx: &mut Context<Self>| {
            let changes = cx.observe(editor, |queue, _, cx| {
                queue.invalidate_review(cx);
                cx.notify();
            });
            Self {
                approval: Rc::downgrade(&mount.approval),
                editor: editor.downgrade(),
                ticket,
                window: this_window,
                port,
                phase: Phase::Idle,
                serial: 0,
                task: None,
                _editor_changes: changes,
            }
        }));
        true
    }

    fn is_current(&self, cx: &App) -> bool {
        self.approval.upgrade().is_some_and(|approval| {
            approval.current(cx) && approval.authority.owns_selected_thread(&self.ticket)
        })
    }

    fn with_source<T>(&self, cx: &App, read: impl FnOnce(Source, &DirectText) -> T) -> Option<T> {
        if !self.is_current(cx) {
            return None;
        }
        let entity = self.editor.upgrade()?;
        let editor = entity.read(cx);
        if editor.retired || editor.input_epoch == u64::MAX {
            return None;
        }
        let (revision, body) = editor.draft_save.as_ref()?.queue_source(&editor.buffer)?;
        Some(read(
            Source {
                scope: editor.scope,
                revision,
                epoch: editor.input_epoch,
            },
            body,
        ))
    }

    fn accepts(&self, request: Request, review: &DraftQueueReview, cx: &App) -> bool {
        self.with_source(cx, |source, body| {
            source == request.source
                && review.reviewed_revision() == source.revision
                && review.scope_for(&self.ticket) == Some(source.scope)
                && review.body_for(&self.ticket) == Some(body)
        }) == Some(true)
    }

    fn invalidate_review(&mut self, cx: &App) {
        if !self.is_current(cx) {
            self.phase = Phase::Retired;
            self.task = None;
            return;
        }
        let request = match &self.phase {
            Phase::Loading(request) | Phase::Preview(request, ..) => *request,
            Phase::Committed(tombstone) => {
                // Only a newly saved, clean, populated revision from this
                // live editor makes another explicit review available.
                if self.with_source(cx, |source, _| source.revision.get() > tombstone.get())
                    == Some(true)
                {
                    self.phase = Phase::Idle;
                }
                return;
            }
            _ => return,
        };
        if self.with_source(cx, |source, _| source) != Some(request.source) {
            self.phase = Phase::Idle;
            self.task = None;
        }
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        if window.window_handle().window_id() != self.window || !self.is_current(cx) {
            return;
        }
        self.invalidate_review(cx);
        match choice {
            Choice::Review(source)
                if matches!(self.phase, Phase::Idle | Phase::ReadUnavailable)
                    && self.with_source(cx, |source, _| source) == Some(source) =>
            {
                let Some(serial) = self.serial.checked_add(1) else {
                    return;
                };
                self.serial = serial;
                let request = Request { source, serial };
                self.phase = Phase::Loading(request);
                let reply = (self.port.prepare)(self.ticket.clone(), source.revision, cx);
                self.task = Some(cx.spawn_in(window, async move |queue, cx| {
                    let reply = reply.await;
                    let _ = queue.update_in(cx, |queue, window, cx| {
                        queue.prepared(request, reply, window, cx);
                    });
                }));
            }
            Choice::Cancel(request) if matches!(self.phase, Phase::Loading(current) | Phase::Preview(current, ..) if current == request) =>
            {
                self.phase = Phase::Idle;
                self.task = None;
            }
            Choice::Confirm(request) => {
                let Phase::Preview(current, operation, review) = &self.phase else {
                    return;
                };
                if *current != request || !self.accepts(request, review, cx) {
                    return;
                }
                // The only approved body comes from the sealed preview, not
                // the editor, render copy, a keyboard event or a clipboard.
                let Some(body) = review.body_for(&self.ticket).cloned() else {
                    return;
                };
                let key = QueuedDraft {
                    scope: request.source.scope,
                    operation: *operation,
                    reviewed_revision: request.source.revision,
                };
                let lease = Rc::new(());
                let Phase::Preview(_, _, review) = std::mem::replace(
                    &mut self.phase,
                    Phase::Confirming {
                        key,
                        source: request.source,
                        _lease: lease.clone(),
                    },
                ) else {
                    unreachable!("exact checked phase")
                };
                let began = self.editor.upgrade().is_some_and(|editor| {
                    editor.update(cx, |editor, cx| {
                        let began = !editor.retired
                            && editor.input_epoch == request.source.epoch
                            && editor
                                .draft_save
                                .as_mut()
                                .is_some_and(|save| save.begin_queue(key, &editor.buffer, &lease));
                        if began {
                            cx.notify();
                        }
                        began
                    })
                });
                if !began {
                    self.phase = Phase::Idle;
                    cx.notify();
                    return;
                }
                let reply = (self.port.confirm)(self.ticket.clone(), review, body, cx);
                self.task = Some(cx.spawn_in(window, async move |queue, cx| {
                    let reply = reply.await;
                    let _ = queue.update_in(cx, |queue, window, cx| {
                        queue.confirmed(key, reply, window, cx);
                    });
                }));
            }
            _ => return,
        }
        cx.notify();
    }

    fn prepared(
        &mut self,
        request: Request,
        reply: Option<Result<(OperationId, DraftQueueReview)>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if window.window_handle().window_id() != self.window
            || !matches!(self.phase, Phase::Loading(current) if current == request)
        {
            return;
        }
        if !self.is_current(cx) {
            self.phase = Phase::Retired;
        } else if self.with_source(cx, |source, _| source) != Some(request.source) {
            self.phase = Phase::Idle;
        } else {
            self.phase = match reply {
                Some(Ok((operation, review))) if self.accepts(request, &review, cx) => {
                    Phase::Preview(request, operation, review)
                }
                _ => Phase::ReadUnavailable,
            };
        }
        cx.notify();
    }

    fn confirmed(
        &mut self,
        key: QueuedDraft,
        reply: Option<Result<QueueReceipt>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Phase::Confirming {
            key: pending,
            source,
            ..
        } = self.phase
        else {
            return;
        };
        if window.window_handle().window_id() != self.window || pending != key {
            return;
        }
        if !self.is_current(cx) {
            self.phase = Phase::Retired;
            cx.notify();
            return;
        }
        let cleared = match reply {
            Some(Ok(QueueReceipt::Queued {
                request,
                cleared_revision,
            })) if request == key && cleared_revision.get() > key.reviewed_revision.get() => {
                Some(cleared_revision)
            }
            _ => None,
        };
        let reconciled = self.editor.upgrade().is_some_and(|editor| {
            editor.update(cx, |editor, cx| {
                if editor.retired || !editor.in_window(window) || !editor.workspace_current(cx) {
                    return false;
                }
                let exact_epoch = editor.input_epoch == source.epoch;
                let Some(clear) = editor
                    .draft_save
                    .as_mut()
                    .and_then(|save| save.finish_queue(key, cleared, exact_epoch, &editor.buffer))
                else {
                    return false;
                };
                if clear {
                    editor.buffer = Buffer::default();
                    editor.layout = None;
                    editor.scroll = px(0.);
                    editor.input_epoch = editor.input_epoch.saturating_add(1);
                }
                cx.notify();
                true
            })
        });
        self.phase = if !reconciled {
            Phase::Retired
        } else if let Some(tombstone) = cleared {
            Phase::Committed(tombstone)
        } else {
            Phase::Settled(match reply {
                Some(Ok(QueueReceipt::PreviouslyQueued { request, .. })) if request == key => {
                    "This entry already existed. Reopen this chat to refresh the saved draft."
                }
                Some(Err(
                    OutboxError::StaleDraft | OutboxError::StaleScope | OutboxError::Conflict,
                )) => "Draft changed. Reopen this chat to refresh it before trying again.",
                _ => "Queue result unconfirmed. Reopen this chat to refresh the saved draft.",
            })
        };
        cx.notify();
    }
}

impl Render for WorkspaceDraftQueue {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if window.window_handle().window_id() != self.window {
            return div();
        }
        self.invalidate_review(cx);
        let palette = crate::Palette::for_window(window);
        let button = |id: &'static str, label: &'static str, choice, cx: &mut Context<Self>| {
            let entity = cx.weak_entity();
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .focusable()
                .tab_stop(true)
                .cursor(CursorStyle::PointingHand)
                .rounded_md()
                .border_1()
                .border_color(rgb(palette.border))
                .focus_visible(move |style| style.border_color(rgb(palette.accent)))
                .px_2()
                .py_1()
                .child(label)
                .on_click(cx.listener(move |queue, _, window, cx| queue.choose(choice, window, cx)))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    let _ = entity.update(cx, |queue, cx| queue.choose(choice, window, cx));
                })
        };
        let status = |label| div().text_sm().text_color(rgb(palette.muted)).child(label);
        match &self.phase {
            Phase::Idle => div().children(self.with_source(cx, |source, _| source).map(|source| {
                button(
                    "review-local-draft-queue",
                    "Review for outbox",
                    Choice::Review(source),
                    cx,
                )
            })),
            Phase::ReadUnavailable => div()
                .flex()
                .items_center()
                .gap_2()
                .child(status("Saved draft unavailable. Nothing was queued."))
                .children(self.with_source(cx, |source, _| source).map(|source| {
                    button(
                        "retry-local-draft-review",
                        "Retry review",
                        Choice::Review(source),
                        cx,
                    )
                })),
            Phase::Loading(request) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(status("Reading the saved draft…"))
                .child(button(
                    "cancel-local-draft-read",
                    "Cancel",
                    Choice::Cancel(*request),
                    cx,
                )),
            Phase::Preview(request, _, review) => {
                let Some(body) = review
                    .body_for(&self.ticket)
                    .filter(|_| self.accepts(*request, review, cx))
                else {
                    return div();
                };
                div().child(
                    div()
                        .id("local-draft-queue-preview")
                        .role(Role::Group)
                        .aria_label("Review saved draft")
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .bg(rgb(palette.panel))
                        .border_1()
                        .border_color(rgb(palette.border))
                        .rounded_md()
                        .p_2()
                        .child(div().child("Review saved draft"))
                        .child(status(
                            "Add it to the local outbox for this chat. This won’t send it.",
                        ))
                        .child(
                            div()
                                .id("reviewed-local-draft-body")
                                .max_h(px(160.))
                                .overflow_y_scroll()
                                .child(body.as_str().to_owned()),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(button(
                                    "cancel-local-draft-queue",
                                    "Cancel",
                                    Choice::Cancel(*request),
                                    cx,
                                ))
                                .child(button(
                                    "confirm-local-draft-queue",
                                    "Queue locally",
                                    Choice::Confirm(*request),
                                    cx,
                                )),
                        ),
                )
            }
            Phase::Confirming { .. } => status("Adding to the local outbox…"),
            Phase::Committed(_) => {
                status("Reviewed draft added to the local outbox. This action didn’t send it.")
            }
            Phase::Settled(notice) => status(*notice),
            Phase::Retired => div(),
        }
    }
}

#[cfg(test)]
mod tests;
