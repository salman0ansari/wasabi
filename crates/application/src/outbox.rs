use std::{error::Error, fmt};

use wasabi_domain::{
    ContentId, DirectText, DraftRevision, Enqueue, FixedDispatchKey, Observation, OperationId,
    Scope, State,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxError {
    /// No writable current scope, including a different account/link generation.
    StaleScope,
    /// The operation exists with different intent, or the evidence key conflicts.
    Conflict,
    /// The expected draft revision no longer matches.
    StaleDraft,
    /// The operation is no longer safely cancellable or does not exist here.
    NotCancellable,
    /// Store could not provide a durable result. Do not assume a send occurred.
    Unavailable,
    /// Database is already open in another process or owner.
    Busy,
    /// Missing codec, unsupported schema, wrong key or corrupt database.
    CannotOpen,
}

impl fmt::Display for OutboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::StaleScope => "not the current account and link generation",
            Self::Conflict => "operation or evidence does not match committed identity",
            Self::StaleDraft => "the draft has changed",
            Self::NotCancellable => "this operation cannot be cancelled before handoff",
            Self::Unavailable => "the store could not provide a durable result",
            Self::Busy => "another application owner holds this store",
            Self::CannotOpen => "cannot open the encrypted store",
        })
    }
}

impl Error for OutboxError {}

pub type Result<T> = std::result::Result<T, OutboxError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub revision: DraftRevision,
    /// None is the retained revision of a cleared draft, not a new empty row.
    pub body: Option<DirectText>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bubble {
    pub operation: OperationId,
    pub body: DirectText,
    pub state: State,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub draft: Option<Draft>,
    /// Newest bounded page, in original display order.
    pub messages: Vec<Bubble>,
    pub has_older: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchClaim {
    pub key: FixedDispatchKey,
    pub body: DirectText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnqueueOutcome {
    pub state: State,
    pub inserted: bool,
    pub draft_cleared: bool,
}

/// One account coordinator owns this port on a writer thread. None of these
/// operations may call a provider, publish pixels or hold a transaction while
/// awaiting a network result.
pub trait OutboxStore {
    fn put_draft(
        &mut self,
        scope: Scope,
        expected: Option<DraftRevision>,
        body: DirectText,
    ) -> Result<DraftRevision>;

    fn enqueue(&mut self, intent: Enqueue) -> Result<EnqueueOutcome>;

    fn claim_next(&mut self, scope: Scope, content: ContentId) -> Result<Option<DispatchClaim>>;

    fn observe(&mut self, key: FixedDispatchKey, observation: Observation) -> Result<State>;

    fn cancel(&mut self, scope: Scope, operation: OperationId) -> Result<()>;

    /// Used at startup with exclusive ownership, before any claim is allowed.
    /// Ambiguous stored attempts never become Queued.
    fn recover_interrupted(&mut self) -> Result<usize>;

    fn snapshot(&mut self, scope: Scope) -> Result<Snapshot>;
}

/// Narrow read surface for the current local draft only. Implementations
/// must not enumerate messages, infer an absent revision, or open a vault.
pub trait DraftReadStore {
    fn read_draft_only(&mut self, scope: Scope) -> Result<Option<Draft>>;
}

/// Local commit/recovery entry point. A real coordinator may use it on a
/// dedicated writer thread. This type has no transport, background send loop or
/// default provider; receiving a claim never sends it.
pub struct Outbox<S> {
    store: S,
}

impl<S> Outbox<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }

    /// An already-authorized local use case borrows its port from the same
    /// admitted writer; it does not open, copy, or replace the store.
    pub(crate) fn store_mut(&mut self) -> &mut S {
        &mut self.store
    }
}

impl<S: OutboxStore> Outbox<S> {
    pub fn put_draft(
        &mut self,
        scope: Scope,
        expected: Option<DraftRevision>,
        body: DirectText,
    ) -> Result<DraftRevision> {
        self.store.put_draft(scope, expected, body)
    }

    pub fn enqueue(&mut self, intent: Enqueue) -> Result<EnqueueOutcome> {
        self.store.enqueue(intent)
    }

    pub fn claim_next(
        &mut self,
        scope: Scope,
        content: ContentId,
    ) -> Result<Option<DispatchClaim>> {
        self.store.claim_next(scope, content)
    }

    pub fn observe(&mut self, key: FixedDispatchKey, observation: Observation) -> Result<State> {
        self.store.observe(key, observation)
    }

    pub fn cancel(&mut self, scope: Scope, operation: OperationId) -> Result<()> {
        self.store.cancel(scope, operation)
    }

    pub fn recover_interrupted(&mut self) -> Result<usize> {
        self.store.recover_interrupted()
    }

    pub fn snapshot(&mut self, scope: Scope) -> Result<Snapshot> {
        self.store.snapshot(scope)
    }
}

impl<S: DraftReadStore> Outbox<S> {
    pub(crate) fn read_draft_only(&mut self, scope: Scope) -> Result<Option<Draft>> {
        self.store.read_draft_only(scope)
    }
}
