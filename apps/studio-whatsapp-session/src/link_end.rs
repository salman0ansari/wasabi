//! Redact the pinned supervisor verdict before it reaches Studio.
//! In particular, a bare LoggedOut/EOF is not evidence of device removal.
use whatsapp_rust::{
    ConflictKind, ConnectError, ConnectStage, ProtocolTerminalReason, RunCompletionReason,
    bot::BotRunOutcome, types::events::ConnectFailureReason, wacore::net::DisconnectReason,
};

use crate::wire::LinkEnd;

pub(crate) fn connect_failure(reason: ConnectFailureReason) -> Option<LinkEnd> {
    match reason {
        ConnectFailureReason::LoggedOut | ConnectFailureReason::UnknownLogout => {
            Some(LinkEnd::AuthenticationRefused)
        }
        ConnectFailureReason::AccountLocked => Some(LinkEnd::AccountLocked),
        ConnectFailureReason::ClientOutdated => Some(LinkEnd::ClientOutdated),
        ConnectFailureReason::TempBanned => Some(LinkEnd::TemporaryRestriction(None)),
        ConnectFailureReason::InternalServerError | ConnectFailureReason::ServiceUnavailable => {
            Some(LinkEnd::ServiceUnavailable)
        }
        _ => None,
    }
}

pub(crate) fn transport(reason: &DisconnectReason) -> Option<LinkEnd> {
    match reason {
        DisconnectReason::ReadError(_) => Some(LinkEnd::ConnectionInterrupted),
        DisconnectReason::ServerClose { .. } | DisconnectReason::StreamEnded => {
            Some(LinkEnd::StreamClosed)
        }
        _ => None,
    }
}

pub(crate) fn is_device_removal(reason: &ProtocolTerminalReason) -> bool {
    matches!(
        reason,
        ProtocolTerminalReason::Conflict(ConflictKind::DeviceRemoved)
            | ProtocolTerminalReason::StreamErrorCode(516)
    )
}

pub(crate) fn observed(result: Option<&BotRunOutcome>, hint: Option<LinkEnd>) -> Option<LinkEnd> {
    let Some(BotRunOutcome::Completed(RunCompletionReason::AutoReconnectDisabled {
        connection,
        connect_error,
        protocol_error,
        ..
    })) = result
    else {
        return hint;
    };
    if let Some(protocol) = protocol_error {
        // These three stream codes are the explicit removal, replacement
        // and authorization branches in the pinned SDK's handle_stream_error.
        // They are not inferred from the shared LoggedOut event or close code.
        return match protocol {
            reason if is_device_removal(reason) => Some(LinkEnd::DeviceRemoved),
            ProtocolTerminalReason::Conflict(ConflictKind::Replaced)
            | ProtocolTerminalReason::StreamErrorCode(409) => Some(LinkEnd::SessionReplaced),
            ProtocolTerminalReason::StreamErrorCode(401) => Some(LinkEnd::AuthenticationRefused),
            ProtocolTerminalReason::InvalidPrimaryIdentity => Some(LinkEnd::IdentityUnverified),
            ProtocolTerminalReason::ConnectFailure(ConnectFailureReason::TempBanned) => {
                // The run verdict confirms the restriction; the original
                // typed TemporaryBan event alone can supply its countdown.
                match hint {
                    Some(LinkEnd::TemporaryRestriction(_)) => hint,
                    _ => Some(LinkEnd::TemporaryRestriction(None)),
                }
            }
            ProtocolTerminalReason::ConnectFailure(reason) => connect_failure(*reason),
            _ => None,
        };
    }
    hint.or_else(|| connection.as_ref().and_then(transport))
        .or(match connect_error.as_ref() {
            Some(
                ConnectError::Transport(_)
                | ConnectError::Timeout {
                    stage: ConnectStage::Transport | ConnectStage::Socket,
                    ..
                },
            ) => Some(LinkEnd::ConnectionInterrupted),
            _ => None,
        })
}
