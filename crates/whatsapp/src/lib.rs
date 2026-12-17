//! The direct-send outcome boundary for the current pinned SDK contract.
//! This module does not connect, resolve aliases, or select a transport.

#![forbid(unsafe_code)]

pub mod inbound;

use wasabi_application::whatsapp::DispatchResult;
use wasabi_domain::outbox::{FixedDispatchKey, Observation, Scope};

pub const SDK_REVISION: &str = "e198b99849fd67638107e724153962e1a2174876";

/// Values captured by the trusted adapter when it prepared exactly one
/// authorized, ordinary direct send. Native SDK values do not appear in
/// the app result or logs. The production adapter must persist the protected
/// prepared-ID mapping before any send, independently of this projection.
pub struct DirectSendBinding<'a, Route: ?Sized, Id: ?Sized, Message: ?Sized> {
    key: FixedDispatchKey,
    to: &'a Route,
    id: &'a Id,
    message: &'a Message,
}

/// The relevant typed values of a returned direct SDK result. Not an
/// acceptance or delivery receipt. Deliberately no Debug/Display.
pub struct DirectSendReturn<'a, Route: ?Sized, Id: ?Sized, Message: ?Sized> {
    pub to: &'a Route,
    pub id: &'a Id,
    pub message: &'a Message,
    pub has_recipient_fanout: bool,
}

impl<'a, Route: ?Sized + Eq, Id: ?Sized + Eq, Message: ?Sized + PartialEq>
    DirectSendBinding<'a, Route, Id, Message>
{
    pub fn new(key: FixedDispatchKey, to: &'a Route, id: &'a Id, message: &'a Message) -> Self {
        Self {
            key,
            to,
            id,
            message,
        }
    }

    /// The pin returns an emitted destination, content ID, normalized
    /// message and DM fan-out. Equality proves only handoff. Any error or
    /// unavailable result *after a possible attempt* maps to Unknown.
    /// A pre-handoff refusal must be proven before entering this boundary.
    pub fn observe(
        self,
        live_scope: Option<Scope>,
        returned: Option<DirectSendReturn<'_, Route, Id, Message>>,
    ) -> DispatchResult {
        let exact = live_scope == Some(self.key.scope)
            && returned.is_some_and(|result| {
                result.has_recipient_fanout
                    && result.to == self.to
                    && result.id == self.id
                    && result.message == self.message
            });
        DispatchResult {
            key: self.key,
            observation: if exact {
                Observation::HandedOff
            } else {
                Observation::Unknown
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasabi_domain::outbox::{AccountId, ChatId, ContentId, LinkGeneration, OperationId};

    fn scope(account: u8, generation: u64, chat: u8) -> Scope {
        Scope {
            account: AccountId::new([account; 16]).unwrap(),
            generation: LinkGeneration::new(generation).unwrap(),
            chat: ChatId::new([chat; 16]).unwrap(),
        }
    }

    fn key() -> FixedDispatchKey {
        FixedDispatchKey {
            scope: scope(1, 2, 3),
            operation: OperationId::new([4; 16]).unwrap(),
            content: ContentId::new([5; 16]).unwrap(),
        }
    }

    fn binding() -> DirectSendBinding<'static, u8, u8, str> {
        DirectSendBinding::new(key(), &10, &20, "नमस्ते")
    }

    fn returned(
        to: &'static u8,
        id: &'static u8,
        message: &'static str,
        direct: bool,
    ) -> DirectSendReturn<'static, u8, u8, str> {
        DirectSendReturn {
            to,
            id,
            message,
            has_recipient_fanout: direct,
        }
    }

    #[test]
    fn exact_return_is_only_handoff() {
        let result = binding().observe(Some(key().scope), Some(returned(&10, &20, "नमस्ते", true)));
        assert!(matches!(
            result.for_key(key()),
            Some(Observation::HandedOff)
        ));
    }

    #[test]
    fn wrong_scope_or_mismatched_return_is_not_safe_to_retry() {
        for current in [
            None,
            Some(scope(9, 2, 3)),
            Some(scope(1, 8, 3)),
            Some(scope(1, 2, 7)),
        ] {
            let result = binding().observe(current, Some(returned(&10, &20, "नमस्ते", true)));
            assert!(matches!(result.for_key(key()), Some(Observation::Unknown)));
        }
        for mismatched in [
            None,
            Some(returned(&11, &20, "नमस्ते", true)),
            Some(returned(&10, &21, "नमस्ते", true)),
            Some(returned(&10, &20, "different", true)),
            Some(returned(&10, &20, "नमस्ते", false)),
        ] {
            let result = binding().observe(Some(key().scope), mismatched);
            assert!(matches!(result.for_key(key()), Some(Observation::Unknown)));
        }
    }

    #[test]
    fn late_result_cannot_update_another_intent() {
        let mut later = key();
        later.operation = OperationId::new([8; 16]).unwrap();
        let result = binding().observe(Some(key().scope), Some(returned(&10, &20, "नमस्ते", true)));
        assert!(result.for_key(later).is_none());
    }
}
