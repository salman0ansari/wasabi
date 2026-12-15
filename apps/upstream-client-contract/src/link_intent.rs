//! Inactive, typed link boundary. There is no serialized control message,
//! runtime link transport, account identifier, credential, or persisted link
//! state in this module. In particular, this is not an authorization layer.
use std::num::NonZeroU64;

use whatsapp_rust::Client;

/// An attempt sequence allocated by the future application's consent owner.
/// It is scoped to that app-owned session and is not an identity, proof of
/// consent, or transferable authorization. The closed fixture accepts none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AttemptGeneration(NonZeroU64);

impl AttemptGeneration {
    pub const fn new(generation: u64) -> Option<Self> {
        match NonZeroU64::new(generation) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// No profile path, contact, account, pair code, QR, or host route may be
/// carried by these tokens. Any app-side revocation happens locally before a
/// later reply is classified; it is not a statement about a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkIntent {
    Request(AttemptGeneration),
    Revoke(AttemptGeneration),
}

impl LinkIntent {
    pub const fn attempt(self) -> AttemptGeneration {
        match self {
            Self::Request(attempt) | Self::Revoke(attempt) => attempt,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRefusal {
    /// No link operation exists on the inert fixture by construction.
    ClosedFixture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkDisposition {
    /// Reserved for a future authorized adapter's local admission. Does not
    /// mean dialing, attaching, pairing, login or account linking succeeded.
    /// No adapter in this crate emits it.
    Accepted,
    Refused(LinkRefusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkReply {
    pub intent: LinkIntent,
    pub disposition: LinkDisposition,
}

impl LinkReply {
    /// Check the operation and its attempt, not just a generation number.
    /// An owning app must still discard replies for its revoked/closed intents.
    pub fn matches(self, expected: LinkIntent) -> bool {
        self.intent == expected
    }
}

/// Deterministic refusal for any closed-fixture request or revoke. Not wired
/// to the real closed process: its existing control protocol is STOP-only.
pub const fn refuse_closed_intent(intent: LinkIntent) -> LinkReply {
    LinkReply {
        intent,
        disposition: LinkDisposition::Refused(LinkRefusal::ClosedFixture),
    }
}

/// Best-effort observation of one existing Client, with no attribution to an
/// attempt and no capability inference. A ready session may have been ready
/// before our observer existed; it never proves a link operation succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientObservation {
    NoSocketOrLoginObserved,
    SocketObserved,
    LoginObserved,
    SessionReadinessObserved,
    /// The independently read flags changed or do not form a coherent sample.
    Unsettled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Signals {
    socket: bool,
    login: bool,
    ready: bool,
}

impl Signals {
    fn read(client: &Client) -> Self {
        Self {
            socket: client.is_socket_connected(),
            login: client.is_logged_in(),
            ready: client.is_session_ready(),
        }
    }
}

fn interpret(first: Signals, second: Signals) -> ClientObservation {
    use ClientObservation::*;
    if first != second {
        return Unsettled;
    }
    match (second.socket, second.login, second.ready) {
        (false, false, false) => NoSocketOrLoginObserved,
        (true, false, false) => SocketObserved,
        (true, true, false) => LoginObserved,
        (true, true, true) => SessionReadinessObserved,
        _ => Unsettled,
    }
}

/// Compile-time binding to public read-only APIs from the pinned real Client.
/// Two bounded samples can detect changes but do not guarantee an atomic
/// snapshot. This never subscribes to sensitive events or waits for readiness.
pub fn observe_client(client: &Client) -> ClientObservation {
    interpret(Signals::read(client), Signals::read(client))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signals(socket: bool, login: bool, ready: bool) -> Signals {
        Signals {
            socket,
            login,
            ready,
        }
    }

    #[test]
    fn closed_fixture_refuses_every_action_and_keeps_operation_and_epoch_distinct() {
        assert_eq!(AttemptGeneration::new(0), None);
        let first = AttemptGeneration::new(1).unwrap();
        let second = AttemptGeneration::new(u64::MAX).unwrap();
        assert_eq!(second.get(), u64::MAX);
        for attempt in [first, second] {
            for intent in [LinkIntent::Request(attempt), LinkIntent::Revoke(attempt)] {
                let reply = refuse_closed_intent(intent);
                assert_eq!(reply.intent.attempt(), attempt);
                assert_eq!(
                    reply.disposition,
                    LinkDisposition::Refused(LinkRefusal::ClosedFixture)
                );
                assert!(reply.matches(intent));
            }
        }
        let late = refuse_closed_intent(LinkIntent::Request(first));
        assert!(!late.matches(LinkIntent::Request(second)));
        assert!(!late.matches(LinkIntent::Revoke(first)));
    }

    #[test]
    fn successive_synthetic_observations_keep_socket_login_and_readiness_distinct() {
        let states = [
            (
                signals(false, false, false),
                ClientObservation::NoSocketOrLoginObserved,
            ),
            (
                signals(true, false, false),
                ClientObservation::SocketObserved,
            ),
            (signals(true, true, false), ClientObservation::LoginObserved),
            (
                signals(true, true, true),
                ClientObservation::SessionReadinessObserved,
            ),
            (
                signals(false, false, false),
                ClientObservation::NoSocketOrLoginObserved,
            ),
        ];
        let attempt = AttemptGeneration::new(2).unwrap();
        for (state, observed) in states {
            assert_eq!(interpret(state, state), observed);
            assert_eq!(
                refuse_closed_intent(LinkIntent::Request(attempt)).disposition,
                LinkDisposition::Refused(LinkRefusal::ClosedFixture),
            );
        }
    }

    #[test]
    fn contradictions_and_sample_changes_are_unsettled_not_success() {
        for input in [
            signals(false, false, true),
            signals(false, true, false),
            signals(false, true, true),
            signals(true, false, true),
        ] {
            assert_eq!(interpret(input, input), ClientObservation::Unsettled);
        }
        assert_eq!(
            interpret(signals(true, true, true), signals(false, false, false)),
            ClientObservation::Unsettled,
        );
        assert_eq!(
            interpret(signals(true, false, false), signals(true, true, false)),
            ClientObservation::Unsettled,
        );
    }
}
