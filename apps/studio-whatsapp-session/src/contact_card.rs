//! A recent strictly ordinary direct contact card, not a saved contact.
//! The source phone is never queried, dialed, copied, or used as authority.
use std::{
    collections::VecDeque,
    io::{self, Write},
    time::{SystemTime, UNIX_EPOCH},
};

use whatsapp_rust::{
    Client,
    prelude::{InboundMessage, MessageExt, ProtoMessage},
    types::message::EditAttribute,
};

use crate::{
    relations::{local, message_id},
    text::{Routes, direct, length_delimited},
    wire::{
        CONTACT_CARD_CAPACITY, CONTACT_CARD_LIFE_NS, ContactCardDetails, ContactCardNotice, Frame,
        Mutation, MutationAction, Scope, boot_ns, valid_card_name,
    },
};

const VCARD_LIMIT: usize = 1024;
const RECENT_MS: i64 = 300_000;
const TOMBSTONES: usize = 64;

fn phone_field(header: &str, value: &str) -> Option<String> {
    let mut head = header.split(';');
    if !head.next()?.eq_ignore_ascii_case("TEL") {
        return None;
    }
    let digits = value.strip_prefix('+')?;
    if !(7..=15).contains(&digits.len())
        || digits.starts_with('0')
        || !digits.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let mut waid = false;
    let mut types = 0_u8;
    for param in head.take(6) {
        let (key, kind) = param.split_once('=')?;
        if key.eq_ignore_ascii_case("waid") && !waid && kind == digits {
            waid = true;
        } else if key.eq_ignore_ascii_case("type") {
            for item in kind.split(',') {
                let flag = match item.to_ascii_lowercase().as_str() {
                    "cell" => 1,
                    "voice" => 2,
                    "home" => 4,
                    "work" => 8,
                    "pref" => 16,
                    _ => return None,
                };
                if types & flag != 0 {
                    return None;
                }
                types |= flag;
            }
        } else {
            return None;
        }
    }
    if header.split(';').count() > 6 {
        return None;
    }
    Some(value.to_owned())
}

fn fields(body: &str) -> Option<ContactCardDetails> {
    // No folded, escaped or quoted-printable values, URI parameters, unknown
    // properties, repeated values, groups, arrays, photos or extra content.
    if body.len() > VCARD_LIMIT || body.contains('\\') {
        return None;
    }
    let mut lines = body.lines();
    if lines.next()? != "BEGIN:VCARD" || lines.next()? != "VERSION:3.0" {
        return None;
    }
    let mut name = None;
    let mut phone = None;
    let mut structured = false;
    for _ in 0..4 {
        let line = lines.next()?;
        if line == "END:VCARD" {
            if lines.next().is_some() {
                return None;
            }
            let card = ContactCardDetails { name: name?, phone };
            return card.valid().then_some(card);
        }
        let (header, value) = line.split_once(':')?;
        if header == "FN" && name.is_none() && valid_card_name(value) {
            name = Some(value.to_owned());
        } else if header == "N"
            && !structured
            && value.split(';').count() == 5
            && value
                .split(';')
                .all(|part| part.is_empty() || (part.len() <= 60 && valid_card_name(part)))
        {
            structured = true;
        } else if phone.is_none() {
            phone = Some(phone_field(header, value)?);
        } else {
            return None;
        }
    }
    None
}

pub(crate) struct Candidate {
    notice: ContactCardNotice,
    details: ContactCardDetails,
}

impl Candidate {
    pub(crate) fn capture(
        client: &Client,
        routes: &Routes,
        account: Scope,
        incoming: &InboundMessage,
    ) -> Option<Self> {
        let info = &incoming.info;
        let source = &info.source;
        let message = &incoming.message;
        if info.is_status_stanza
            || source.is_group
            || source.is_from_me
            || info.unavailable_request_id.is_some()
            || !matches!(info.edit, EditAttribute::Empty)
            || incoming.edit_origin.is_some()
            || incoming.ephemeral_expiration.is_some_and(|n| n != 0)
            || incoming.comment_target.is_some()
            || !message_id(info.id.as_str())
            || message.is_view_once()
            || message.is_forwarded()
        {
            return None;
        }
        let sender = direct(&source.sender)?;
        if direct(&source.chat)? != sender || local(client, &sender) {
            return None;
        }
        let card = message.contact_message.as_option()?;
        let vcard = card
            .vcard
            .as_deref()
            .filter(|body| (1..=VCARD_LIMIT).contains(&body.len()))?;
        let display = card.display_name.as_deref();
        let mut shape = length_delimited(16, vcard.len() as u32);
        if let Some(value) = display {
            if !valid_card_name(value) {
                return None;
            }
            shape += length_delimited(1, value.len() as u32);
        }
        if let Some(context) = card.context_info.as_option() {
            if context.encoded_len() != 0 {
                return None;
            }
            shape += length_delimited(17, 0);
        }
        match card.is_self_contact {
            Some(true) => return None,
            Some(false) => shape += 3,
            None => (),
        }
        if card.encoded_len() != shape {
            return None;
        }
        let ordinary = match message.message_context_info.as_option() {
            Some(meta) => length_delimited(35, crate::polls::ordinary_context(meta)?),
            None => 0,
        };
        if message.encoded_len() != length_delimited(4, shape) + ordinary {
            return None;
        }
        let details = fields(vcard)?;
        if display.is_some_and(|name| name != details.name.as_str()) {
            return None;
        }

        let now = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis(),
        )
        .ok()?;
        let received_ms = info.timestamp.as_millis();
        let age = now.checked_sub(received_ms)?;
        if received_ms <= 0 || !(-30_000..=RECENT_MS).contains(&age) {
            return None;
        }
        let peer = routes.peer(&account, &sender.to_string());
        let key = routes.message_reference(&account, &peer, &sender, info.id.as_str());
        let notice = ContactCardNotice {
            account,
            peer,
            key,
            received_ms,
            until_ns: boot_ns()?.checked_add(CONTACT_CARD_LIFE_NS)?,
        };
        notice.live().then_some(Self { notice, details })
    }
}

#[derive(Default)]
pub(crate) struct Book {
    latest: VecDeque<Candidate>,
    revoked: VecDeque<(Scope, Scope, Scope, u64)>,
}

impl Book {
    pub(crate) fn prune(&mut self) {
        self.latest.retain(|card| card.notice.live());
        if let Some(now) = boot_ns() {
            self.revoked.retain(|(_, _, _, until)| *until > now);
        } else {
            self.revoked.clear();
        }
    }

    pub(crate) fn revoke(&mut self, account: Scope, events: &[Mutation]) {
        let Some(until) = boot_ns().and_then(|now| now.checked_add(CONTACT_CARD_LIFE_NS)) else {
            self.latest.clear();
            return;
        };
        for event in events {
            if event.group || event.own || !matches!(&event.action, MutationAction::Revoke) {
                continue;
            }
            self.latest.retain(|card| {
                card.notice.account != account
                    || card.notice.peer != event.peer
                    || card.notice.key != event.target
            });
            if self.revoked.len() == TOMBSTONES {
                self.revoked.pop_front();
            }
            self.revoked
                .push_back((account, event.peer, event.target, until));
        }
    }

    pub(crate) fn publish(
        &mut self,
        candidates: Vec<Candidate>,
        output: &mut impl Write,
    ) -> io::Result<()> {
        self.prune();
        for card in candidates {
            let notice = card.notice;
            if !notice.live()
                || self.revoked.iter().any(|&(account, peer, key, _)| {
                    (account, peer, key) == (notice.account, notice.peer, notice.key)
                })
                || self.latest.iter().any(|old| {
                    old.notice.account == notice.account
                        && old.notice.peer == notice.peer
                        && old.notice.key == notice.key
                })
            {
                continue;
            }
            if self.latest.len() == CONTACT_CARD_CAPACITY {
                self.latest.pop_front();
            }
            Frame::ContactCardNotice(notice).write(output)?;
            self.latest.push_back(card);
        }
        Ok(())
    }

    pub(crate) fn reveal(&mut self, notice: ContactCardNotice) -> Option<ContactCardDetails> {
        self.prune();
        self.latest
            .iter()
            .find(|card| card.notice == notice)
            .map(|card| card.details.clone())
    }
}
