//! Ordinary text with this exact authenticated WhatsApp account. Never
//! infer an own route from a contact, a display name or the SDK alias cache.
use std::io;

use whatsapp_rust::{
    Client, Jid,
    prelude::{InboundMessage, MessageExt, ProtoMessage, wa},
};

use crate::{
    relations::message_id,
    text::{Routes, direct, length_delimited, plain_text},
    wire::{SELF_CHAT_TITLE, Scope, SelfChatOffer, Text},
};

#[derive(PartialEq, Eq)]
struct Addresses {
    pn: Jid,
    lid: Option<Jid>,
    lid_migrated: bool,
}

impl Addresses {
    fn current(client: &Client) -> Option<Self> {
        let device = client.persistence_manager().get_device_snapshot();
        Some(Self {
            pn: direct(device.pn.as_ref()?).filter(Jid::is_pn)?,
            lid: device.lid.as_ref().and_then(direct).filter(Jid::is_lid),
            lid_migrated: device.lid_migrated,
        })
    }

    fn owns(&self, address: &Jid) -> bool {
        address == &self.pn || self.lid.as_ref() == Some(address)
    }
}

// A recipient-less stanza really is the own thread in this pin; an explicit
// recipient is also present in copies of sends to OTHER people. Check both
// identities, and don't substitute an alternate for a non-own primary.
pub(crate) fn from_own_chat(client: &Client, incoming: &InboundMessage) -> bool {
    let info = &incoming.info;
    let source = &info.source;
    if !source.is_from_me
        || source.is_group
        || source.broadcast_list_owner.is_some()
        || info.is_status_stanza
        || info.unavailable_request_id.is_some()
        || info.bot_info.is_some()
        || incoming.ephemeral_expiration.is_some_and(|secs| secs != 0)
        || incoming.comment_target.is_some()
    {
        return false;
    }
    let (Some(own), Some(sender), Some(chat)) = (
        Addresses::current(client),
        direct(&source.sender),
        direct(&source.chat),
    ) else {
        return false;
    };
    let valid = |address: &Jid| direct(address).is_some_and(|plain| own.owns(&plain));
    own.owns(&sender)
        && own.owns(&chat)
        && source.sender_alt.as_ref().is_none_or(valid)
        && source.recipient_alt.as_ref().is_none_or(valid)
        && info.device_sent_meta.as_ref().is_none_or(|meta| {
            meta.destination_jid.len() <= 96
                && meta
                    .destination_jid
                    .parse::<Jid>()
                    .is_ok_and(|jid| valid(&jid))
        })
        && source.recipient.as_ref().map_or_else(
            || sender == chat && source.recipient_alt.is_none(),
            |recipient| direct(recipient).as_ref() == Some(&chat),
        )
}

// Check the pinned local mapping in both directions against the authenticated
// device snapshot. Never fill an absent value or run a standalone lookup.
// Only the pinned SDK's persisted, one-way migration state guarantees an
// own LID stays the same wire recipient. A PN input could be resolved via
// a new mapping inside send, so an unmigrated link is view-only here.
pub(crate) async fn send_address(client: &Client, canonical: &Jid) -> Option<Jid> {
    let own = Addresses::current(client)?;
    if &own.pn != canonical || !own.lid_migrated {
        return None;
    }
    let lid = own.lid.as_ref()?;
    let by_pn = client.get_lid_pn_entry(&own.pn).await.ok()??;
    let by_lid = client.get_lid_pn_entry(lid).await.ok()??;
    if [&by_pn, &by_lid].iter().any(|mapping| {
        mapping.phone_number.as_ref() != own.pn.user.as_str()
            || mapping.lid.as_ref() != lid.user.as_str()
    }) {
        return None;
    }
    (Addresses::current(client).as_ref() == Some(&own)).then(|| lid.clone())
}

pub(crate) fn ordinary_text(message: &wa::Message) -> Option<&str> {
    let body = plain_text(message)?;
    if message.is_view_once() || message.is_forwarded() {
        return None;
    }
    if let Some(ext) = message.extended_text_message.as_option() {
        if ext
            .context_info
            .as_option()
            .is_some_and(|ctx| ctx.encoded_len() != 0)
            || ext
                .preview_type
                .is_some_and(|kind| kind != wa::message::extended_text_message::PreviewType::NONE)
        {
            return None;
        }
        // A plain extended-text leaf may include explicit false/default
        // flags. Don't persist replies, previews, mentions or hidden data.
        let shape = length_delimited(1, body.len() as u32)
            + if ext.context_info.is_set() {
                length_delimited(17, 0)
            } else {
                0
            }
            + if ext.preview_type.is_some() { 2 } else { 0 }
            + if ext.view_once.is_some() { 3 } else { 0 };
        if ext.encoded_len() != shape {
            return None;
        }
    }
    if let Some(context) = message.message_context_info.as_option() {
        crate::polls::ordinary_context(context)?;
    }
    Some(body)
}

impl Routes {
    pub(crate) fn self_chat_offer(&self, client: &Client, scope: &Scope) -> Option<SelfChatOffer> {
        let own = Addresses::current(client)?;
        if self.account_scope(client) != Some(*scope) {
            return None;
        }
        Some(SelfChatOffer {
            capsule: self.seal(scope, scope, &own.pn.to_string()).ok()?,
            can_send: own.lid_migrated && own.lid.is_some(),
        })
    }

    pub(crate) fn open_self_chat(
        &self,
        client: &Client,
        scope: &Scope,
        mut capsule: Vec<u8>,
    ) -> Option<Jid> {
        let own = Addresses::current(client)?;
        if !own.lid_migrated || own.lid.is_none() {
            return None;
        }
        (self.open_recipient_capsule(scope, scope, &mut capsule)? == own.pn.to_string())
            .then_some(own.pn)
    }

    pub(crate) fn project_self_text(
        &self,
        client: &Client,
        scope: &Scope,
        incoming: &InboundMessage,
    ) -> io::Result<Option<Text>> {
        let id = incoming.info.id.as_str();
        let at_ms = incoming.info.timestamp.as_millis();
        if !message_id(id) || at_ms <= 0 || !from_own_chat(client, incoming) {
            return Ok(None);
        }
        let Some(body) = ordinary_text(&incoming.message) else {
            return Ok(None);
        };
        let Some(own) = Addresses::current(client) else {
            return Ok(None);
        };
        if self.account_scope(client) != Some(*scope) {
            return Ok(None);
        }
        // From either proven own namespace/device, the original stanza
        // has one canonical account/chat/author key. This is the exact key
        // reserved before a Studio-authored self send, not a body match.
        Ok(Some(Text {
            peer: *scope,
            event: self.receipt_key(scope, scope, id),
            route: self.seal(scope, scope, &own.pn.to_string())?,
            label: SELF_CHAT_TITLE.to_owned(),
            group_author: None,
            mentioned_you: false,
            attachment: None,
            poll: None,
            location: None,
            link_preview: None,
            reference: None,
            direct_echo: None,
            group_echo: None,
            at_ms,
            body: body.to_owned(),
        }))
    }
}
