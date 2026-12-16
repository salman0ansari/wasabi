//! Private lower bounds from authenticated recipient receipts, scoped to an
//! exact originally acknowledged message and its one observed roster namespace.
use std::{collections::VecDeque, sync::Mutex};

use whatsapp_rust::{
    Jid,
    features::GroupMetadata,
    prelude::Client,
    types::{events::Receipt, message::AddressingMode},
    wacore::types::presence::ReceiptType,
};

use crate::{
    relations::{local, message_id},
    text::{Routes, direct},
    wire::{
        GroupReceiptCounts, GroupReceiptQuery, MAX_GROUP_RECEIPT_PARTICIPANTS, MAX_RECEIPTS, Scope,
    },
};

const KEEP_MESSAGES: usize = 32;
const DELIVERED: u8 = 1;
const READ: u8 = 2;

pub(crate) struct Audience {
    mode: AddressingMode,
    actors: Vec<(Scope, u8)>,
}

fn in_mode(jid: &Jid, mode: AddressingMode) -> bool {
    match mode {
        AddressingMode::Pn => jid.is_pn(),
        AddressingMode::Lid => jid.is_lid(),
    }
}

fn actor_key(routes: &Routes, account: &Scope, peer: &Scope, jid: &Jid) -> Scope {
    routes.digest(
        b"group-receipt-observer/v1",
        &[account, peer, jid.to_string().as_bytes()],
    )
}

impl Audience {
    pub(crate) fn from_preflight(
        client: &Client,
        routes: &Routes,
        account: &Scope,
        peer: &Scope,
        metadata: &GroupMetadata,
    ) -> Option<Self> {
        let mode = metadata.addressing_mode;
        if metadata.is_support_group
            || metadata.participants.len() > usize::from(MAX_GROUP_RECEIPT_PARTICIPANTS)
        {
            return None;
        }
        let mut actors = Vec::with_capacity(metadata.participants.len());
        for member in &metadata.participants {
            let Some(primary) = direct(&member.jid) else {
                continue;
            };
            if local(client, &primary) {
                continue;
            }
            let own_namespace = if in_mode(&primary, mode) {
                Some(primary)
            } else {
                match mode {
                    AddressingMode::Pn => member.phone_number.as_ref(),
                    AddressingMode::Lid => member.lid.as_ref(),
                }
                .and_then(direct)
                .filter(|jid| in_mode(jid, mode))
            };
            if let Some(jid) = own_namespace.filter(|jid| !local(client, jid)) {
                actors.push((actor_key(routes, account, peer, &jid), 0));
            }
        }
        actors.sort_unstable_by_key(|row| row.0);
        if actors.windows(2).any(|rows| rows[0].0 == rows[1].0) {
            return None; // Incomplete/conflicting aliases do not attest distinct people.
        }
        Some(Self { mode, actors })
    }
}

struct Saved {
    account: Scope,
    peer: Scope,
    key: Scope,
    audience: Audience,
}

#[derive(Default)]
pub(crate) struct Book {
    rows: Mutex<VecDeque<Saved>>,
}

impl Book {
    pub(crate) fn acknowledged(&self, account: Scope, peer: Scope, key: Scope, audience: Audience) {
        let Ok(mut rows) = self.rows.lock() else {
            return;
        };
        if rows
            .iter()
            .any(|row| row.account == account && row.peer == peer && row.key == key)
        {
            return;
        }
        if rows.len() == KEEP_MESSAGES {
            let _ = rows.pop_front();
        }
        rows.push_back(Saved {
            account,
            peer,
            key,
            audience,
        });
    }

    pub(crate) fn observe(
        &self,
        client: &Client,
        routes: &Routes,
        account: &Scope,
        group: &Jid,
        receipt: &Receipt,
    ) {
        let bit = match receipt.r#type {
            ReceiptType::Delivered => DELIVERED,
            ReceiptType::Read => READ,
            _ => return,
        };
        if receipt.offline
            || receipt.source.is_from_me
            || receipt.source.recipient.is_some()
            || !(1..=MAX_RECEIPTS).contains(&receipt.message_ids.len())
        {
            return;
        }
        let Some(sender) = direct(&receipt.source.sender).filter(|jid| !local(client, jid)) else {
            return;
        };
        let alias = receipt
            .source
            .sender_alt
            .as_ref()
            .and_then(direct)
            .filter(|alias| sender.is_lid() && alias.is_pn());
        if alias.as_ref().is_some_and(|alias| local(client, alias)) {
            return;
        }
        let peer = routes.peer(account, &group.to_string());
        let pn = if sender.is_pn() {
            Some(&sender)
        } else {
            alias.as_ref()
        };
        let lid = sender.is_lid().then_some(&sender);
        let Ok(mut rows) = self.rows.try_lock() else {
            return;
        };
        if rows.is_empty() {
            return;
        }
        for id in &receipt.message_ids {
            if !message_id(id.as_str()) {
                continue;
            }
            let key = routes.receipt_key(account, &peer, id.as_str());
            if let Some(row) = rows
                .iter_mut()
                .find(|row| row.account == *account && row.peer == peer && row.key == key)
            {
                let actor = match row.audience.mode {
                    AddressingMode::Pn => pn,
                    AddressingMode::Lid => lid,
                };
                if let Some(actor) = actor {
                    let hash = actor_key(routes, account, &peer, actor);
                    if let Ok(i) = row
                        .audience
                        .actors
                        .binary_search_by_key(&hash, |member| member.0)
                    {
                        row.audience.actors[i].1 |= bit;
                    }
                }
            }
        }
    }

    pub(crate) fn counts(
        &self,
        account: Scope,
        request: GroupReceiptQuery,
    ) -> Option<GroupReceiptCounts> {
        let rows = self.rows.lock().ok()?;
        let row = rows.iter().find(|row| {
            row.account == account && row.peer == request.peer && row.key == request.key
        })?;
        let delivered = row
            .audience
            .actors
            .iter()
            .filter(|(_, bits)| *bits & DELIVERED != 0)
            .count();
        let read = row
            .audience
            .actors
            .iter()
            .filter(|(_, bits)| *bits & READ != 0)
            .count();
        Some(GroupReceiptCounts {
            delivered: delivered.try_into().ok()?,
            read: read.try_into().ok()?,
        })
    }
}
