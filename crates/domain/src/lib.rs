//! Pure desktop application identities and transitions.

pub mod outbox;
pub use outbox::{
    AccountId, ChatId, ContentId, DirectText, DispatchKey, DraftRevision, Enqueue,
    FixedDispatchKey, LinkGeneration, Observation, OperationId, ProvenRefusal, Scope, State,
};

pub mod inbound;
