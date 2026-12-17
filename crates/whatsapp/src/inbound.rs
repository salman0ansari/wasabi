//! Conservative inbound direct capture projection for the pinned SDK.
//!
//! The e198 durability hook receives a *consumer projection*, not the
//! original carrier. On this pin it can strip a DeviceSent wrapper even
//! for a non-self envelope, and replace an encrypted carrier with its
//! inner payload. See upstream src/message/receive.rs (original
//! carrier/DSM) and src/message/dispatch.rs (prepare_shared_inbound_message).
//! Neither a plain-looking hook message nor missing optional metadata
//! proves it was originally ordinary. This module cannot derive positive
//! facts from InboundMessage, an after-ACK event, or a private journal row.
//! It does not register a hook, capture raw traffic or send acknowledgments.

use wasabi_application::{
    inbound::{self, CaptureError, DurableCapture, InboundStore},
    session::{ReconnectTicket, SessionGate},
};
use wasabi_domain::{
    inbound::{DirectRoute, OriginalKey, ReceivedDirectText},
    outbox::DirectText,
};

/// The trusted transport must bind the original occurrence, not just a
/// reused message ID, to its authenticated still-held pre-ACK callback.
/// These are facts supplied by that future integration, not SDK proofs
/// minted by this crate. No production source for the positive case exists
/// on the current pin's consumer-projection hook.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CallbackOrigin {
    VerifiedOriginalBeforeAck,
    ConsumerProjectionOrUnproven,
}

/// A future original-carrier authority must positively inspect the complete
/// original typed body. Attachments, additional fields (including unknown
/// ones), wrappers, edits, quotes and forwards are not bare conversations.
/// Deliberately no debug or display implementation for borrowed contents.
#[derive(Clone, Copy)]
pub enum OriginalPayload<'a> {
    BareConversation(&'a str),
    OtherOrUnproven,
}

/// Ordinary must be affirmatively established from the full original and
/// exact conversation policy. Absence of a projected expiration marker
/// (including on replay) is not proof.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Retention {
    VerifiedOrdinaryNonExpiring,
    RestrictedOrUnproven,
}

/// A transport-side assertion, not a network wire type. The exact source
/// route, counterpart and original message ID must already be mapped using
/// the saved direct binding. No alias, self/direction, participant or raw
/// address interpretation is permitted here.
#[derive(Clone, Copy)]
pub struct DirectInboundFacts<'a> {
    pub origin: CallbackOrigin,
    pub original: OriginalKey,
    pub payload: OriginalPayload<'a>,
    pub retention: Retention,
    pub created_ms: i64,
}

/// Bounded failure reasons for a synthetic retained callback. No raw data or
/// optimistic success; any error (including unsupported batch shape) cannot
/// be returned to the SDK as successful durable capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withhold {
    UnsupportedBatch,
    UnprovenOriginal,
    OutsideHeldRoute,
    InvalidText,
    Capture(CaptureError),
    UnconfirmedCapture,
}

fn project(
    held: DirectRoute,
    facts: DirectInboundFacts<'_>,
) -> Result<ReceivedDirectText, Withhold> {
    if facts.origin != CallbackOrigin::VerifiedOriginalBeforeAck
        || facts.retention != Retention::VerifiedOrdinaryNonExpiring
    {
        return Err(Withhold::UnprovenOriginal);
    }
    if !held.matches_incoming(facts.original) {
        return Err(Withhold::OutsideHeldRoute);
    }
    let OriginalPayload::BareConversation(body) = facts.payload else {
        return Err(Withhold::UnprovenOriginal);
    };
    if body.len() > DirectText::MAX_BYTES || facts.created_ms <= 0 {
        return Err(Withhold::InvalidText);
    }
    let body = DirectText::new(body.to_owned()).ok_or(Withhold::InvalidText)?;
    ReceivedDirectText::new_primary_ordinary(facts.original, body, facts.created_ms)
        .ok_or(Withhold::InvalidText)
}

/// Singleton adapter fixture seam only. A positive result certifies this
/// exact original was durably captured or was an exact durable replay; it
/// never acknowledges anything. The caller must not treat it as approval
/// for another occurrence, an aggregate batch, or a read receipt. Real SDK
/// registration is blocked pending original-carrier authority and a complete
/// atomic batch strategy for supported and unsupported items.
pub fn capture_singleton(
    writer: &mut impl InboundStore,
    session: &SessionGate,
    epoch: &ReconnectTicket,
    held: DirectRoute,
    original_batch: &[DirectInboundFacts<'_>],
) -> Result<DurableCapture, Withhold> {
    let [facts] = original_batch else {
        return Err(Withhold::UnsupportedBatch);
    };
    let event = project(held, *facts)?;
    let proof = inbound::capture(writer, session, epoch, held, event).map_err(Withhold::Capture)?;
    if !proof.matches(facts.original) {
        return Err(Withhold::UnconfirmedCapture);
    }
    Ok(proof)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasabi_application::{
        inbound::{Committed, CurrentWindow, EligibleText, LocalMessageId, ReceivedPage},
        session::LinkOwner,
    };
    use wasabi_domain::{
        inbound::{AuthorId, RemoteMessageId},
        outbox::{AccountId, ChatId, LinkGeneration, Scope},
    };

    struct Writer {
        count: usize,
        outcome: inbound::Result<Committed>,
    }

    impl InboundStore for Writer {
        fn commit_exact(&mut self, text: EligibleText) -> inbound::Result<Committed> {
            self.count += 1;
            assert_eq!(text.route(), route());
            assert_eq!(text.event().key(), candidate().original);
            assert_eq!(text.event().body().as_str(), "hello");
            assert_eq!(text.event().created_ms(), 100);
            self.outcome
        }

        fn read_current(&mut self, _: CurrentWindow) -> inbound::Result<ReceivedPage> {
            unreachable!("capture never reads a page")
        }
    }

    fn owner() -> LinkOwner {
        LinkOwner {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(7).unwrap(),
        }
    }

    fn route() -> DirectRoute {
        let LinkOwner {
            account,
            generation,
        } = owner();
        let scope = Scope {
            account,
            generation,
            chat: ChatId::new([2; 16]).unwrap(),
        };
        DirectRoute::new(
            scope,
            AuthorId::new([3; 16]).unwrap(),
            AuthorId::new([4; 16]).unwrap(),
        )
        .unwrap()
    }

    fn open() -> (SessionGate, ReconnectTicket) {
        let mut session = SessionGate::new(owner());
        session.unlock();
        let epoch = session.begin_reconnect().unwrap();
        assert!(session.observe_authenticated(&epoch, owner()));
        (session, epoch)
    }

    fn candidate() -> DirectInboundFacts<'static> {
        let route = route();
        DirectInboundFacts {
            origin: CallbackOrigin::VerifiedOriginalBeforeAck,
            original: OriginalKey {
                scope: route.scope(),
                sender: route.peer(),
                recipient: route.local(),
                message: RemoteMessageId::new([5; 16]).unwrap(),
            },
            payload: OriginalPayload::BareConversation("hello"),
            retention: Retention::VerifiedOrdinaryNonExpiring,
            created_ms: 100,
        }
    }

    fn writer(outcome: inbound::Result<Committed>) -> Writer {
        Writer { count: 0, outcome }
    }

    #[test]
    fn only_the_exact_durable_store_or_replay_returns_proof() {
        let (session, epoch) = open();
        let row = LocalMessageId::new(1).unwrap();
        for outcome in [Committed::Stored(row), Committed::Replay(row)] {
            let mut writer = writer(Ok(outcome));
            let facts = candidate();
            let mut other = facts.original;
            other.message = RemoteMessageId::new([6; 16]).unwrap();
            let proof =
                capture_singleton(&mut writer, &session, &epoch, route(), &[facts]).unwrap();
            assert!(proof.matches(facts.original));
            assert!(!proof.matches(other));
            assert_eq!(proof.committed(), outcome);
            assert_eq!(writer.count, 1);
        }
    }

    #[test]
    fn unproven_wrapped_protected_wrong_direction_and_wrong_routes_are_refused() {
        let (session, epoch) = open();
        let original = candidate().original;
        let mut writer = writer(Err(CaptureError::Unavailable));
        let mut other_chat = original;
        other_chat.scope.chat = ChatId::new([9; 16]).unwrap();
        let mut other_generation = original;
        other_generation.scope.generation = LinkGeneration::new(8).unwrap();
        let mut other_account = original;
        other_account.scope.account = AccountId::new([9; 16]).unwrap();
        let swapped = OriginalKey {
            sender: original.recipient,
            recipient: original.sender,
            ..original
        };
        let wrong_peer = OriginalKey {
            sender: AuthorId::new([9; 16]).unwrap(),
            ..original
        };
        let wrong_recipient = OriginalKey {
            recipient: AuthorId::new([9; 16]).unwrap(),
            ..original
        };
        for wrong in [
            other_chat,
            other_generation,
            other_account,
            swapped,
            wrong_peer,
            wrong_recipient,
        ] {
            assert_eq!(
                capture_singleton(
                    &mut writer,
                    &session,
                    &epoch,
                    route(),
                    &[DirectInboundFacts {
                        original: wrong,
                        ..candidate()
                    }]
                )
                .unwrap_err(),
                Withhold::OutsideHeldRoute
            );
        }
        for unproven in [
            DirectInboundFacts {
                origin: CallbackOrigin::ConsumerProjectionOrUnproven,
                ..candidate()
            },
            DirectInboundFacts {
                retention: Retention::RestrictedOrUnproven,
                ..candidate()
            },
            DirectInboundFacts {
                payload: OriginalPayload::OtherOrUnproven,
                ..candidate()
            },
        ] {
            assert_eq!(
                capture_singleton(&mut writer, &session, &epoch, route(), &[unproven]).unwrap_err(),
                Withhold::UnprovenOriginal
            );
        }
        assert_eq!(writer.count, 0);
    }

    #[test]
    fn batch_has_no_partial_or_optimistic_proof_and_text_is_bounded() {
        let (session, epoch) = open();
        let mut writer = writer(Err(CaptureError::Unavailable));
        for batch in [&[][..], [candidate(), candidate()].as_slice()] {
            assert_eq!(
                capture_singleton(&mut writer, &session, &epoch, route(), batch).unwrap_err(),
                Withhold::UnsupportedBatch
            );
        }
        let excessive = "x".repeat(DirectText::MAX_BYTES + 1);
        for invalid in [
            DirectInboundFacts {
                payload: OriginalPayload::BareConversation(&excessive),
                ..candidate()
            },
            DirectInboundFacts {
                payload: OriginalPayload::BareConversation("\0"),
                ..candidate()
            },
            DirectInboundFacts {
                payload: OriginalPayload::BareConversation("   "),
                ..candidate()
            },
            DirectInboundFacts {
                created_ms: 0,
                ..candidate()
            },
        ] {
            assert_eq!(
                capture_singleton(&mut writer, &session, &epoch, route(), &[invalid]).unwrap_err(),
                Withhold::InvalidText
            );
        }
        assert_eq!(writer.count, 0);
    }

    #[test]
    fn unavailable_conflicting_or_retired_capture_never_returns_positive() {
        let (mut session, epoch) = open();
        for cause in [CaptureError::Unavailable, CaptureError::Conflict] {
            let mut writer = writer(Err(cause));
            assert_eq!(
                capture_singleton(&mut writer, &session, &epoch, route(), &[candidate()])
                    .unwrap_err(),
                Withhold::Capture(cause)
            );
            assert_eq!(writer.count, 1);
        }
        session.pause();
        let fresh = session.begin_reconnect().unwrap();
        assert!(session.observe_authenticated(&fresh, owner()));
        let mut writer = writer(Err(CaptureError::Unavailable));
        assert_eq!(
            capture_singleton(&mut writer, &session, &epoch, route(), &[candidate()]).unwrap_err(),
            Withhold::Capture(CaptureError::StaleAuthority)
        );
        assert_eq!(writer.count, 0);
    }
}
