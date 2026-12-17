//! Exact local draft-write authority, owned by the account's serial actor.
//! No vault I/O, networking, startup effects, outbox fallback or dispatch.

use std::{
    num::NonZeroU64,
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Relaxed, SeqCst},
        },
    },
};
use wasabi_domain::{Scope, inbound::DirectRoute};

use crate::{
    desktop_thread::VisitLife,
    local_workspace::SelectionTicket,
    outbox::{Draft, DraftReadStore, Outbox, OutboxError, OutboxStore, Result},
    session::{SessionGate, Status, VaultReadPermit},
};

use super::{
    DraftSaveKey, DraftVisit, DraftWriteGate, SaveDraft, SaveDraftReply, save_desktop_draft,
};

// A process-local selection incarnation cannot repeat even if the writer is
// replaced while an old UI callback is still queued. No IDs are persisted.
static LAST_VISIT: AtomicU64 = AtomicU64::new(0);

fn allocate_visit(counter: &AtomicU64) -> Option<DraftVisit> {
    let mut previous = counter.load(Relaxed);
    loop {
        let next = NonZeroU64::new(previous.checked_add(1)?)?;
        match counter.compare_exchange_weak(previous, next.get(), Relaxed, Relaxed) {
            Ok(_) => return Some(DraftVisit::new(next)),
            Err(actual) => previous = actual,
        }
    }
}

/// In-process presentation guard from the actual mounted writer visit. It
/// becomes false after either the writer visit or vault epoch is retired.
pub struct DraftPrefillAuthority {
    scope: Scope,
    visit: DraftVisit,
    vault: VaultReadPermit,
    current: Arc<AtomicBool>,
    thread: Option<VisitLife>,
}

impl DraftPrefillAuthority {
    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn visit(&self) -> DraftVisit {
        self.visit
    }

    /// Only a selected workspace prefill can qualify a native selected-draft
    /// action. Another live actor's ticket cannot substitute for this visit.
    pub fn owns_selected_thread(&self, ticket: &SelectionTicket) -> bool {
        self.is_current()
            && self
                .thread
                .as_ref()
                .is_some_and(|life| ticket.owns_draft_thread(life))
    }

    pub fn is_current(&self) -> bool {
        self.current.load(SeqCst)
            && self.vault.live_for(self.scope)
            && self.thread.as_ref().is_none_or(VisitLife::live)
    }
}

/// Exact saved revision, including a revision with a cleared body. None here
/// is a real empty-row result; a failed read produces no seed at all.
pub struct DraftPrefill {
    authority: DraftPrefillAuthority,
    saved: Option<Draft>,
}

impl DraftPrefill {
    pub fn into_parts(self) -> (DraftPrefillAuthority, Option<Draft>) {
        (self.authority, self.saved)
    }
}

struct Selected {
    route: DirectRoute,
    authority: DraftPrefillAuthority,
    last_attempt: Option<NonZeroU64>,
}

impl Drop for Selected {
    fn drop(&mut self) {
        self.authority.current.store(false, SeqCst);
    }
}

/// A local write guard, not an account discovery or selection service. Keep
/// this in the same actor as the trusted current route, SessionGate and Outbox.
/// A UI's visit/request IDs alone never create a selection or grant write access.
#[derive(Default)]
pub struct DraftWriter {
    selected: Option<Selected>,
}

impl DraftWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// The actor calls only after deliberately selecting this actual locally
    /// saved ordinary direct route. Do not call this in response to Save.
    /// Even reselecting the same route retires all prior UI requests.
    pub fn select(&mut self, session: &SessionGate, selected: DirectRoute) -> Option<DraftVisit> {
        self.select_for(session, selected, None)
    }

    pub(crate) fn select_thread(
        &mut self,
        session: &SessionGate,
        selected: DirectRoute,
        life: VisitLife,
    ) -> Option<DraftVisit> {
        self.select_for(session, selected, Some(life))
    }

    fn select_for(
        &mut self,
        session: &SessionGate,
        selected: DirectRoute,
        thread: Option<VisitLife>,
    ) -> Option<DraftVisit> {
        self.retire();
        if session.status() == Status::RelinkRequired
            || thread.as_ref().is_some_and(|life| !life.live())
        {
            return None;
        }
        let vault = session.local_read_permit(selected.scope())?;
        let visit = allocate_visit(&LAST_VISIT)?;
        self.selected = Some(Selected {
            route: selected,
            authority: DraftPrefillAuthority {
                scope: selected.scope(),
                visit,
                vault,
                current: Arc::new(AtomicBool::new(true)),
                thread,
            },
            last_attempt: None,
        });
        Some(visit)
    }

    /// Called on lock, navigation, window closure or account/route loss.
    /// SessionGate lock also revokes its original permit independently, even if
    /// the actor has not yet discarded this retained selection.
    pub fn retire(&mut self) {
        self.selected = None;
    }

    fn current_selected(
        &mut self,
        session: &SessionGate,
        actual_selected: Option<DirectRoute>,
    ) -> Option<&mut Selected> {
        let current = self.selected.as_ref().is_some_and(|selected| {
            actual_selected == Some(selected.route)
                && session.status() != Status::RelinkRequired
                && selected.authority.is_current()
                && session.local_read_current(&selected.authority.vault, selected.route.scope())
        });
        if !current {
            self.retire();
        }
        self.selected.as_mut()
    }

    /// On the same writer owner and already deliberately mounted local route.
    /// Reads only the one versioned draft row; there is no optimistic empty
    /// fallback, store opening, protocol data, or background work.
    pub fn prefill<S: OutboxStore + DraftReadStore>(
        &mut self,
        outbox: &mut Outbox<S>,
        session: &SessionGate,
        actual_selected: DirectRoute,
    ) -> Result<DraftPrefill> {
        let selected = self
            .current_selected(session, Some(actual_selected))
            .ok_or(OutboxError::StaleScope)?;
        let scope = selected.route.scope();
        let authority = DraftPrefillAuthority {
            scope,
            visit: selected.authority.visit,
            vault: selected.authority.vault.clone(),
            current: selected.authority.current.clone(),
            thread: selected.authority.thread.clone(),
        };
        let saved = outbox.read_draft_only(scope)?;
        if !authority.is_current() {
            self.retire();
            return Err(OutboxError::StaleScope);
        }
        Ok(DraftPrefill { authority, saved })
    }

    /// Invoke on the serial owner, with its actual current selected route
    /// (never one supplied by the Save command). No await between gate and CAS.
    pub fn save<S: OutboxStore>(
        &mut self,
        outbox: &mut Outbox<S>,
        session: &SessionGate,
        actual_selected: Option<DirectRoute>,
        request: SaveDraft,
    ) -> SaveDraftReply {
        save_desktop_draft(
            outbox,
            &mut Admission {
                writer: self,
                session,
                actual_selected,
            },
            request,
        )
    }
}

struct Admission<'actor> {
    writer: &'actor mut DraftWriter,
    session: &'actor SessionGate,
    actual_selected: Option<DirectRoute>,
}

impl DraftWriteGate for Admission<'_> {
    fn admit(&mut self, key: DraftSaveKey) -> bool {
        let Some(selected) = self
            .writer
            .current_selected(self.session, self.actual_selected)
        else {
            return false;
        };
        if key.scope != selected.route.scope()
            || key.visit != selected.authority.visit
            || selected
                .last_attempt
                .is_some_and(|used| key.attempt <= used)
        {
            return false;
        }
        // Consume before the CAS, including when the store reports a conflict
        // or unknown result. Replaying the same action never attempts it again.
        selected.last_attempt = Some(key.attempt);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        outbox::{DispatchClaim, EnqueueOutcome, OutboxError, Result, Snapshot},
        session::LinkOwner,
    };
    use wasabi_domain::{
        AccountId, ChatId, ContentId, DirectText, DraftRevision, Enqueue, FixedDispatchKey,
        LinkGeneration, Observation, OperationId, Scope, State, inbound::AuthorId,
    };

    type Seen = Vec<(Scope, Option<DraftRevision>)>;

    struct CasRecorder<'a> {
        seen: &'a mut Seen,
        current: Option<DraftRevision>,
    }

    impl OutboxStore for CasRecorder<'_> {
        fn put_draft(
            &mut self,
            scope: Scope,
            expected: Option<DraftRevision>,
            _: DirectText,
        ) -> Result<DraftRevision> {
            self.seen.push((scope, expected));
            if expected != self.current {
                return Err(OutboxError::StaleDraft);
            }
            let revision = DraftRevision::new(self.current.map_or(1, |rev| rev.get() + 1)).unwrap();
            self.current = Some(revision);
            Ok(revision)
        }

        fn enqueue(&mut self, _: Enqueue) -> Result<EnqueueOutcome> {
            unreachable!("save cannot dispatch")
        }
        fn claim_next(&mut self, _: Scope, _: ContentId) -> Result<Option<DispatchClaim>> {
            unreachable!()
        }
        fn observe(&mut self, _: FixedDispatchKey, _: Observation) -> Result<State> {
            unreachable!()
        }
        fn cancel(&mut self, _: Scope, _: OperationId) -> Result<()> {
            unreachable!()
        }
        fn recover_interrupted(&mut self) -> Result<usize> {
            unreachable!()
        }
        fn snapshot(&mut self, _: Scope) -> Result<Snapshot> {
            unreachable!()
        }
    }

    impl DraftReadStore for CasRecorder<'_> {
        fn read_draft_only(&mut self, expected: Scope) -> Result<Option<Draft>> {
            assert_eq!(expected, fixture().1.scope());
            Ok(self.current.map(|revision| Draft {
                revision,
                body: None,
            }))
        }
    }

    #[test]
    fn prefill_has_exact_cleared_revision_and_is_revoked_with_actor_selection() {
        let (mut session, route) = fixture();
        let mut writer = DraftWriter::new();
        let mut seen = Vec::new();
        let saved = DraftRevision::new(37).unwrap();
        let mut store = Outbox::new(CasRecorder {
            seen: &mut seen,
            current: Some(saved),
        });
        assert!(matches!(
            writer.prefill(&mut store, &session, route),
            Err(OutboxError::StaleScope)
        ));
        session.unlock();
        let visit = writer.select(&session, route).unwrap();
        let (authority, row) = writer
            .prefill(&mut store, &session, route)
            .unwrap()
            .into_parts();
        assert_eq!(authority.scope(), route.scope());
        assert_eq!(authority.visit(), visit);
        assert!(authority.is_current());
        assert_eq!(
            row,
            Some(Draft {
                revision: saved,
                body: None
            })
        );
        writer.select(&session, route).unwrap();
        assert!(!authority.is_current());
        let (fresh, _) = writer
            .prefill(&mut store, &session, route)
            .unwrap()
            .into_parts();
        assert!(fresh.is_current());
        session.lock();
        assert!(!fresh.is_current());
        assert!(seen.is_empty());
    }

    fn fixture() -> (SessionGate, DirectRoute) {
        let owner = LinkOwner {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(2).unwrap(),
        };
        let scope = Scope {
            account: owner.account,
            generation: owner.generation,
            chat: ChatId::new([3; 16]).unwrap(),
        };
        (SessionGate::new(owner), route(scope, 5))
    }

    fn route(scope: Scope, peer: u8) -> DirectRoute {
        DirectRoute::new(
            scope,
            AuthorId::new([4; 16]).unwrap(),
            AuthorId::new([peer; 16]).unwrap(),
        )
        .unwrap()
    }

    fn request(
        scope: Scope,
        visit: DraftVisit,
        attempt: u64,
        expected: Option<DraftRevision>,
    ) -> SaveDraft {
        SaveDraft::new(
            DraftSaveKey {
                scope,
                visit,
                attempt: NonZeroU64::new(attempt).unwrap(),
                expected,
            },
            DirectText::new("owned fixture draft".to_owned()).unwrap(),
        )
    }

    fn apply(
        writer: &mut DraftWriter,
        store: &mut Outbox<CasRecorder<'_>>,
        session: &SessionGate,
        selected: Option<DirectRoute>,
        request: SaveDraft,
    ) -> Result<DraftRevision> {
        let key = request.key();
        writer
            .save(store, session, selected, request)
            .match_request(key)
            .unwrap()
    }

    #[test]
    fn visit_allocation_never_wraps() {
        let counter = AtomicU64::new(u64::MAX - 1);
        assert_eq!(
            allocate_visit(&counter),
            Some(DraftVisit::new(NonZeroU64::MAX))
        );
        assert_eq!(allocate_visit(&counter), None);
    }

    #[test]
    fn local_save_uses_store_cas_and_consumes_failed_and_out_of_order_attempts() {
        let (mut session, route) = fixture();
        let mut writer = DraftWriter::new();
        assert!(writer.select(&session, route).is_none());
        session.unlock();
        assert_eq!(session.status(), Status::Paused);
        let visit = writer.select(&session, route).unwrap();
        let mut seen = Vec::new();
        let mut store = Outbox::new(CasRecorder {
            seen: &mut seen,
            current: None,
        });
        let scope = route.scope();
        let selected = Some(route);
        let first = apply(
            &mut writer,
            &mut store,
            &session,
            selected,
            request(scope, visit, 2, None),
        )
        .unwrap();
        let refused = Err(OutboxError::StaleScope);
        for stale in [1, 2] {
            assert_eq!(
                apply(
                    &mut writer,
                    &mut store,
                    &session,
                    selected,
                    request(scope, visit, stale, Some(first))
                ),
                refused,
            );
        }
        assert_eq!(
            apply(
                &mut writer,
                &mut store,
                &session,
                selected,
                request(scope, visit, 3, None)
            ),
            Err(OutboxError::StaleDraft),
        );
        assert_eq!(
            apply(
                &mut writer,
                &mut store,
                &session,
                selected,
                request(scope, visit, 3, Some(first))
            ),
            refused,
        );
        let second = apply(
            &mut writer,
            &mut store,
            &session,
            selected,
            request(scope, visit, 4, Some(first)),
        )
        .unwrap();
        assert!(second > first);
        assert_eq!(
            seen,
            vec![(scope, None), (scope, None), (scope, Some(first))]
        );
    }

    #[test]
    fn full_route_change_retires_visit_and_same_scope_cannot_restore_it() {
        let (mut session, selected) = fixture();
        session.unlock();
        let mut writer = DraftWriter::new();
        let old_visit = writer.select(&session, selected).unwrap();
        let scope = selected.scope();
        let mut seen = Vec::new();
        let mut store = Outbox::new(CasRecorder {
            seen: &mut seen,
            current: None,
        });
        for actual in [Some(route(scope, 6)), Some(selected)] {
            assert_eq!(
                apply(
                    &mut writer,
                    &mut store,
                    &session,
                    actual,
                    request(scope, old_visit, 1, None)
                ),
                Err(OutboxError::StaleScope),
            );
        }
        let now = writer.select(&session, selected).unwrap();
        assert_ne!(old_visit, now);
        let other_scope = Scope {
            chat: ChatId::new([7; 16]).unwrap(),
            ..scope
        };
        assert_eq!(
            apply(
                &mut writer,
                &mut store,
                &session,
                Some(selected),
                request(other_scope, now, 2, None)
            ),
            Err(OutboxError::StaleScope),
        );
        assert!(
            apply(
                &mut writer,
                &mut store,
                &session,
                Some(selected),
                request(scope, now, 1, None)
            )
            .is_ok()
        );
        assert_eq!(seen, vec![(scope, None)]);
    }

    #[test]
    fn lock_reopen_and_actor_replacement_never_accept_old_visit() {
        let (mut session, route) = fixture();
        session.unlock();
        let mut writer = DraftWriter::new();
        let visit = writer.select(&session, route).unwrap();
        let scope = route.scope();
        let mut seen = Vec::new();
        let mut store = Outbox::new(CasRecorder {
            seen: &mut seen,
            current: None,
        });
        session.lock();
        // Lock and unlock can finish before the queued command reaches the
        // writer. The old permit does not become current in the fresh epoch.
        session.unlock();
        assert_eq!(
            apply(
                &mut writer,
                &mut store,
                &session,
                Some(route),
                request(scope, visit, 1, None)
            ),
            Err(OutboxError::StaleScope),
        );

        let mut replacement = DraftWriter::new();
        let fresh = replacement.select(&session, route).unwrap();
        assert_ne!(visit, fresh);
        assert_eq!(
            apply(
                &mut replacement,
                &mut store,
                &session,
                Some(route),
                request(scope, visit, 1, None)
            ),
            Err(OutboxError::StaleScope),
        );
        replacement.retire();
        assert_eq!(
            apply(
                &mut replacement,
                &mut store,
                &session,
                Some(route),
                request(scope, fresh, 1, None)
            ),
            Err(OutboxError::StaleScope),
        );
        assert!(seen.is_empty());
    }
}
