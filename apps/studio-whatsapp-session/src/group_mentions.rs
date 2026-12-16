//! A sender's typed mention of this exact linked group member. No mention
//! address, tag list, roster lookup, or new protocol effect crosses the pipe.
use whatsapp_rust::{
    Client, Jid,
    prelude::{InboundMessage, MessageExt, ProtoMessage, wa},
    types::message::{AddressingMode, MessageCategory},
};

use crate::{
    group_device_echo,
    text::{Routes, direct, group_jid, length_delimited},
    wire::{Scope, Text},
};

const MAX_MENTIONS: usize = 32;

pub(crate) struct Proof {
    mode: AddressingMode,
    authority: Scope,
    review: u64,
}

impl Proof {
    pub(crate) fn capture(
        client: &Client,
        routes: &Routes,
        account: Scope,
        row: &Text,
        incoming: &InboundMessage,
    ) -> Option<Self> {
        let info = &incoming.info;
        let src = &info.source;
        // Ordinary text first, then the stricter provenance needed to
        // display this one additional fact.
        if !src.is_group
            || src.is_from_me
            || src.broadcast_list_owner.is_some()
            || src.recipient.is_some()
            || src.recipient_alt.is_some()
            || !matches!(info.category, MessageCategory::Empty)
            || info.is_offline
            || info.bot_info.is_some()
            || info.device_sent_meta.is_some()
            || info.peer_recipient_pn.is_some()
            || info.meta_info.as_ref().is_some_and(|meta| {
                meta.is_group_status
                    || meta.scheduled.is_some()
                    || meta.session_scope.is_some()
                    || meta.thread_message_id.is_some()
                    || meta.target_id.is_some()
                    || meta.target_chat.is_some()
                    || meta.target_sender.is_some()
            })
            || incoming.ephemeral_expiration.is_some_and(|n| n != 0)
            || row.group_author.is_none()
            || row.attachment.is_some()
            || row.poll.is_some()
            || row.location.is_some()
            || row.link_preview.is_some()
            || !row
                .reference
                .as_ref()
                .is_some_and(|r| !r.forwarded && r.quote.is_none())
        {
            return None;
        }
        let chat = group_jid(&src.chat)?;
        if routes.peer(&account, &chat.to_string()) != row.peer {
            return None;
        }
        let sender = direct(&src.sender)?;
        if crate::relations::local(client, &sender)
            || src.sender_alt.as_ref().is_some_and(|alt| {
                direct(alt).is_none_or(|jid| crate::relations::local(client, &jid))
            })
        {
            return None;
        }
        // The namespace is the authenticated sender's actual primary, never
        // an alternate or a guessed PN/LID mapping. An explicit clash fails.
        let mode = match (src.addressing_mode, sender.is_lid()) {
            (Some(AddressingMode::Lid) | None, true) => AddressingMode::Lid,
            (Some(AddressingMode::Pn) | None, false) => AddressingMode::Pn,
            _ => return None,
        };
        let (own, authority) =
            group_device_echo::held_member(client, routes, &account, &row.peer, mode)?;
        let review = routes
            .group_echo
            .live_serial(account, row.peer, authority, row.at_ms)?;
        if !mentions_own(&incoming.message, &row.body, &own)? {
            return None;
        }
        Some(Self {
            mode,
            authority,
            review,
        })
    }

    pub(crate) fn current(
        self,
        client: &Client,
        routes: &Routes,
        account: Scope,
        row: &Text,
    ) -> bool {
        group_device_echo::held_member(client, routes, &account, &row.peer, self.mode)
            .is_some_and(|(_, authority)| authority == self.authority)
            && routes
                .group_echo
                .live_serial(account, row.peer, self.authority, row.at_ms)
                == Some(self.review)
    }
}

fn mentions_own(message: &wa::Message, body: &str, own: &Jid) -> Option<bool> {
    use wa::message::extended_text_message::PreviewType;
    if message.is_view_once() || message.is_forwarded() {
        return None;
    }
    let ext = message.extended_text_message.as_option()?;
    if ext.text.as_deref() != Some(body)
        || ext.view_once == Some(true)
        || ext
            .preview_type
            .is_some_and(|kind| kind != PreviewType::NONE)
    {
        return None;
    }
    let ctx = ext.context_info.as_option()?;
    if !(1..=MAX_MENTIONS).contains(&ctx.mentioned_jid.len())
        || ctx.expiration.is_some_and(|n| n != 0)
        || ctx.forwarding_score.is_some_and(|n| n != 0)
        || ctx.is_forwarded == Some(true)
    {
        return None;
    }
    let mut matching = false;
    let mut inner = 0;
    for raw in &ctx.mentioned_jid {
        let raw: &str = raw;
        if !(1..=64).contains(&raw.len()) || !raw.is_ascii() {
            return None;
        }
        let jid = raw.parse::<Jid>().ok()?;
        if jid.device != 0
            || jid.agent != 0
            || direct(&jid).as_ref() != Some(&jid)
            || jid.to_string().as_str() != raw
        {
            return None;
        }
        matching |= &jid == own;
        inner += length_delimited(15, raw.len() as u32);
    }
    // Allow harmless explicit zero/default flags, but no quote, group-wide
    // mention, sharing restrictions, disappearing mode, or hidden metadata.
    inner += 3
        * (u32::from(ctx.expiration.is_some())
            + u32::from(ctx.forwarding_score.is_some())
            + u32::from(ctx.is_forwarded.is_some()));
    if ctx.encoded_len() != inner {
        return None;
    }
    let leaf = length_delimited(1, body.len() as u32)
        + length_delimited(17, inner)
        + 2 * u32::from(ext.preview_type.is_some())
        + 3 * u32::from(ext.view_once.is_some());
    let outer = length_delimited(6, leaf)
        + match message.message_context_info.as_option() {
            Some(ctx) => length_delimited(35, crate::polls::ordinary_context(ctx)?),
            None => 0,
        };
    (ext.encoded_len() == leaf && message.encoded_len() == outer).then_some(matching)
}
