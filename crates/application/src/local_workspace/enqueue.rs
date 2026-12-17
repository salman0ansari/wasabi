//! Explicit local review and queueing of an already saved ordinary direct
//! draft. No composer/bridge wiring, provider work, or dispatch claim.

use wasabi_domain::{
    DirectText, DraftRevision, Enqueue, OperationId, Scope, State, inbound::DirectRoute,
};

use crate::{
    outbox::{DraftReadStore, EnqueueOutcome, OutboxError, Result},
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
    fn enqueue_exact_reviewed_draft(&mut self, intent: ExactDraftIntent) -> Result<EnqueueOutcome>;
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
    Queued(QueuedDraft),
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
        Ok(DraftQueueReview {
            original: ticket.clone(),
            vault,
            intent: ExactDraftIntent {
                route,
                revision: expected,
                operation,
                body: stored,
            },
        })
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
            EnqueueOutcome {
                state: State::Queued,
                inserted: true,
                draft_cleared: true,
            } => Ok(QueueReceipt::Queued(request)),
            EnqueueOutcome {
                state,
                inserted: false,
                draft_cleared: false,
            } => Ok(QueueReceipt::PreviouslyQueued {
                request,
                current_state: state,
            }),
            // Never advertise a newly queued draft without the exact durable
            // projection and clear result promised by the stricter writer.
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
    use std::{cell::RefCell, rc::Rc};

    use wasabi_domain::{AccountId, ChatId, LinkGeneration, inbound::AuthorId};

    use crate::{
        desktop_thread::SavedThreadVisit,
        inbound::{self, Committed, CurrentWindow, EligibleText, InboundStore, ReceivedPage},
        outbox::Draft,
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

    impl ReviewedDraftQueueStore for Writer {
        fn enqueue_exact_reviewed_draft(
            &mut self,
            intent: ExactDraftIntent,
        ) -> Result<EnqueueOutcome> {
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
                return Ok(EnqueueOutcome {
                    state: State::Queued,
                    inserted: false,
                    draft_cleared: false,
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
            Ok(EnqueueOutcome {
                state: State::Queued,
                inserted: true,
                draft_cleared: true,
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
            QueueReceipt::Queued(value) => value,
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
}
