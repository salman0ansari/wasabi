use std::{fmt, num::NonZeroU64};

macro_rules! opaque_id {
    ($name:ident) => {
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

opaque_id!(AccountId);
opaque_id!(ChatId);
opaque_id!(OperationId);
/// Local exact content identity allocated before any adapter handoff. This is not a
/// provider message-ID encoding; the M0 synthetic adapter uses it directly. A live
/// adapter must provide a documented, persisted exact mapping before dispatch.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentId([u8; 16]);

impl ContentId {
    pub fn new(bytes: [u8; 16]) -> Option<Self> {
        (bytes != [0; 16]).then_some(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Debug for ContentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ContentId([redacted])")
    }
}

macro_rules! counter {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(NonZeroU64);

        impl $name {
            pub fn new(value: u64) -> Option<Self> {
                let value = NonZeroU64::new(value)?;
                (value.get() <= i64::MAX as u64).then_some(Self(value))
            }

            pub fn get(self) -> u64 {
                self.0.get()
            }
        }
    };
}

counter!(LinkGeneration);
counter!(DraftRevision);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scope {
    pub account: AccountId,
    pub generation: LinkGeneration,
    pub chat: ChatId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FixedDispatchKey {
    pub scope: Scope,
    pub operation: OperationId,
    pub content: ContentId,
}

pub use FixedDispatchKey as DispatchKey;

#[derive(Clone, PartialEq, Eq)]
pub struct DirectText(String);

impl DirectText {
    pub const MAX_BYTES: usize = 64 * 1024;

    pub fn new(body: String) -> Option<Self> {
        // Preserve committed text byte-for-byte, including whitespace, combining
        // marks, headings and line breaks; only wholly blank values are rejected.
        (body.len() <= Self::MAX_BYTES && !body.trim().is_empty() && !body.contains('\0'))
            .then_some(Self(body))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DirectText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DirectText([redacted])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enqueue {
    pub scope: Scope,
    pub operation: OperationId,
    pub body: DirectText,
    pub draft_revision: Option<DraftRevision>,
}

/// Positive guarantee from a trusted adapter that no provider handoff occurred.
/// An I/O error, timeout, disconnect or unknown response is not such a guarantee.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProvenRefusal {
    AuthorityLost,
    TargetRefused,
    PreHandoffUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation {
    NotStarted(ProvenRefusal),
    HandedOff,
    /// Matching positive acknowledgement/echo; not peer delivery or read.
    Accepted,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Queued,
    Dispatching,
    AwaitingEvidence,
    Confirmed,
    Failed(ProvenRefusal),
    Unknown,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidTransition {
    NotActive,
    ConflictingEvidence,
}

impl State {
    pub fn observe(self, observation: Observation) -> Result<Self, InvalidTransition> {
        use InvalidTransition::{ConflictingEvidence, NotActive};

        match (self, observation) {
            (Self::Dispatching, Observation::NotStarted(reason)) => Ok(Self::Failed(reason)),
            (Self::Dispatching | Self::AwaitingEvidence, Observation::HandedOff) => {
                Ok(Self::AwaitingEvidence)
            }
            (
                Self::Dispatching | Self::AwaitingEvidence | Self::Unknown | Self::Confirmed,
                Observation::Accepted,
            ) => Ok(Self::Confirmed),
            (Self::Dispatching | Self::AwaitingEvidence | Self::Unknown, Observation::Unknown) => {
                Ok(Self::Unknown)
            }
            (Self::Confirmed, Observation::HandedOff | Observation::Unknown)
            | (Self::Unknown, Observation::HandedOff) => Ok(self),
            (Self::Failed(old), Observation::NotStarted(new)) if old == new => Ok(self),
            (Self::Queued | Self::Cancelled, _) => Err(NotActive),
            _ => Err(ConflictingEvidence),
        }
    }

    pub fn interrupted(self) -> Self {
        if matches!(self, Self::Dispatching | Self::AwaitingEvidence) {
            Self::Unknown
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transitions_do_not_invent_a_success_or_release_a_claim_for_replay() {
        let refused = Observation::NotStarted(ProvenRefusal::PreHandoffUnavailable);
        for state in [State::Dispatching, State::AwaitingEvidence, State::Unknown] {
            assert_eq!(state.interrupted(), State::Unknown);
            assert_eq!(state.observe(Observation::Accepted), Ok(State::Confirmed));
            assert_eq!(state.observe(Observation::Unknown), Ok(State::Unknown));
        }
        assert_eq!(
            State::Dispatching.observe(refused),
            Ok(State::Failed(ProvenRefusal::PreHandoffUnavailable))
        );
        for state in [State::Unknown, State::AwaitingEvidence, State::Confirmed] {
            assert_eq!(
                state.observe(refused),
                Err(InvalidTransition::ConflictingEvidence)
            );
        }
        for state in [State::Queued, State::Cancelled] {
            assert_eq!(
                state.observe(Observation::Accepted),
                Err(InvalidTransition::NotActive)
            );
        }
        assert_eq!(
            State::Confirmed.observe(Observation::Unknown),
            Ok(State::Confirmed)
        );
    }

    #[test]
    fn typed_identifiers_and_text_refuse_invalid_values_without_debugging_data() {
        assert!(AccountId::new([0; 16]).is_none());
        assert!(LinkGeneration::new(0).is_none());
        assert!(DraftRevision::new(u64::MAX).is_none());
        assert!(DirectText::new(" \n\t ".into()).is_none());
        assert!(DirectText::new("a\0b".into()).is_none());
        assert!(DirectText::new("x".repeat(DirectText::MAX_BYTES + 1)).is_none());
        let body = " hi\nनमस्ते 👩🏽‍💻  ";
        let text = DirectText::new(body.into()).unwrap();
        assert_eq!(text.as_str(), body);
        assert!(!format!("{text:?}").contains(body));
    }
}
