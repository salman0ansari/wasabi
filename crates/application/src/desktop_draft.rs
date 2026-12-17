//! The desktop's explicit save path. No transport or provider is accepted here.

pub mod actor;

use std::num::NonZeroU64;

use crate::outbox::{Outbox, OutboxError, OutboxStore};
use wasabi_domain::outbox::{DirectText, DraftRevision, Scope};

/// Opaque incarnation allocated by the desktop coordinator for one selected
/// route. Do not reuse on reopen, reselection, unlock or new window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DraftVisit(NonZeroU64);

impl DraftVisit {
    pub fn new(incarnation: NonZeroU64) -> Self {
        Self(incarnation)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DraftSaveKey {
    pub scope: Scope,
    pub visit: DraftVisit,
    pub attempt: NonZeroU64,
    pub expected: Option<DraftRevision>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveDraft {
    key: DraftSaveKey,
    body: DirectText,
}

impl SaveDraft {
    pub fn new(key: DraftSaveKey, body: DirectText) -> Self {
        Self { key, body }
    }

    pub fn key(&self) -> DraftSaveKey {
        self.key
    }

    pub fn body(&self) -> &DirectText {
        &self.body
    }
}

pub struct SaveDraftReply {
    key: DraftSaveKey,
    outcome: Result<DraftRevision, OutboxError>,
}

impl SaveDraftReply {
    /// A receipt is useless outside the exact still-pending request. It never
    /// carries draft bytes and cannot be constructed by the UI.
    pub fn match_request(self, key: DraftSaveKey) -> Option<Result<DraftRevision, OutboxError>> {
        (self.key == key).then_some(self.outcome)
    }
}

/// This must be owned by the same serial actor as the local writer. It checks
/// the current unlocked vault, selected exact route and visit, and admits a
/// non-reused attempt token once. No UI-side callback supplies this authority.
pub trait DraftWriteGate {
    fn admit(&mut self, key: DraftSaveKey) -> bool;
}

/// No asynchronous work or provider call between actor admission and the
/// actual store CAS. The store still verifies exact Scope and expected revision.
pub fn save_desktop_draft<S: OutboxStore>(
    outbox: &mut Outbox<S>,
    gate: &mut impl DraftWriteGate,
    request: SaveDraft,
) -> SaveDraftReply {
    let SaveDraft { key, body } = request;
    let outcome = if gate.admit(key) {
        outbox.put_draft(key.scope, key.expected, body)
    } else {
        Err(OutboxError::StaleScope)
    };
    let outcome = outcome.and_then(|revision| {
        if key.expected.is_some_and(|old| revision <= old) {
            Err(OutboxError::Unavailable)
        } else {
            Ok(revision)
        }
    });
    SaveDraftReply { key, outcome }
}
