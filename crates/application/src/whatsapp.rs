//! Application-facing port for linked direct messaging. The composition
//! root chooses an implementation. This module names no SDK, endpoint,
//! pairing material, transport settings, or test selectors.

use std::{future::Future, pin::Pin};
use wasabi_domain::outbox::{ContentId, DirectText, FixedDispatchKey, Observation, Scope};

/// Stable claimed operation and immutable payload. The application
/// persists the exact key before creating the adapter's send future.
pub struct DispatchRequest {
    pub key: FixedDispatchKey,
    pub body: DirectText,
}

pub struct DispatchResult {
    pub key: FixedDispatchKey,
    pub observation: Observation,
}

impl DispatchResult {
    /// A result for a different account, link generation, chat, operation,
    /// or content ID supplies no evidence about this dispatch.
    pub fn for_key(self, expected: FixedDispatchKey) -> Option<Observation> {
        (self.key == expected).then_some(self.observation)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DirectReceiptKind {
    Delivered,
    Read,
}

/// Already authenticated as the exact direct counterpart for this scope.
/// The adapter must not project own-device echoes, partial fan-out, or
/// local SDK submission as a recipient receipt.
pub struct DirectReceipt {
    pub scope: Scope,
    pub content: ContentId,
    pub kind: DirectReceiptKind,
}

pub enum Evidence {
    /// Acceptance independently correlated to the exact persisted send.
    /// An SDK local handoff alone cannot produce this event.
    Accepted(FixedDispatchKey),
    DirectReceipt(DirectReceipt),
}

impl Evidence {
    pub fn scope(&self) -> Scope {
        match self {
            Self::Accepted(key) => key.scope,
            Self::DirectReceipt(receipt) => receipt.scope,
        }
    }
}

/// At most one scoped event per poll. A gap is not an empty result:
/// the application must reconcile before treating missing evidence as final.
pub enum EvidencePoll {
    Empty,
    Unavailable,
    Gap,
    Observed(Evidence),
}

pub type PortFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait WhatsAppPort: Send {
    /// Creating this future must not dispatch before its first poll. Once
    /// polled, cancellation or a missing result is ambiguous unless the
    /// adapter can positively prove that handoff never started.
    fn submit_direct(&mut self, request: DispatchRequest) -> PortFuture<'_, DispatchResult>;

    /// Read one piece of independently observed evidence from this exact
    /// scope, without writing a message, substituting a different session,
    /// or translating loss/overflow into an empty successful poll.
    fn poll_evidence(&mut self, scope: Scope) -> PortFuture<'_, EvidencePoll>;
}
