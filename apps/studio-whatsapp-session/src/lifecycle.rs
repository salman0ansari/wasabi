//! Project pinned, authenticated same-author edit/revoke protocol messages.
//! Do not interpret an arbitrary text update as a lifecycle operation.
use whatsapp_rust::{
    Client,
    prelude::{InboundMessage, MessageExt, ProtoMessage, wa},
    types::message::{EditAttribute, MessageEditOrigin},
};

use crate::{
    relations::{chat_field, direct_field, local, message_id},
    text::{Routes, direct, group_jid, length_delimited, plain_text},
    wire::{Mutation, MutationAction, Scope},
};

impl Routes {
    pub(crate) fn mutation(
        &self,
        client: &Client,
        scope: &Scope,
        incoming: &InboundMessage,
    ) -> Option<Mutation> {
        use wa::message::protocol_message::Type::{MESSAGE_EDIT, REVOKE};
        let info = &incoming.info;
        let source = &info.source;
        if info.is_status_stanza
            || info.unavailable_request_id.is_some()
            || incoming.ephemeral_expiration.is_some_and(|n| n > 0)
            || incoming.comment_target.is_some()
            || !message_id(info.id.as_str())
        {
            return None;
        }
        let protocol = incoming.message.protocol_message.as_option()?;
        let recognized = length_delimited(12, protocol.encoded_len())
            + incoming
                .message
                .message_context_info
                .as_option()
                .map_or(0, |meta| length_delimited(35, meta.encoded_len()));
        if incoming.message.encoded_len() != recognized {
            return None;
        }
        let key = protocol.key.as_option()?;
        // In the sender's frame only an edit/revoke of their own row has
        // fromMe=true. Never accept an admin action or a different actor.
        if key.from_me != Some(true) {
            return None;
        }
        let target = key.id.as_deref().filter(|id| message_id(id))?;
        let remote = chat_field(key.remote_jid.as_deref()?)?;
        let actor = direct(&source.sender)?;
        if local(client, &actor) != source.is_from_me
            || (source.is_from_me && key.participant.is_some())
            || key
                .participant
                .as_deref()
                .is_some_and(|raw| direct_field(raw).as_ref() != Some(&actor))
        {
            return None;
        }
        let own_chat = crate::self_chat::from_own_chat(client, incoming);
        let chat = if source.is_group {
            let group = group_jid(&source.chat)?;
            if remote != group {
                return None;
            }
            group
        } else {
            let chat = direct(&source.chat)?;
            if source.is_from_me {
                if own_chat {
                    if !local(client, &remote) {
                        return None;
                    }
                } else if local(client, &chat) || remote != chat {
                    return None;
                }
            } else if chat != actor || (remote != chat && !local(client, &remote)) {
                return None;
            }
            chat
        };
        let server_ms = info.timestamp.as_millis();
        let (action, authored_ms) = match protocol.r#type? {
            MESSAGE_EDIT
                if !(source.is_from_me && source.is_group)
                    && matches!(info.edit, EditAttribute::Empty | EditAttribute::MessageEdit)
                    && matches!(
                        incoming.edit_origin,
                        Some(MessageEditOrigin::Legacy | MessageEditOrigin::SecretValidated)
                    ) =>
            {
                let edited = protocol.edited_message.as_option()?;
                if edited.is_forwarded() || incoming.message.is_forwarded() {
                    return None;
                }
                (
                    MutationAction::Edit(
                        if own_chat {
                            crate::self_chat::ordinary_text(edited)?
                        } else {
                            plain_text(edited)?
                        }
                        .to_owned(),
                    ),
                    protocol.timestamp_ms.unwrap_or(server_ms),
                )
            }
            REVOKE
                if matches!(info.edit, EditAttribute::SenderRevoke)
                    && incoming.edit_origin.is_none()
                    && protocol.edited_message.is_unset() =>
            {
                (MutationAction::Revoke, server_ms)
            }
            _ => return None,
        };
        if server_ms <= 0 || authored_ms <= 0 || authored_ms > server_ms.saturating_add(600_000) {
            return None;
        }
        let peer = if own_chat {
            *scope
        } else {
            self.peer(scope, &chat.to_string())
        };
        let target = if source.is_from_me {
            self.receipt_key(scope, &peer, target)
        } else {
            self.message_reference(scope, &peer, &actor, target)
        };
        let event = if own_chat {
            self.digest(
                b"own-self-chat-lifecycle/v1",
                &[
                    scope,
                    &target,
                    info.id.as_str().as_bytes(),
                    &server_ms.to_be_bytes(),
                    &authored_ms.to_be_bytes(),
                    &[u8::from(matches!(&action, MutationAction::Revoke))],
                ],
            )
        } else {
            self.digest(
                if source.is_from_me {
                    b"own-message-lifecycle"
                } else {
                    b"sender-message-lifecycle"
                },
                &[
                    scope,
                    source.chat.to_string().as_bytes(),
                    source.sender.to_string().as_bytes(),
                    info.id.as_str().as_bytes(),
                ],
            )
        };
        Some(Mutation {
            peer,
            key: event,
            target,
            group: source.is_group,
            own: source.is_from_me,
            device_revoke: matches!(&action, MutationAction::Revoke)
                && !own_chat
                && crate::device_echo::may_hold_revoke(client, incoming),
            group_echo_target: if source.is_group
                && source.is_from_me
                && matches!(&action, MutationAction::Revoke)
            {
                crate::group_device_echo::revoke_target(
                    client,
                    self,
                    scope,
                    &peer,
                    incoming,
                    key.id.as_deref()?,
                )
            } else {
                None
            },
            server_ms,
            authored_ms,
            action,
        })
    }
}
