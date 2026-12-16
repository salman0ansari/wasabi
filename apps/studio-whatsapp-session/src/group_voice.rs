//! Ephemeral authority for ordinary received group PTT. No fetch, address
//! translation, inferred roster membership, or identifier is exported here.
use std::collections::BTreeSet;

use whatsapp_rust::{
    Client, Jid,
    features::GroupMetadata,
    prelude::InboundMessage,
    types::message::{AddressingMode, EditAttribute, MessageCategory},
};

use crate::{
    group_device_echo::held_member,
    relations::{local, message_id},
    text::{Routes, direct, group_jid},
    wire::{Scope, Text, boot_ns},
};

const MAX_AUTHORS: usize = 256;
const REVIEW_NS: u64 = 240_000_000_000;

pub(crate) fn review_live(until_ns: u64) -> bool {
    boot_ns().is_some_and(|now| now < until_ns && until_ns - now <= REVIEW_NS)
}

pub(crate) struct Roster {
    pub(crate) mode: AddressingMode,
    pub(crate) until_ns: u64,
    pub(crate) authors: BTreeSet<Scope>,
}

impl Roster {
    // Called only with the already verified, ordinary full Group Details
    // answer and exact linked member; no independent provider query.
    pub(crate) fn from_review(
        routes: &Routes,
        account: Scope,
        chat: &Jid,
        group: &GroupMetadata,
    ) -> Option<Self> {
        if !(2..=MAX_AUTHORS).contains(&group.participants.len()) {
            return None;
        }
        let mode = group.addressing_mode;
        let mut authors = BTreeSet::new();
        for row in &group.participants {
            // Full, unique canonical primaries in the reviewed addressing mode.
            let actor = direct(&row.jid)?;
            if actor != row.jid || mode != namespace(&actor) {
                return None;
            }
            let key = routes.group_author_key(&account, chat, &actor);
            if key == [0; 32] || !authors.insert(key) {
                return None;
            }
        }
        Some(Self {
            mode,
            until_ns: boot_ns()?.checked_add(REVIEW_NS)?,
            authors,
        })
    }
}

fn namespace(actor: &Jid) -> AddressingMode {
    if actor.is_lid() {
        AddressingMode::Lid
    } else {
        AddressingMode::Pn
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Claim {
    account: Scope,
    peer: Scope,
    actor: Scope,
    authority: Scope,
    mode: AddressingMode,
    at_ms: i64,
    serial: u64,
    pub(crate) until_ns: u64,
}

impl Claim {
    pub(crate) fn capture(
        client: &Client,
        routes: &Routes,
        account: Scope,
        row: &Text,
        incoming: &InboundMessage,
    ) -> Option<Self> {
        let info = &incoming.info;
        let source = &info.source;
        if !source.is_group
            || source.is_from_me
            || source.broadcast_list_owner.is_some()
            || source.recipient.is_some()
            || source.recipient_alt.is_some()
            || info.is_offline
            || info.is_status_stanza
            || !matches!(info.category, MessageCategory::Empty)
            || !matches!(info.edit, EditAttribute::Empty)
            || !message_id(info.id.as_str())
            || info.unavailable_request_id.is_some()
            || info.device_sent_meta.is_some()
            || info.bot_info.is_some()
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
            || incoming.edit_origin.is_some()
            || incoming.comment_target.is_some()
            || incoming.ephemeral_expiration.is_some_and(|n| n != 0)
        {
            return None;
        }

        let chat = group_jid(&source.chat)?;
        let peer = routes.peer(&account, &chat.to_string());
        if peer != row.peer {
            return None;
        }
        let sender = direct(&source.sender)?;
        if source.sender.agent != 0
            || local(client, &sender)
            || source
                .sender_alt
                .as_ref()
                .is_some_and(|alt| direct(alt).is_none_or(|p| local(client, &p)))
        {
            return None;
        }
        let mode = namespace(&sender);
        if source.addressing_mode.is_some_and(|actual| actual != mode) {
            return None;
        }
        let actor = routes.group_author_key(&account, &chat, &sender);
        let reference = row.reference.as_ref()?;
        if row.group_author.as_ref()?.actor != actor
            || reference.identity
                != routes.message_reference(&account, &peer, &sender, info.id.as_str())
        {
            return None;
        }
        let (_, authority) = held_member(client, routes, &account, &peer, mode)?;
        let at_ms = row.at_ms;
        let (serial, until_ns) = routes
            .group_echo
            .voice_stamp(account, peer, authority, mode, actor, at_ms)?;
        Some(Self {
            account,
            peer,
            actor,
            authority,
            mode,
            at_ms,
            serial,
            until_ns,
        })
    }

    pub(crate) fn actor(self) -> Scope {
        self.actor
    }

    pub(crate) fn live(self, client: &Client, routes: &Routes) -> bool {
        review_live(self.until_ns)
            && held_member(client, routes, &self.account, &self.peer, self.mode)
                .is_some_and(|(_, authority)| authority == self.authority)
            && routes.group_echo.voice_stamp(
                self.account,
                self.peer,
                self.authority,
                self.mode,
                self.actor,
                self.at_ms,
            ) == Some((self.serial, self.until_ns))
    }
}
