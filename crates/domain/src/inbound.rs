//! Typed identity for capture of a primary ordinary incoming direct message.
//! These IDs are local opaque mappings, not a wire-compatible encoding.

use std::fmt;

use crate::outbox::{DirectText, Scope};

macro_rules! opaque {
    ($name:ident) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        pub struct $name([u8; 16]);

        impl $name {
            pub fn new(bytes: [u8; 16]) -> Option<Self> {
                (bytes != [0; 16]).then_some(Self(bytes))
            }

            pub fn as_bytes(&self) -> &[u8; 16] {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "([redacted])"))
            }
        }
    };
}

opaque!(AuthorId);
opaque!(RemoteMessageId);

/// Bound by the account coordinator from its already verified ordinary direct
/// route. Never construct a route from a newly observed message's claim alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DirectRoute {
    scope: Scope,
    local: AuthorId,
    peer: AuthorId,
}

impl DirectRoute {
    pub fn new(scope: Scope, local: AuthorId, peer: AuthorId) -> Option<Self> {
        (local != peer).then_some(Self { scope, local, peer })
    }

    pub fn scope(self) -> Scope {
        self.scope
    }

    pub fn local(self) -> AuthorId {
        self.local
    }

    pub fn peer(self) -> AuthorId {
        self.peer
    }

    pub fn matches_incoming(self, original: OriginalKey) -> bool {
        original.scope == self.scope
            && original.sender == self.peer
            && original.recipient == self.local
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OriginalKey {
    pub scope: Scope,
    pub sender: AuthorId,
    pub recipient: AuthorId,
    pub message: RemoteMessageId,
}

/// Transport-boundary input. Only an authenticated, primary, non-expiring
/// ordinary direct text is eligible. Protected content, edits, disappearing
/// settings, history, quotes, forwards, wrappers and unsupported types require
/// a different capability. When any predicate is unknown, do not normalize
/// that event into this type. An actual adapter must prove its exact persisted
/// identity mapping and original direction before using this constructor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedDirectText {
    key: OriginalKey,
    body: DirectText,
    created_ms: i64,
}

impl ReceivedDirectText {
    pub fn new_primary_ordinary(
        key: OriginalKey,
        body: DirectText,
        created_ms: i64,
    ) -> Option<Self> {
        (key.sender != key.recipient && created_ms > 0).then_some(Self {
            key,
            body,
            created_ms,
        })
    }

    pub fn key(&self) -> OriginalKey {
        self.key
    }

    pub fn body(&self) -> &DirectText {
        &self.body
    }

    pub fn created_ms(&self) -> i64 {
        self.created_ms
    }
}
