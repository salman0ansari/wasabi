//! Explicit local review and queueing of an already saved ordinary direct
//! draft. No composer/bridge wiring, provider work, or dispatch claim.

use wasabi_domain::{
    DirectText, DraftRevision, Enqueue, OperationId, Scope, State, inbound::DirectRoute,
};

use crate::{
    outbox::{DraftReadStore, OutboxError, Result},
    session::{Status, VaultReadPermit},
};

use super::{LocalWorkspace, LocalWorkspaceWriter, SelectionTicket};

/// Sealed exact input to the stricter store lane. The writer can unpack the
/// canonical enqueue shape, but a caller cannot invent a confirmed review.
pub struct ExactDraftIntent {
    route: DirectRoute,
    revision: DraftRevision,
    operation: OperationId,
    body: DirectText,
}

impl ExactDraftIntent {
    pub fn into_enqueue(self) -> Enqueue {
        Enqueue {
            scope: self.route.scope(),
            operation: self.operation,
            body: self.body,
            draft_revision: Some(self.revision),
        }
    }
}

/// One local transaction: either find the same committed operation exactly or
/// require the exact populated draft, then commit bubble, outbox, projection
/// and draft clear together. A preflight read is not authority for this port.
pub trait ReviewedDraftQueueStore {
    fn enqueue_exact_reviewed_draft(
        &mut self,
        intent: ExactDraftIntent,
    ) -> Result<ReviewedEnqueueOutcome>;
}

/// A strict transaction may return a clear revision only when this call
/// really committed that same new, empty revision. A replay has no witness
/// about the current draft, even if its outbox entry is still queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewedEnqueueOutcome {
    Queued { cleared_revision: DraftRevision },
    PreviouslyQueued { state: State },
}

/// A move-only preview of the original reviewed scope, revision and body.
/// It can be displayed only against the same still-live visit. Reviewing is
/// read-only and by itself authorizes no queue insertion.
#[must_use = "a preview never queues a draft by itself"]
pub struct DraftQueueReview {
    original: SelectionTicket,
    vault: VaultReadPermit,
    intent: ExactDraftIntent,
}

impl DraftQueueReview {
    pub fn body_for(&self, ticket: &SelectionTicket) -> Option<&DirectText> {
        (self.original.0.same(&ticket.0)
            && ticket.is_current()
            && self.vault.live_for(self.intent.route.scope()))
        .then_some(&self.intent.body)
    }

    pub fn scope_for(&self, ticket: &SelectionTicket) -> Option<Scope> {
        self.body_for(ticket).map(|_| self.intent.route.scope())
    }

    pub fn reviewed_revision(&self) -> DraftRevision {
        self.intent.revision
    }
}

/// Local committed metadata only; no provider acceptance or delivery claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuedDraft {
    pub scope: Scope,
    pub operation: OperationId,
    pub reviewed_revision: DraftRevision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueReceipt {
    Queued {
        request: QueuedDraft,
        cleared_revision: DraftRevision,
    },
    /// The same operation already committed. This call did not write or
    /// requeue it, and it need not still be in the original Queued state.
    PreviouslyQueued {
        request: QueuedDraft,
        current_state: State,
    },
}

impl<W: LocalWorkspaceWriter + DraftReadStore> LocalWorkspace<W> {
    pub fn review_selected_draft(
        &mut self,
        ticket: &SelectionTicket,
        expected: DraftRevision,
        operation: OperationId,
    ) -> Result<DraftQueueReview> {
        self.review_selected_draft_with(ticket, expected, || Some(operation))
            .map(|(_, review)| review)
    }

    /// Prepare one immutable preview. Only the serial composing owner may
    /// supply the operation allocator, after the exact saved draft qualifies.
    pub(super) fn review_selected_draft_with(
        &mut self,
        ticket: &SelectionTicket,
        expected: DraftRevision,
        allocate: impl FnOnce() -> Option<OperationId>,
    ) -> Result<(OperationId, DraftQueueReview)> {
        let route = queue_route(self, ticket)?;
        let vault = self
            .session
            .local_read_permit(route.scope())
            .ok_or(OutboxError::StaleScope)?;
        let stored = self
            .writer
            .as_mut()
            .ok_or(OutboxError::StaleScope)?
            .read_draft_only(route.scope())?
            .filter(|draft| draft.revision == expected)
            .and_then(|draft| draft.body)
            .ok_or(OutboxError::StaleDraft)?;
        if queue_route(self, ticket)? != route
            || !self.session.local_read_current(&vault, route.scope())
        {
            return Err(OutboxError::StaleScope);
        }
        let operation = allocate().ok_or(OutboxError::Unavailable)?;
        // A native view can retire its lease while a trusted allocator is
        // running. Reservation alone cannot revive or publish that review.
        if queue_route(self, ticket)? != route
            || !self.session.local_read_current(&vault, route.scope())
        {
            return Err(OutboxError::StaleScope);
        }
        Ok((
            operation,
            DraftQueueReview {
                original: ticket.clone(),
                vault,
                intent: ExactDraftIntent {
                    route,
                    revision: expected,
                    operation,
                    body: stored,
                },
            },
        ))
    }
}

impl<W: LocalWorkspaceWriter + ReviewedDraftQueueStore> LocalWorkspace<W> {
    /// Call only after deliberate confirmation of the exact immutable preview.
    /// Nothing here dials, claims, retries, or falls back to ordinary enqueue.
    pub fn queue_reviewed_draft(
        &mut self,
        ticket: &SelectionTicket,
        review: DraftQueueReview,
        confirmed: DirectText,
    ) -> Result<QueueReceipt> {
        let route = queue_route(self, ticket)?;
        if review.intent.route != route
            || !review.original.0.same(&ticket.0)
            || !self
                .session
                .local_read_current(&review.vault, route.scope())
        {
            return Err(OutboxError::StaleScope);
        }
        if confirmed != review.intent.body {
            return Err(OutboxError::StaleDraft);
        }
        let request = QueuedDraft {
            scope: route.scope(),
            operation: review.intent.operation,
            reviewed_revision: review.intent.revision,
        };
        let outcome = self
            .writer
            .as_mut()
            .ok_or(OutboxError::StaleScope)?
            .store_mut()
            .enqueue_exact_reviewed_draft(review.intent)?;
        match outcome {
            ReviewedEnqueueOutcome::Queued { cleared_revision }
                if cleared_revision.get() > request.reviewed_revision.get() =>
            {
                Ok(QueueReceipt::Queued {
                    request,
                    cleared_revision,
                })
            }
            ReviewedEnqueueOutcome::PreviouslyQueued { state } => {
                Ok(QueueReceipt::PreviouslyQueued {
                    request,
                    current_state: state,
                })
            }
            // Never present a new queue operation without a trustworthy
            // committed revision from the strict transaction.
            _ => Err(OutboxError::Unavailable),
        }
    }
}

fn queue_route<W: LocalWorkspaceWriter>(
    workspace: &LocalWorkspace<W>,
    ticket: &SelectionTicket,
) -> Result<DirectRoute> {
    if !workspace.accepts_mount(ticket) || workspace.session.status() == Status::RelinkRequired {
        return Err(OutboxError::StaleScope);
    }
    let route = workspace
        .mounted
        .as_ref()
        .ok_or(OutboxError::StaleScope)?
        .route;
    workspace
        .session
        .local_read_permit(route.scope())
        .ok_or(OutboxError::StaleScope)?;
    Ok(route)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        future::Future,
        pin::Pin,
        rc::Rc,
        sync::{
            Arc,
            atomic::{AtomicU8, Ordering::SeqCst},
        },
        task::{Context, Poll, Waker},
    };

    use wasabi_domain::{
        AccountId, ChatId, ContentId, FixedDispatchKey, LinkGeneration, Observation,
        inbound::AuthorId,
    };

    use crate::{
        desktop_thread::SavedThreadVisit,
        inbound::{self, Committed, CurrentWindow, EligibleText, InboundStore, ReceivedPage},
        local_workspace::bridge::{
            MAX_QUEUED, Pending, ReplyClosed, Step, SubmitError, bounded_with_stop_drafts_and_queue,
        },
        outbox::{DispatchClaim, Draft, EnqueueOutcome, OutboxStore, Snapshot},
        saved_inbox::{
            self, SavedInboxStore, SavedListQuery, SavedRouteCheck, SavedRoutePage,
            StoredDirectRoute,
        },
        session::LinkOwner,
    };

    struct Rows {
        draft: Draft,
        intents: Vec<Enqueue>,
        attempts: u8,
    }

    struct Writer {
        owner: LinkOwner,
        route: DirectRoute,
        rows: Rc<RefCell<Rows>>,
    }

    impl LocalWorkspaceWriter for Writer {
        fn exact_owner(&self) -> LinkOwner {
            self.owner
        }

        fn recover_before_admit(&mut self) -> Result<()> {
            Ok(())
        }
    }

    impl SavedInboxStore for Writer {
        fn list_saved(&mut self, request: SavedListQuery) -> saved_inbox::Result<SavedRoutePage> {
            assert!(request.owner() == self.owner);
            Ok(SavedRoutePage {
                rows: vec![StoredDirectRoute {
                    route: self.route,
                    last_saved_ms: 5,
                }],
                next_after: None,
            })
        }

        fn still_saved(&mut self, check: SavedRouteCheck) -> saved_inbox::Result<bool> {
            Ok(check.route() == self.route)
        }
    }

    impl InboundStore for Writer {
        fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
            unreachable!("reviewed enqueue is not inbound capture")
        }

        fn read_current(&mut self, _: CurrentWindow) -> inbound::Result<ReceivedPage> {
            unreachable!("reviewed enqueue is not a timeline read")
        }
    }

    impl DraftReadStore for Writer {
        fn read_draft_only(&mut self, scope: Scope) -> Result<Option<Draft>> {
            assert_eq!(scope, self.route.scope());
            Ok(Some(self.rows.borrow().draft.clone()))
        }
    }

    impl OutboxStore for Writer {
        fn put_draft(
            &mut self,
            _: Scope,
            _: Option<DraftRevision>,
            _: DirectText,
        ) -> Result<DraftRevision> {
            unreachable!("review cannot save a draft")
        }

        fn enqueue(&mut self, _: Enqueue) -> Result<EnqueueOutcome> {
            unreachable!("review may only use the exact draft transaction")
        }

        fn claim_next(&mut self, _: Scope, _: ContentId) -> Result<Option<DispatchClaim>> {
            unreachable!("local review cannot claim or dispatch")
        }

        fn observe(&mut self, _: FixedDispatchKey, _: Observation) -> Result<State> {
            unreachable!("local review has no provider")
        }

        fn cancel(&mut self, _: Scope, _: OperationId) -> Result<()> {
            unreachable!("review cancellation cannot change an outbox entry")
        }

        fn recover_interrupted(&mut self) -> Result<usize> {
            unreachable!("initial fixture admission was handled by the owned writer")
        }

        fn snapshot(&mut self, _: Scope) -> Result<Snapshot> {
            unreachable!("review only reads the exact saved draft")
        }
    }

    impl ReviewedDraftQueueStore for Writer {
        fn enqueue_exact_reviewed_draft(
            &mut self,
            intent: ExactDraftIntent,
        ) -> Result<ReviewedEnqueueOutcome> {
            let intent = intent.into_enqueue();
            assert_eq!(intent.scope, self.route.scope());
            let mut rows = self.rows.borrow_mut();
            rows.attempts += 1;
            if let Some(previous) = rows
                .intents
                .iter()
                .find(|other| intent.operation == other.operation)
            {
                if previous != &intent {
                    return Err(OutboxError::Conflict);
                }
                return Ok(ReviewedEnqueueOutcome::PreviouslyQueued {
                    state: State::Queued,
                });
            }
            if Some(rows.draft.revision) != intent.draft_revision
                || rows.draft.body.as_ref() != Some(&intent.body)
            {
                return Err(OutboxError::StaleDraft);
            }
            rows.intents.push(intent);
            rows.draft = Draft {
                revision: revision(rows.draft.revision.get() + 1),
                body: None,
            };
            Ok(ReviewedEnqueueOutcome::Queued {
                cleared_revision: rows.draft.revision,
            })
        }
    }

    fn revision(value: u64) -> DraftRevision {
        DraftRevision::new(value).unwrap()
    }

    fn op(value: u8) -> OperationId {
        OperationId::new([value; 16]).unwrap()
    }

    fn text() -> DirectText {
        DirectText::new("owned reviewed draft · नमस्ते".into()).unwrap()
    }

    fn fixture() -> (LocalWorkspace<Writer>, Rc<RefCell<Rows>>) {
        let owner = LinkOwner {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(2).unwrap(),
        };
        let route = DirectRoute::new(
            Scope {
                account: owner.account,
                generation: owner.generation,
                chat: ChatId::new([3; 16]).unwrap(),
            },
            AuthorId::new([4; 16]).unwrap(),
            AuthorId::new([5; 16]).unwrap(),
        )
        .unwrap();
        let rows = Rc::new(RefCell::new(Rows {
            draft: Draft {
                revision: revision(7),
                body: Some(text()),
            },
            intents: Vec::new(),
            attempts: 0,
        }));
        let mut workspace = LocalWorkspace::new(owner);
        workspace
            .admit_opened(Writer {
                owner,
                route,
                rows: rows.clone(),
            })
            .unwrap();
        (workspace, rows)
    }

    fn select(workspace: &mut LocalWorkspace<Writer>) -> (SelectionTicket, SavedThreadVisit) {
        let page = workspace.list_inbox(None).unwrap();
        workspace
            .open_choice(page.rows()[0].choice().unwrap())
            .unwrap()
            .into_parts()
    }

    #[test]
    fn intentional_review_queues_once_and_separates_duplicate_ack_from_new_success() {
        let (mut workspace, rows) = fixture();
        let (ticket, _visit) = select(&mut workspace);
        let preview = workspace
            .review_selected_draft(&ticket, revision(7), op(8))
            .unwrap();
        let duplicate = workspace
            .review_selected_draft(&ticket, revision(7), op(8))
            .unwrap();
        let stale_other = workspace
            .review_selected_draft(&ticket, revision(7), op(9))
            .unwrap();
        assert_eq!(preview.body_for(&ticket), Some(&text()));
        assert_eq!(preview.reviewed_revision(), revision(7));
        assert_eq!(rows.borrow().attempts, 0);

        let QueuedDraft {
            scope,
            operation,
            reviewed_revision,
        } = match workspace
            .queue_reviewed_draft(&ticket, preview, text())
            .unwrap()
        {
            QueueReceipt::Queued {
                request,
                cleared_revision,
            } => {
                assert_eq!(cleared_revision, revision(8));
                request
            }
            QueueReceipt::PreviouslyQueued { .. } => panic!("first real commit must be new"),
        };
        assert_eq!(operation, op(8));
        assert_eq!(reviewed_revision, revision(7));
        assert_eq!(rows.borrow().draft.body, None);

        assert_eq!(
            workspace.queue_reviewed_draft(&ticket, duplicate, text()),
            Ok(QueueReceipt::PreviouslyQueued {
                request: QueuedDraft {
                    scope,
                    operation,
                    reviewed_revision
                },
                current_state: State::Queued,
            })
        );
        assert_eq!(
            workspace.queue_reviewed_draft(&ticket, stale_other, text()),
            Err(OutboxError::StaleDraft)
        );
        assert_eq!(rows.borrow().intents.len(), 1);
    }

    #[test]
    fn expired_visit_wrong_text_and_new_draft_never_queue_a_reviewed_body() {
        let (mut workspace, rows) = fixture();
        let (first, _old) = select(&mut workspace);
        let prior = workspace
            .review_selected_draft(&first, revision(7), op(11))
            .unwrap();
        let (now, _selected) = select(&mut workspace);
        assert!(prior.body_for(&first).is_none());
        assert!(prior.body_for(&now).is_none());
        assert_eq!(
            workspace.queue_reviewed_draft(&now, prior, text()),
            Err(OutboxError::StaleScope)
        );

        let review = workspace
            .review_selected_draft(&now, revision(7), op(12))
            .unwrap();
        let other_body = DirectText::new("not the reviewed text".into()).unwrap();
        assert_eq!(
            workspace.queue_reviewed_draft(&now, review, other_body),
            Err(OutboxError::StaleDraft)
        );
        assert_eq!(rows.borrow().attempts, 0);

        let review = workspace
            .review_selected_draft(&now, revision(7), op(13))
            .unwrap();
        rows.borrow_mut().draft.revision = revision(8); // Same body but newer exact draft.
        assert_eq!(
            workspace.queue_reviewed_draft(&now, review, text()),
            Err(OutboxError::StaleDraft)
        );
        assert_eq!(rows.borrow().attempts, 1);
        assert!(rows.borrow().intents.is_empty());
        assert_eq!(rows.borrow().draft.body.as_ref(), Some(&text()));
    }

    fn settled<T>(mut reply: Pending<T>) -> std::result::Result<T, ReplyClosed> {
        match Pin::new(&mut reply).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("expected a terminal result after stepping the owner"),
        }
    }

    #[test]
    fn reviewed_bridge_allocates_after_current_revision_and_confirms_only_once() {
        let (mut workspace, rows) = fixture();
        let (retired, _old_visit) = select(&mut workspace);
        let (current, _visit) = select(&mut workspace);
        let allocated = Arc::new(AtomicU8::new(0));
        let count = allocated.clone();
        let (_, _, queue, mut pump, _) = bounded_with_stop_drafts_and_queue(workspace, move || {
            Some(op(count.fetch_add(1, SeqCst) + 1))
        });

        let stale = queue.try_review(retired, revision(7)).unwrap();
        let wrong_revision = queue.try_review(current.clone(), revision(6)).unwrap();
        drop(queue.try_review(current.clone(), revision(7)).unwrap());
        assert_eq!(pump.try_step(), Step::Ran);
        assert!(matches!(settled(stale), Ok(Err(OutboxError::StaleScope))));
        assert_eq!(pump.try_step(), Step::Ran);
        assert!(matches!(
            settled(wrong_revision),
            Ok(Err(OutboxError::StaleDraft))
        ));
        assert_eq!(pump.try_step(), Step::Cancelled);
        assert_eq!(allocated.load(SeqCst), 0);

        let pending = queue.try_review(current.clone(), revision(7)).unwrap();
        assert_eq!(allocated.load(SeqCst), 0);
        assert_eq!(pump.try_step(), Step::Ran);
        let (old_op, review) = settled(pending).unwrap().unwrap();
        assert_eq!(old_op, op(1));
        assert_eq!(review.body_for(&current), Some(&text()));
        let wrong = DirectText::new("not the reviewed bytes".into()).unwrap();
        let refused = queue.try_confirm(current.clone(), review, wrong).unwrap();
        assert_eq!(pump.try_step(), Step::Ran);
        assert!(matches!(settled(refused), Ok(Err(OutboxError::StaleDraft))));
        assert_eq!(rows.borrow().attempts, 0);

        let pending = queue.try_review(current.clone(), revision(7)).unwrap();
        assert_eq!(pump.try_step(), Step::Ran);
        let (_, cancelled) = settled(pending).unwrap().unwrap();
        drop(
            queue
                .try_confirm(current.clone(), cancelled, text())
                .unwrap(),
        );
        assert_eq!(pump.try_step(), Step::Cancelled);
        assert_eq!(rows.borrow().attempts, 0);

        let pending = queue.try_review(current.clone(), revision(7)).unwrap();
        assert_eq!(pump.try_step(), Step::Ran);
        let (operation, approved) = settled(pending).unwrap().unwrap();
        let scope = approved.scope_for(&current).unwrap();
        let receipt = queue
            .try_confirm(current.clone(), approved, text())
            .unwrap();
        assert_eq!(rows.borrow().attempts, 0);
        assert_eq!(pump.try_step(), Step::Ran);
        assert_eq!(
            settled(receipt).unwrap().unwrap(),
            QueueReceipt::Queued {
                request: QueuedDraft {
                    scope,
                    operation,
                    reviewed_revision: revision(7),
                },
                cleared_revision: revision(8),
            },
        );
        let no_requeue = queue.try_review(current, revision(7)).unwrap();
        assert_eq!(pump.try_step(), Step::Ran);
        assert!(matches!(
            settled(no_requeue),
            Ok(Err(OutboxError::StaleDraft))
        ));
        assert_eq!(allocated.load(SeqCst), 3);
        let rows = rows.borrow();
        assert_eq!(rows.attempts, 1);
        assert_eq!(rows.intents.len(), 1);
        assert_eq!(rows.intents[0].operation, operation);
        assert_eq!(rows.intents[0].body, text());
        assert!(rows.draft.body.is_none());
    }

    #[test]
    fn reviewed_bridge_shares_fifo_capacity_and_priority_stop_drops_confirm() {
        let (mut workspace, rows) = fixture();
        let (current, visit) = select(&mut workspace);
        let (reader, drafts, queue, mut pump, stop) =
            bounded_with_stop_drafts_and_queue(workspace, || Some(op(1)));
        let pending = queue.try_review(current.clone(), revision(7)).unwrap();
        assert_eq!(pump.try_step(), Step::Ran);
        let (_, approved) = settled(pending).unwrap().unwrap();

        let confirmed = queue
            .try_confirm(current.clone(), approved, text())
            .unwrap();
        let draft = drafts.try_prefill(current.clone()).unwrap();
        let readers = (2..MAX_QUEUED)
            .map(|_| reader.list(None).unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(
            queue.try_review(current.clone(), revision(7)),
            Err(SubmitError::Busy)
        ));
        stop.request_stop();
        assert!(matches!(
            queue.try_review(current, revision(7)),
            Err(SubmitError::Closed)
        ));
        assert_eq!(pump.try_step(), Step::Closed);
        assert!(!visit.is_current());
        assert!(matches!(settled(confirmed), Err(ReplyClosed)));
        assert!(matches!(settled(draft), Err(ReplyClosed)));
        assert!(
            readers
                .into_iter()
                .all(|reply| matches!(settled(reply), Err(ReplyClosed)))
        );
        assert_eq!(rows.borrow().attempts, 0);
        assert!(rows.borrow().intents.is_empty());
        assert_eq!(rows.borrow().draft.body.as_ref(), Some(&text()));
    }
}
