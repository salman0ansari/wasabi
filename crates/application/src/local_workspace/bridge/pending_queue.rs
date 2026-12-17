//! Typed never-started local queue commands on the existing priority-stop
//! writer. No dispatcher, new actor, provider, or queue chronology is added.

use wasabi_domain::OperationId;

use crate::{
    local_workspace::{
        LocalWorkspace, LocalWorkspaceWriter, SelectionTicket,
        enqueue::ReviewedDraftQueueStore,
        pending_queue::{CancelledLocal, PendingQueueStore, QueueChoice, QueueCursor, QueuedPage},
    },
    outbox::{self, DraftReadStore, OutboxStore},
};

use super::{
    Command, DraftRequests, Pending, QueueRequests, SubmitError, WorkspaceClient, WorkspacePump,
    WorkspaceStop, bounded_with_stop_drafts_and_queue, pending,
};

/// Opt-in access only to the actual never-started local queue. This holds
/// the same bounded sender as Inbox, Drafts and Review, not a store or worker.
#[derive(Clone)]
pub struct PendingQueueRequests(WorkspaceClient);

impl PendingQueueRequests {
    pub fn try_list(
        &self,
        ticket: SelectionTicket,
        after: Option<QueueCursor>,
    ) -> Result<Pending<outbox::Result<QueuedPage>>, SubmitError> {
        let (pending, reply) = pending();
        self.0.enqueue(Command::ListNeverStarted {
            ticket,
            after,
            reply,
        })?;
        Ok(pending)
    }

    /// Invoke only after a deliberate choice from the current local queue.
    /// The actor rechecks the original choice, and the durable CAS may still
    /// refuse a previously claimed, unknown or cancelled row.
    pub fn try_cancel(
        &self,
        ticket: SelectionTicket,
        choice: QueueChoice,
    ) -> Result<Pending<outbox::Result<CancelledLocal>>, SubmitError> {
        let (pending, reply) = pending();
        self.0.enqueue(Command::CancelNeverStarted {
            ticket,
            choice,
            reply,
        })?;
        Ok(pending)
    }
}

type List<W> = fn(
    &mut LocalWorkspace<W>,
    &SelectionTicket,
    Option<&QueueCursor>,
) -> outbox::Result<QueuedPage>;
type Cancel<W> =
    fn(&mut LocalWorkspace<W>, &SelectionTicket, &QueueChoice) -> outbox::Result<CancelledLocal>;

pub(super) struct PendingQueueHandlers<W: LocalWorkspaceWriter> {
    pub(super) list: List<W>,
    pub(super) cancel: Cancel<W>,
}

/// The bundle retains exactly one writer and lifecycle handle for every
/// capability; no public API attaches handles from a different actor.
pub struct PendingQueueBridge<W: LocalWorkspaceWriter> {
    pub inbox: WorkspaceClient,
    pub drafts: DraftRequests,
    pub review: QueueRequests,
    pub pending: PendingQueueRequests,
    pub pump: WorkspacePump<W>,
    pub stop: WorkspaceStop,
}

pub fn bounded_with_stop_drafts_queue_and_pending<W>(
    workspace: LocalWorkspace<W>,
    allocate_review: impl FnMut() -> Option<OperationId> + Send + 'static,
) -> PendingQueueBridge<W>
where
    W: LocalWorkspaceWriter
        + OutboxStore
        + DraftReadStore
        + ReviewedDraftQueueStore
        + PendingQueueStore,
{
    let (inbox, drafts, review, mut pump, stop) =
        bounded_with_stop_drafts_and_queue(workspace, allocate_review);
    pump.pending_queue_handlers = Some(PendingQueueHandlers {
        list: LocalWorkspace::list_selected_never_started,
        cancel: LocalWorkspace::cancel_selected_never_started,
    });
    let pending = PendingQueueRequests(inbox.clone());
    PendingQueueBridge {
        inbox,
        drafts,
        review,
        pending,
        pump,
        stop,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        future::Future,
        pin::Pin,
        rc::Rc,
        task::{Context, Poll, Waker},
    };

    use wasabi_domain::{
        AccountId, ChatId, ContentId, DirectText, DraftRevision, Enqueue, FixedDispatchKey,
        LinkGeneration, Observation, Scope, State,
        inbound::{AuthorId, DirectRoute},
    };

    use super::*;
    use crate::{
        inbound::{self, Committed, CurrentWindow, EligibleText, InboundStore, ReceivedPage},
        local_workspace::{
            bridge::{ReplyClosed, Step},
            enqueue::{ExactDraftIntent, ReviewedEnqueueOutcome},
            pending_queue::{
                QueueCancel, QueuePosition, QueueRead, StoredQueuedItem, StoredQueuedPage,
            },
        },
        outbox::{DispatchClaim, Draft, EnqueueOutcome, OutboxError, Snapshot},
        saved_inbox::{
            self, SavedDirectChoice, SavedInboxStore, SavedListQuery, SavedRouteCheck,
            SavedRoutePage, StoredDirectRoute,
        },
        session::LinkOwner,
    };

    #[derive(Default)]
    struct Model {
        queued: Vec<Enqueue>,
        changes: Vec<(&'static str, OperationId)>,
    }

    struct Writer {
        owner: LinkOwner,
        route: DirectRoute,
        model: Rc<RefCell<Model>>,
    }

    impl LocalWorkspaceWriter for Writer {
        fn exact_owner(&self) -> LinkOwner {
            self.owner
        }
        fn recover_before_admit(&mut self) -> outbox::Result<()> {
            Ok(())
        }
    }

    impl SavedInboxStore for Writer {
        fn list_saved(&mut self, req: SavedListQuery) -> saved_inbox::Result<SavedRoutePage> {
            assert!(req.owner() == self.owner);
            Ok(SavedRoutePage {
                rows: vec![StoredDirectRoute {
                    route: self.route,
                    last_saved_ms: 1,
                }],
                next_after: None,
            })
        }
        fn still_saved(&mut self, req: SavedRouteCheck) -> saved_inbox::Result<bool> {
            Ok(req.route() == self.route)
        }
    }

    impl InboundStore for Writer {
        fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
            unreachable!()
        }
        fn read_current(&mut self, _: CurrentWindow) -> inbound::Result<ReceivedPage> {
            unreachable!()
        }
    }

    impl OutboxStore for Writer {
        fn put_draft(
            &mut self,
            _: Scope,
            _: Option<DraftRevision>,
            _: DirectText,
        ) -> outbox::Result<DraftRevision> {
            unreachable!()
        }
        fn enqueue(&mut self, _: Enqueue) -> outbox::Result<EnqueueOutcome> {
            unreachable!("no general fallback")
        }
        fn claim_next(&mut self, _: Scope, _: ContentId) -> outbox::Result<Option<DispatchClaim>> {
            unreachable!("the local queue never claims")
        }
        fn observe(&mut self, _: FixedDispatchKey, _: Observation) -> outbox::Result<State> {
            unreachable!()
        }
        fn cancel(&mut self, _: Scope, _: OperationId) -> outbox::Result<()> {
            unreachable!("no unscoped cancel")
        }
        fn recover_interrupted(&mut self) -> outbox::Result<usize> {
            Ok(0)
        }
        fn snapshot(&mut self, _: Scope) -> outbox::Result<Snapshot> {
            unreachable!()
        }
    }

    impl DraftReadStore for Writer {
        fn read_draft_only(&mut self, scope: Scope) -> outbox::Result<Option<Draft>> {
            assert_eq!(scope, self.route.scope());
            Ok(Some(Draft {
                revision: revision(),
                body: Some(text("owned reviewed draft")),
            }))
        }
    }

    impl ReviewedDraftQueueStore for Writer {
        fn enqueue_exact_reviewed_draft(
            &mut self,
            intent: ExactDraftIntent,
        ) -> outbox::Result<ReviewedEnqueueOutcome> {
            let intent = intent.into_enqueue();
            assert_eq!(intent.scope, self.route.scope());
            assert_eq!(intent.draft_revision, Some(revision()));
            let mut model = self.model.borrow_mut();
            model.changes.push(("confirm", intent.operation));
            model.queued.push(intent);
            Ok(ReviewedEnqueueOutcome::Queued {
                cleared_revision: DraftRevision::new(revision().get() + 1).unwrap(),
            })
        }
    }

    impl PendingQueueStore for Writer {
        fn list_never_started(&mut self, req: QueueRead) -> outbox::Result<StoredQueuedPage> {
            assert_eq!(req.route(), self.route);
            let rows = self
                .model
                .borrow()
                .queued
                .iter()
                .enumerate()
                .filter_map(|(index, intent)| {
                    let position = QueuePosition::new(i64::try_from(index + 1).unwrap()).unwrap();
                    if req.after().is_some_and(|after| position <= after) {
                        return None;
                    }
                    Some(StoredQueuedItem {
                        position,
                        operation: intent.operation,
                        body: intent.body.clone(),
                    })
                })
                .collect();
            Ok(StoredQueuedPage {
                rows,
                has_more: false,
            })
        }

        fn cancel_never_started(&mut self, req: QueueCancel) -> outbox::Result<()> {
            assert_eq!(req.route(), self.route);
            let mut model = self.model.borrow_mut();
            let index = model
                .queued
                .iter()
                .position(|i| i.operation == req.operation())
                .ok_or(OutboxError::NotCancellable)?;
            model.queued.remove(index);
            model.changes.push(("cancel", req.operation()));
            Ok(())
        }
    }

    fn text(value: &str) -> DirectText {
        DirectText::new(value.to_owned()).unwrap()
    }
    fn op(n: u8) -> OperationId {
        OperationId::new([n; 16]).unwrap()
    }
    fn revision() -> DraftRevision {
        DraftRevision::new(2).unwrap()
    }

    fn fixture() -> (
        PendingQueueBridge<Writer>,
        Rc<RefCell<Model>>,
        SavedDirectChoice,
    ) {
        let owner = LinkOwner {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(2).unwrap(),
        };
        let scope = Scope {
            account: owner.account,
            generation: owner.generation,
            chat: ChatId::new([3; 16]).unwrap(),
        };
        let route = DirectRoute::new(
            scope,
            AuthorId::new([4; 16]).unwrap(),
            AuthorId::new([5; 16]).unwrap(),
        )
        .unwrap();
        let model = Rc::new(RefCell::new(Model {
            queued: vec![Enqueue {
                scope,
                operation: op(7),
                body: text("already locally queued"),
                draft_revision: None,
            }],
            changes: Vec::new(),
        }));
        let mut workspace = LocalWorkspace::new(owner);
        workspace
            .admit_opened(Writer {
                owner,
                route,
                model: model.clone(),
            })
            .unwrap();
        let inbox = workspace.list_inbox(None).unwrap();
        let choice = inbox.rows()[0].choice().unwrap().clone();
        (
            bounded_with_stop_drafts_queue_and_pending(workspace, || Some(op(8))),
            model,
            choice,
        )
    }

    fn poll<T>(pending: &mut Pending<T>) -> Poll<Result<T, ReplyClosed>> {
        Pin::new(pending).poll(&mut Context::from_waker(Waker::noop()))
    }

    fn result<T>(mut pending: Pending<T>) -> Result<T, ReplyClosed> {
        match poll(&mut pending) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("the single owner did not settle the requested work"),
        }
    }

    #[test]
    fn review_confirmation_and_explicit_cancel_share_the_original_fifo() {
        let (mut bridge, model, selected) = fixture();
        let opened = bridge.inbox.open(selected.clone()).unwrap();
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        let (ticket, _visit) = result(opened)
            .unwrap()
            .unwrap()
            .into_matching_choice(&selected)
            .unwrap();
        let listed = bridge.pending.try_list(ticket.clone(), None).unwrap();
        let mut review = bridge
            .review
            .try_review(ticket.clone(), revision())
            .unwrap();
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        let list = result(listed).unwrap().unwrap();
        assert!(poll(&mut review).is_pending());
        let queued_choice = list.rows_for(&ticket)[0]
            .choice_for(&ticket)
            .unwrap()
            .clone();
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        let (_, review) = result(review).unwrap().unwrap();
        let body = review.body_for(&ticket).unwrap().clone();

        let confirmed = bridge
            .review
            .try_confirm(ticket.clone(), review, body)
            .unwrap();
        let mut cancelled = bridge
            .pending
            .try_cancel(ticket.clone(), queued_choice.clone())
            .unwrap();
        assert!(model.borrow().changes.is_empty());
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        assert!(result(confirmed).unwrap().is_ok());
        assert!(poll(&mut cancelled).is_pending());
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        let receipt = result(cancelled).unwrap().unwrap();
        assert!(receipt.matches(&ticket, &queued_choice));
        assert_eq!(
            model.borrow().changes,
            [("confirm", op(8)), ("cancel", op(7))]
        );
    }

    #[test]
    fn stale_opaque_choice_and_priority_stop_cannot_cancel_the_current_row() {
        let (mut bridge, model, selected) = fixture();
        let opened = bridge.inbox.open(selected.clone()).unwrap();
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        let (old, _previous) = result(opened)
            .unwrap()
            .unwrap()
            .into_matching_choice(&selected)
            .unwrap();
        let listed = bridge.pending.try_list(old.clone(), None).unwrap();
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        let list = result(listed).unwrap().unwrap();
        let original = list.rows_for(&old)[0].choice_for(&old).unwrap().clone();

        let reopened = bridge.inbox.open(selected.clone()).unwrap();
        let stale = bridge.pending.try_cancel(old, original.clone()).unwrap();
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        let (same_route, _current) = result(reopened)
            .unwrap()
            .unwrap()
            .into_matching_choice(&selected)
            .unwrap();
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        assert_eq!(result(stale).unwrap(), Err(OutboxError::StaleScope));
        let wrong = bridge
            .pending
            .try_cancel(same_route.clone(), original)
            .unwrap();
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        assert_eq!(result(wrong).unwrap(), Err(OutboxError::StaleScope));

        let listed = bridge.pending.try_list(same_route.clone(), None).unwrap();
        assert_eq!(bridge.pump.try_step(), Step::Ran);
        let page = result(listed).unwrap().unwrap();
        let current = page.rows_for(&same_route)[0]
            .choice_for(&same_route)
            .unwrap()
            .clone();
        let dropped = bridge.pending.try_cancel(same_route, current).unwrap();
        bridge.stop.request_stop();
        assert_eq!(bridge.pump.wait_step(), Step::Closed);
        assert_eq!(result(dropped), Err(ReplyClosed));
        assert!(model.borrow().changes.is_empty());
        assert_eq!(model.borrow().queued.len(), 1);
    }
}
