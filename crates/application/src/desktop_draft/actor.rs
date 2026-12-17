//! Exact local draft-write authority, owned by the account's serial actor.
//! No vault I/O, networking, startup effects, outbox fallback or dispatch.

use std::{
    num::NonZeroU64,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};
use wasabi_domain::inbound::DirectRoute;

use crate::{
    outbox::{Outbox, OutboxStore},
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

struct Selected {
    route: DirectRoute,
    visit: DraftVisit,
    vault: VaultReadPermit,
    last_attempt: Option<NonZeroU64>,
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
        self.retire();
        if session.status() == Status::RelinkRequired {
            return None;
        }
        let vault = session.local_read_permit(selected.scope())?;
        let visit = allocate_visit(&LAST_VISIT)?;
        self.selected = Some(Selected {
            route: selected,
            visit,
            vault,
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
        let Some(selected) = self.writer.selected.as_mut() else {
            return false;
        };
        if self.actual_selected != Some(selected.route)
            || self.session.status() == Status::RelinkRequired
            || !self
                .session
                .local_read_current(&selected.vault, selected.route.scope())
        {
            self.writer.retire();
            return false;
        }
        if key.scope != selected.route.scope()
            || key.visit != selected.visit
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
