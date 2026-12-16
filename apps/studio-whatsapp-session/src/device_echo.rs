//! Live authenticated copies of ordinary own-device direct text. The
//! canonical PN must be explicit on this very stanza. No contact lookup,
//! cached alias guess, readable recipient, or history subscription.
use std::collections::BTreeSet;

use whatsapp_rust::{Client, Jid, prelude::InboundMessage};

use crate::{
    relations::{local, message_id},
    self_chat::ordinary_text,
    text::{Routes, direct},
    wire::{BlockedContactsOutcome, DirectEcho, MAX_BLOCKED_CONTACTS, Scope, Text},
};

// Only a veto over known positive block evidence from this verified session.
// Neither an empty set nor a successful unblock claims current permission.
#[derive(Default)]
pub(crate) struct BlockVeto {
    peers: BTreeSet<Scope>,
    incomplete: bool,
}

impl BlockVeto {
    pub(crate) fn remember(&mut self, peer: Scope) {
        if self.peers.len() < MAX_BLOCKED_CONTACTS {
            self.peers.insert(peer);
        } else if !self.peers.contains(&peer) {
            self.incomplete = true;
        }
    }

    pub(crate) fn observe(&mut self, outcome: &BlockedContactsOutcome) {
        match outcome {
            BlockedContactsOutcome::Observed(view) => {
                self.incomplete |= view.unnamed;
                for peer in &view.peers {
                    self.remember(*peer);
                }
            }
            BlockedContactsOutcome::TooLarge => self.incomplete = true,
            _ => {}
        }
    }

    pub(crate) fn refuses(&self, row: &Text, echo: DirectEcho, pending: Option<Scope>) -> bool {
        let veto = |peer| pending == Some(peer) || self.peers.contains(&peer);
        self.incomplete || veto(row.peer) || echo.lid.is_some_and(|(peer, _)| veto(peer))
    }
}

struct Recipient {
    phone: Jid,
    lid: Option<Jid>,
    other_device: bool,
}

fn address(client: &Client, incoming: &InboundMessage) -> Option<Recipient> {
    let info = &incoming.info;
    let src = &info.source;
    if !src.is_from_me
        || src.is_group
        || src.broadcast_list_owner.is_some()
        || info.is_status_stanza
        || info.is_offline
        || info.unavailable_request_id.is_some()
        || info.bot_info.is_some()
        || incoming.ephemeral_expiration.is_some_and(|secs| secs != 0)
        || incoming.comment_target.is_some()
    {
        return None;
    }
    let sender = direct(&src.sender)?;
    if !local(client, &sender)
        || src
            .sender_alt
            .as_ref()
            .is_some_and(|alt| !direct(alt).is_some_and(|jid| local(client, &jid)))
    {
        return None;
    }
    let to = src.recipient.as_ref()?;
    if direct(to).as_ref() != Some(to) || to != &src.chat || local(client, to) {
        return None;
    }
    let (phone, lid) = if to.is_pn() {
        if src.recipient_alt.is_some() {
            return None;
        }
        (to.clone(), None)
    } else {
        // SDK MessageSource::recipient_alt in this pin is from the stanza's
        // explicit peer_recipient_pn; neither prewarmed aliases nor sender_alt
        // may stand in for it.
        let phone = src.recipient_alt.as_ref()?;
        if !to.is_lid()
            || !phone.is_pn()
            || info.peer_recipient_pn.as_ref() != Some(phone)
            || direct(phone).as_ref() != Some(phone)
            || local(client, phone)
        {
            return None;
        }
        (phone.clone(), Some(to.clone()))
    };
    if info.device_sent_meta.as_ref().is_some_and(|meta| {
        meta.destination_jid.len() > 96
            || !meta.destination_jid.parse::<Jid>().is_ok_and(|jid| {
                direct(&jid).as_ref() == Some(&jid) && (jid == phone || lid.as_ref() == Some(&jid))
            })
    }) {
        return None;
    }
    let snapshot = client.persistence_manager().get_device_snapshot();
    let this_device = snapshot.pn.as_ref()?.device;
    // A reflection of THIS companion can only corroborate its already
    // reserved row. A fresh row needs the original sender device to differ.
    let other_device = this_device != 0
        && src.sender.device != this_device
        && (sender.is_pn()
            || snapshot
                .lid
                .as_ref()
                .is_some_and(|own| own.device == this_device));
    Some(Recipient {
        phone,
        lid,
        other_device,
    })
}

// Live other-device source proof for a bodyless revoke. Unlike a new
// history row, this can remember the exact LID alone without resolving it.
pub(crate) fn may_hold_revoke(client: &Client, incoming: &InboundMessage) -> bool {
    let info = &incoming.info;
    let src = &info.source;
    let Some(to) = src.recipient.as_ref() else {
        return false;
    };
    if !src.is_from_me
        || src.is_group
        || info.is_offline
        || info.bot_info.is_some()
        || src.broadcast_list_owner.is_some()
        || direct(to).as_ref() != Some(to)
        || to != &src.chat
        || local(client, to)
    {
        return false;
    }
    let Some(sender) = direct(&src.sender).filter(|jid| local(client, jid)) else {
        return false;
    };
    let snapshot = client.persistence_manager().get_device_snapshot();
    let Some(device) = snapshot
        .pn
        .as_ref()
        .map(|pn| pn.device)
        .filter(|device| *device != 0)
    else {
        return false;
    };
    src.sender.device != device
        && (sender.is_pn()
            || snapshot
                .lid
                .as_ref()
                .is_some_and(|own| own.device == device))
}

impl Routes {
    pub(crate) fn project_direct_echo(
        &self,
        client: &Client,
        scope: &Scope,
        incoming: &InboundMessage,
    ) -> Option<Text> {
        let recipient = address(client, incoming)?;
        let body = ordinary_text(&incoming.message)?;
        let id = incoming.info.id.as_str();
        let at_ms = incoming.info.timestamp.as_millis();
        if !message_id(id) || at_ms <= 0 || self.account_scope(client) != Some(*scope) {
            return None;
        }
        let peer = self.peer(scope, &recipient.phone.to_string());
        let lid = recipient.lid.map(|lid| {
            let peer = self.peer(scope, &lid.to_string());
            (peer, self.receipt_key(scope, &peer, id))
        });
        Some(Text {
            peer,
            event: self.receipt_key(scope, &peer, id),
            route: Vec::new(), // This observation cannot create or route a chat.
            label: String::new(),
            group_author: None,
            mentioned_you: false,
            attachment: None,
            poll: None,
            location: None,
            link_preview: None,
            reference: None,
            direct_echo: Some(DirectEcho {
                lid,
                other_device: recipient.other_device,
            }),
            group_echo: None,
            at_ms,
            body: body.to_owned(),
        })
    }
}
