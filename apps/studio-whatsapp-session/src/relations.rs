//! Project reference facts only after normal authenticated SDK decryption.
//! Never visit or deserialize a nested quoted body for Studio.
use whatsapp_rust::{
    Client, Jid,
    prelude::{InboundMessage, MessageExt, ProtoMessage, wa},
    types::message::EditAttribute,
};

use crate::{
    text::{Routes, direct, group_jid},
    wire::{Reaction, ReactionActorBindings, ReactionActorRequest, Scope, Target},
};

pub(crate) fn message_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic())
}

pub(crate) fn direct_field(field: &str) -> Option<Jid> {
    if field.len() > 96 {
        return None;
    }
    direct(&field.parse().ok()?)
}

pub(crate) fn chat_field(field: &str) -> Option<Jid> {
    if field.len() > 96 {
        return None;
    }
    let jid: Jid = field.parse().ok()?;
    group_jid(&jid).or_else(|| direct(&jid))
}

pub(crate) fn local(client: &Client, actor: &Jid) -> bool {
    [client.pn(), client.lid()]
        .into_iter()
        .flatten()
        .any(|known| direct(&known).as_ref() == Some(actor))
}

impl Routes {
    pub(crate) fn message_reference(
        &self,
        scope: &Scope,
        peer: &Scope,
        author: &Jid,
        id: &str,
    ) -> Scope {
        self.digest(
            b"incoming-message-reference",
            &[scope, peer, author.to_string().as_bytes(), id.as_bytes()],
        )
    }

    fn target(
        &self,
        client: &Client,
        scope: &Scope,
        peer: &Scope,
        chat: &Jid,
        author: &Jid,
        id: &str,
    ) -> Option<Target> {
        if !message_id(id) {
            return None;
        }
        if local(client, author) {
            // Wasabi has no outgoing group binding and doesn't infer one.
            return (!chat.is_group()).then(|| Target {
                outgoing: true,
                key: self.receipt_key(scope, peer, id),
            });
        }
        (chat.is_group() || chat == author).then(|| Target {
            outgoing: false,
            key: self.message_reference(scope, peer, author, id),
        })
    }

    pub(crate) fn quote_target(
        &self,
        client: &Client,
        scope: &Scope,
        peer: &Scope,
        chat: &Jid,
        message: &wa::Message,
    ) -> Option<Target> {
        let context = message.context_info()?;
        if context.placeholder_key.is_set()
            || context
                .remote_jid
                .as_deref()
                .is_some_and(|raw| chat_field(raw).as_ref() != Some(chat))
        {
            return None;
        }
        let id = context.stanza_id.as_deref()?;
        let author = direct_field(context.participant.as_deref()?)?;
        self.target(client, scope, peer, chat, &author, id)
    }

    // Distinct from every old direct peer actor and from the group actor
    // domain. Only the authenticated worker publishes this store/account token.
    pub(crate) fn own_direct_reactor(&self, scope: &Scope) -> Scope {
        self.digest(b"reaction-actor-own-direct/v1", &[scope])
    }

    fn own_group_reactor(&self, scope: &Scope, peer: &Scope) -> Scope {
        self.digest(b"reaction-actor-own/v1", &[scope, peer])
    }

    fn peer_reactor(&self, scope: &Scope, peer: &Scope, actor: &Jid) -> Scope {
        self.digest(
            b"reaction-actor",
            &[scope, peer, actor.to_string().as_bytes()],
        )
    }

    pub(crate) fn match_saved_reaction_actors(
        &self,
        client: &Client,
        request: ReactionActorRequest,
        names_available: bool,
    ) -> Option<ReactionActorBindings> {
        use crate::group_details::connected;
        let ticket = request.ticket;
        let scope = &ticket.account;
        let peer = &ticket.peer;
        if !request.valid() || !connected(client, self, *scope) {
            return None;
        }
        let chat = self.open_chat_route(scope, peer, ticket.group, request.chat_route)?;
        if !ticket.group && local(client, &chat) {
            return None;
        }
        let own = if ticket.group {
            self.own_group_reactor(scope, peer)
        } else {
            self.own_direct_reactor(scope)
        };
        let contacts = if names_available {
            request
                .contacts
                .into_iter()
                .filter_map(|(known_peer, cap)| {
                    let known = self.open_chat_route(scope, &known_peer, false, cap)?;
                    // No LID/PN mapping or roster lookup. If the saved address
                    // isn't the exact authenticated reaction actor, it won't match.
                    if local(client, &known) || (!ticket.group && known != chat) {
                        return None;
                    }
                    Some((known_peer, self.peer_reactor(scope, peer, &known)))
                })
                .collect()
        } else {
            Vec::new()
        };
        connected(client, self, *scope).then_some(ReactionActorBindings { own, contacts })
    }

    pub(crate) fn reaction(
        &self,
        client: &Client,
        scope: &Scope,
        incoming: &InboundMessage,
    ) -> Option<Reaction> {
        let info = &incoming.info;
        let src = &info.source;
        let reaction = incoming.message.reaction_message.as_option()?;
        let text = reaction.text.as_deref()?;
        let own_direct = src.is_from_me && !src.is_group;
        if info.is_status_stanza
            || info.unavailable_request_id.is_some()
            || !(matches!(info.edit, EditAttribute::Empty)
                || (text.is_empty() && matches!(info.edit, EditAttribute::SenderRevoke)))
            || incoming.edit_origin.is_some()
            || incoming.ephemeral_expiration.is_some_and(|secs| secs > 0)
            || incoming.comment_target.is_some()
            || !message_id(info.id.as_str())
            || text.len() > 64
            || text.chars().any(char::is_control)
        {
            return None;
        }
        // Refuse mixed payloads and unknown wrappers. The pin attaches the
        // target to the decrypted reaction for supported encrypted add-ons.
        let expected = super::text::length_delimited(46, reaction.encoded_len())
            + incoming
                .message
                .message_context_info
                .as_option()
                .map_or(0, |meta| {
                    super::text::length_delimited(35, meta.encoded_len())
                });
        if incoming.message.encoded_len() != expected {
            return None;
        }
        let actor = direct(&src.sender)?;
        let chat = if src.is_group {
            if src.is_from_me != local(client, &actor) {
                return None;
            }
            group_jid(&src.chat)?
        } else {
            let chat = direct(&src.chat)?;
            if own_direct {
                if !src.is_self_fanout()
                    || !local(client, &actor)
                    || local(client, &chat)
                    || src.recipient.as_ref().and_then(direct).as_ref() != Some(&chat)
                {
                    return None;
                }
            } else if chat != actor || local(client, &actor) {
                return None;
            }
            chat
        };
        let key = reaction.key.as_option()?;
        let key_chat = chat_field(key.remote_jid.as_deref()?)?;
        if key_chat != chat && (src.is_group || own_direct || !local(client, &key_chat)) {
            return None;
        }
        let key_id = key.id.as_deref().filter(|id| message_id(id))?;
        let peer = self.peer(scope, &chat.to_string());
        let target = if own_direct {
            // The key is relative to the authenticated reacting account. For
            // this feature only a received message from this exact peer fits.
            if key.from_me != Some(false)
                || key
                    .participant
                    .as_deref()
                    .is_some_and(|raw| direct_field(raw).as_ref() != Some(&chat))
            {
                return None;
            }
            self.target(client, scope, &peer, &chat, &chat, key_id)?
        } else {
            match (key.participant.as_deref(), key.from_me, src.is_group) {
                (Some(raw), relative, _) => {
                    let author = direct_field(raw)?;
                    if relative.is_some_and(|mine| mine != (author == actor)) {
                        return None;
                    }
                    self.target(client, scope, &peer, &chat, &author, key_id)?
                }
                (None, Some(true), _) => {
                    self.target(client, scope, &peer, &chat, &actor, key_id)?
                }
                (None, Some(false), false) => Target {
                    outgoing: true,
                    key: self.receipt_key(scope, &peer, key_id),
                },
                _ => return None,
            }
        };
        let server_ms = info.timestamp.as_millis();
        let authored_ms = if own_direct {
            // The authored generation must survive transport restamps.
            reaction.sender_timestamp_ms?
        } else {
            reaction.sender_timestamp_ms.unwrap_or(server_ms)
        };
        if server_ms <= 0 || authored_ms <= 0 || authored_ms > server_ms.saturating_add(600_000) {
            return None;
        }
        let event = if own_direct {
            self.digest(
                b"reaction-event-own-direct/v1",
                &[scope, &peer, info.id.as_str().as_bytes()],
            )
        } else {
            self.digest(
                b"reaction-event",
                &[
                    scope,
                    src.chat.to_string().as_bytes(),
                    src.sender.to_string().as_bytes(),
                    info.id.as_str().as_bytes(),
                ],
            )
        };
        // The local actor is explicit, not inferred from an aggregate count
        // or from an outgoing API's handoff result.
        let actor = if own_direct {
            self.own_direct_reactor(scope)
        } else if src.is_from_me {
            self.own_group_reactor(scope, &peer)
        } else {
            self.peer_reactor(scope, &peer, &actor)
        };
        let glyph = match text {
            "" => 0,
            "👍" => 1,
            "❤" | "❤️" => 2,
            "😂" => 3,
            "😮" => 4,
            "😢" => 5,
            "🙏" => 6,
            "🔥" => 7,
            // A newer unsupported glyph still supersedes the old supported
            // sticker, but we don't fabricate a glyph or count for it.
            _ => 8,
        };
        Some(Reaction {
            peer,
            event,
            group: src.is_group,
            actor,
            target,
            server_ms,
            authored_ms,
            glyph,
        })
    }
}
