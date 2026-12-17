//! Explicit versioned drafts on the existing exact selected workspace writer.

use wasabi_domain::inbound::DirectRoute;

use super::{LocalWorkspace, LocalWorkspaceWriter, SelectionTicket};
use crate::{
    desktop_draft::{SaveDraft, SaveDraftReply, actor::DraftPrefill},
    outbox::{DraftReadStore, OutboxError, OutboxStore, Result},
};

impl SelectionTicket {
    pub(crate) fn owns_draft_thread(&self, life: &crate::desktop_thread::VisitLife) -> bool {
        self.0.same(life)
    }
}

impl<W: LocalWorkspaceWriter + OutboxStore + DraftReadStore> LocalWorkspace<W> {
    fn selected_draft_route(&self, ticket: &SelectionTicket) -> Option<DirectRoute> {
        if !self.accepts_mount(ticket) {
            return None;
        }
        Some(self.mounted.as_ref()?.route)
    }

    /// One authorized draft row from the same admitted writer. The returned
    /// prefill retains the exact selected thread's revocable visit lifetime.
    pub fn prefill_selected_draft(&mut self, ticket: &SelectionTicket) -> Result<DraftPrefill> {
        let route = self
            .selected_draft_route(ticket)
            .ok_or(OutboxError::StaleScope)?;
        let writer = self.writer.as_mut().ok_or(OutboxError::StaleScope)?;
        self.drafts.prefill(writer, &self.session, route)
    }

    /// An explicit Save request for the still-current bound view. A stale
    /// selection/channel or mixed scope returns no reply without a write.
    /// The actual version CAS and non-reused attempt remain writer-owned.
    pub fn save_selected_draft(
        &mut self,
        ticket: &SelectionTicket,
        request: SaveDraft,
    ) -> Option<SaveDraftReply> {
        let route = self.selected_draft_route(ticket)?;
        if request.key().scope != route.scope() {
            return None;
        }
        let writer = self.writer.as_mut()?;
        Some(
            self.drafts
                .save(writer, &self.session, Some(route), request),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, num::NonZeroU64, rc::Rc};
    use wasabi_domain::{
        AccountId, ChatId, ContentId, DirectText, DraftRevision, Enqueue, FixedDispatchKey,
        LinkGeneration, Observation, OperationId, Scope, State, inbound::AuthorId,
    };

    use super::*;
    use crate::{
        desktop_draft::{DraftSaveKey, actor::DraftPrefillAuthority},
        desktop_thread::SavedThreadVisit,
        inbound::{self, Committed, CurrentWindow, EligibleText, InboundStore, ReceivedPage},
        outbox::{DispatchClaim, Draft, EnqueueOutcome, Snapshot},
        saved_inbox::{
            self, SavedInboxStore, SavedListQuery, SavedRouteCheck, SavedRoutePage,
            StoredDirectRoute,
        },
        session::LinkOwner,
    };

    struct Stored {
        recoveries: usize,
        reads: usize,
        cas: usize,
        draft: Draft,
    }

    struct Writer {
        owner: LinkOwner,
        route: DirectRoute,
        state: Rc<RefCell<Stored>>,
    }

    impl LocalWorkspaceWriter for Writer {
        fn exact_owner(&self) -> LinkOwner {
            self.owner
        }

        fn recover_before_admit(&mut self) -> Result<()> {
            self.recover_interrupted().map(|_| ())
        }
    }

    impl SavedInboxStore for Writer {
        fn list_saved(&mut self, query: SavedListQuery) -> saved_inbox::Result<SavedRoutePage> {
            assert!(query.owner() == self.owner);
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
            unreachable!("draft does not insert inbound messages")
        }

        fn read_current(&mut self, _: CurrentWindow) -> inbound::Result<ReceivedPage> {
            unreachable!("draft does not read received pages")
        }
    }

    impl DraftReadStore for Writer {
        fn read_draft_only(&mut self, scope: Scope) -> Result<Option<Draft>> {
            assert_eq!(scope, self.route.scope());
            let mut state = self.state.borrow_mut();
            state.reads += 1;
            Ok(Some(state.draft.clone()))
        }
    }

    impl OutboxStore for Writer {
        fn put_draft(
            &mut self,
            scope: Scope,
            expected: Option<DraftRevision>,
            body: DirectText,
        ) -> Result<DraftRevision> {
            assert_eq!(scope, self.route.scope());
            let mut state = self.state.borrow_mut();
            state.cas += 1;
            if expected != Some(state.draft.revision) {
                return Err(OutboxError::StaleDraft);
            }
            let revision = DraftRevision::new(state.draft.revision.get() + 1).unwrap();
            state.draft = Draft {
                revision,
                body: Some(body),
            };
            Ok(revision)
        }

        fn enqueue(&mut self, _: Enqueue) -> Result<EnqueueOutcome> {
            unreachable!("draft does not enqueue a message")
        }

        fn claim_next(&mut self, _: Scope, _: ContentId) -> Result<Option<DispatchClaim>> {
            unreachable!("draft does not claim a message")
        }

        fn observe(&mut self, _: FixedDispatchKey, _: Observation) -> Result<State> {
            unreachable!()
        }

        fn cancel(&mut self, _: Scope, _: OperationId) -> Result<()> {
            unreachable!()
        }

        fn recover_interrupted(&mut self) -> Result<usize> {
            self.state.borrow_mut().recoveries += 1;
            Ok(0)
        }

        fn snapshot(&mut self, _: Scope) -> Result<Snapshot> {
            unreachable!("draft does not load the message snapshot")
        }
    }

    fn writer() -> Writer {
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
        Writer {
            owner,
            route,
            state: Rc::new(RefCell::new(Stored {
                recoveries: 0,
                reads: 0,
                cas: 0,
                draft: Draft {
                    revision: DraftRevision::new(7).unwrap(),
                    body: None,
                },
            })),
        }
    }

    fn selected(workspace: &mut LocalWorkspace<Writer>) -> (SelectionTicket, SavedThreadVisit) {
        let page = workspace.list_inbox(None).unwrap();
        let choice = page.rows()[0].choice().unwrap();
        workspace.open_choice(choice).unwrap().into_parts()
    }

    fn request(
        authority: &DraftPrefillAuthority,
        attempt: u64,
        expected: Option<DraftRevision>,
    ) -> SaveDraft {
        SaveDraft::new(
            DraftSaveKey {
                scope: authority.scope(),
                visit: authority.visit(),
                attempt: NonZeroU64::new(attempt).unwrap(),
                expected,
            },
            DirectText::new("owned fixture draft".to_owned()).unwrap(),
        )
    }

    #[test]
    fn prefill_and_explicit_cas_share_one_admitted_writer_without_snapshot_or_send() {
        let writer = writer();
        let state = writer.state.clone();
        let mut workspace = LocalWorkspace::new(writer.owner);
        workspace.admit_opened(writer).unwrap();
        let (ticket, _visit) = selected(&mut workspace);
        assert_eq!(state.borrow().recoveries, 1);
        assert_eq!(state.borrow().reads, 0);
        assert_eq!(state.borrow().cas, 0);

        let (authority, stored) = workspace
            .prefill_selected_draft(&ticket)
            .unwrap()
            .into_parts();
        let stored = stored.unwrap();
        assert_eq!(stored.body, None); // cleared body still retains the CAS revision
        assert!(authority.is_current());
        assert_eq!(state.borrow().reads, 1);
        let save = request(&authority, 1, Some(stored.revision));
        let key = save.key();
        let revision = workspace
            .save_selected_draft(&ticket, save)
            .unwrap()
            .match_request(key)
            .unwrap()
            .unwrap();
        assert!(revision > stored.revision);
        assert_eq!(state.borrow().cas, 1);
        let repeat = request(&authority, 1, Some(revision));
        let key = repeat.key();
        assert_eq!(
            workspace
                .save_selected_draft(&ticket, repeat)
                .unwrap()
                .match_request(key),
            Some(Err(OutboxError::StaleScope)),
        );
        assert_eq!(state.borrow().cas, 1);
    }

    #[test]
    fn replaced_closed_or_locked_visit_rejects_even_a_same_route_save_or_prefill() {
        let writer = writer();
        let owner = writer.owner;
        let state = writer.state.clone();
        let mut workspace = LocalWorkspace::new(owner);
        workspace.admit_opened(writer).unwrap();
        let (old_ticket, old_view) = selected(&mut workspace);
        let (old_authority, _) = workspace
            .prefill_selected_draft(&old_ticket)
            .unwrap()
            .into_parts();
        let old_save = request(&old_authority, 1, None);

        let (ticket, view) = selected(&mut workspace);
        assert_eq!(old_view.scope(), view.scope());
        assert!(!old_authority.is_current());
        assert!(matches!(
            workspace.prefill_selected_draft(&old_ticket),
            Err(OutboxError::StaleScope)
        ));
        assert!(
            workspace
                .save_selected_draft(&old_ticket, old_save.clone())
                .is_none()
        );
        let old_key = old_save.key();
        assert_eq!(
            workspace
                .save_selected_draft(&ticket, old_save)
                .unwrap()
                .match_request(old_key),
            Some(Err(OutboxError::StaleScope)),
        );

        let (authority, _) = workspace
            .prefill_selected_draft(&ticket)
            .unwrap()
            .into_parts();
        let pending = request(&authority, 1, None);
        drop(view); // the live read view can disappear before the actor receives close
        assert!(!authority.is_current());
        assert!(!workspace.accepts_mount(&ticket));
        assert!(workspace.save_selected_draft(&ticket, pending).is_none());
        assert!(matches!(
            workspace.prefill_selected_draft(&ticket),
            Err(OutboxError::StaleScope)
        ));

        let (next, _view) = selected(&mut workspace);
        let (next_authority, _) = workspace
            .prefill_selected_draft(&next)
            .unwrap()
            .into_parts();
        workspace.lock();
        assert!(!next_authority.is_current());
        assert!(
            workspace
                .save_selected_draft(&next, request(&next_authority, 1, None))
                .is_none()
        );
        assert!(matches!(
            workspace.prefill_selected_draft(&next),
            Err(OutboxError::StaleScope)
        ));
        assert_eq!(state.borrow().reads, 3);
        assert_eq!(state.borrow().cas, 0);
    }

    fn settled<T>(reply: crate::local_workspace::bridge::Pending<T>) -> ResultReply<T> {
        use std::{
            future::Future,
            pin::pin,
            task::{Context, Poll, Waker},
        };
        let mut reply = pin!(reply);
        match reply.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => result,
            Poll::Pending => panic!("manual pump did not settle the completed command"),
        }
    }

    type ResultReply<T> = std::result::Result<T, crate::local_workspace::bridge::ReplyClosed>;

    #[test]
    fn draft_bridge_rechecks_same_scope_selection_at_dequeue_before_store() {
        use crate::local_workspace::bridge::{Step, bounded_with_drafts};

        let writer = writer();
        let state = writer.state.clone();
        let mut workspace = LocalWorkspace::new(writer.owner);
        workspace.admit_opened(writer).unwrap();
        let (ticket, first) = selected(&mut workspace);
        let page = workspace.list_inbox(None).unwrap();
        let choice = page.rows()[0].choice().unwrap().clone();
        let (client, drafts, mut pump) = bounded_with_drafts(workspace);
        let prefill = drafts.try_prefill(ticket.clone()).unwrap();
        assert_eq!(state.borrow().reads, 0);
        assert_eq!(pump.try_step(), Step::Ran);
        let (old_authority, old_body) = settled(prefill).unwrap().unwrap().into_parts();
        let old_save = request(&old_authority, 1, Some(old_body.unwrap().revision));

        let open = client.open(choice.clone()).unwrap();
        let stale_read = drafts.try_prefill(ticket.clone()).unwrap();
        let stale_save = drafts.try_save(ticket, old_save.clone()).unwrap();
        assert!(first.is_current());
        assert_eq!(pump.try_step(), Step::Ran);
        let (next_ticket, next) = settled(open)
            .unwrap()
            .unwrap()
            .into_matching_choice(&choice)
            .unwrap();
        assert_eq!(first.scope(), next.scope());
        assert!(!old_authority.is_current());
        assert_eq!(pump.try_step(), Step::Ran);
        assert!(matches!(
            settled(stale_read),
            Ok(Err(OutboxError::StaleScope))
        ));
        assert_eq!(pump.try_step(), Step::Ran);
        assert!(settled(stale_save).unwrap().is_none());

        let old_key = old_save.key();
        let mix = drafts.try_save(next_ticket.clone(), old_save).unwrap();
        assert_eq!(pump.try_step(), Step::Ran);
        assert_eq!(
            settled(mix).unwrap().unwrap().match_request(old_key),
            Some(Err(OutboxError::StaleScope)),
        );
        assert_eq!(state.borrow().reads, 1);
        assert_eq!(state.borrow().cas, 0);

        let new_prefill = drafts.try_prefill(next_ticket.clone()).unwrap();
        assert_eq!(pump.try_step(), Step::Ran);
        let (authority, body) = settled(new_prefill).unwrap().unwrap().into_parts();
        let save = request(&authority, 1, Some(body.unwrap().revision));
        let key = save.key();
        let success = drafts.try_save(next_ticket, save).unwrap();
        assert_eq!(state.borrow().cas, 0);
        assert_eq!(pump.try_step(), Step::Ran);
        assert!(
            settled(success)
                .unwrap()
                .unwrap()
                .match_request(key)
                .unwrap()
                .is_ok()
        );
        assert_eq!(state.borrow().cas, 1);
    }

    #[test]
    fn draft_bridge_shares_capacity_cancels_on_drop_and_never_drains_after_shutdown() {
        use crate::local_workspace::bridge::{
            MAX_QUEUED, ReplyClosed, Step, SubmitError, bounded_with_stop_and_drafts,
        };

        let writer = writer();
        let state = writer.state.clone();
        let mut workspace = LocalWorkspace::new(writer.owner);
        workspace.admit_opened(writer).unwrap();
        let (ticket, _view) = selected(&mut workspace);
        let (authority, row) = workspace
            .prefill_selected_draft(&ticket)
            .unwrap()
            .into_parts();
        let command = request(&authority, 1, Some(row.unwrap().revision));
        let (client, drafts, mut pump, stop) = bounded_with_stop_and_drafts(workspace);

        let mut inbox_backlog = Vec::new();
        for _ in 0..MAX_QUEUED {
            inbox_backlog.push(client.list(None).unwrap());
        }
        assert!(matches!(
            drafts.try_save(ticket.clone(), command.clone()),
            Err(SubmitError::Busy)
        ));
        drop(inbox_backlog);
        for _ in 0..MAX_QUEUED {
            assert_eq!(pump.try_step(), Step::Cancelled);
        }

        drop(drafts.try_prefill(ticket.clone()).unwrap());
        drop(drafts.try_save(ticket.clone(), command.clone()).unwrap());
        assert_eq!(pump.try_step(), Step::Cancelled);
        assert_eq!(pump.try_step(), Step::Cancelled);
        assert_eq!(state.borrow().reads, 1);
        assert_eq!(state.borrow().cas, 0);

        let abandoned = drafts.try_save(ticket.clone(), command.clone()).unwrap();
        stop.request_stop();
        assert_eq!(pump.try_step(), Step::Closed);
        assert!(!authority.is_current());
        assert!(matches!(settled(abandoned), Err(ReplyClosed)));
        assert!(matches!(
            drafts.try_save(ticket, command),
            Err(SubmitError::Closed)
        ));
        assert_eq!(state.borrow().cas, 0);
    }
}
