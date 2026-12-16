//! Passive, exact SDK receipt observation. It never sends a read receipt or
//! drives retry. Unproven namespace aliases stay unconfirmed.
use std::sync::{Arc, Weak};

use crate::{
    text::{Routes, direct, group_jid},
    wire::{Evidence, Receipt, Scope},
};
use tokio::sync::mpsc;
use whatsapp_rust::{
    Jid,
    prelude::{Client, Event, EventHandler, EventInterest, EventKind},
    wacore::types::presence::ReceiptType,
};

pub(crate) struct Observed {
    pub(crate) scope: Scope,
    pub(crate) receipt: Receipt,
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) updates: mpsc::Sender<Observed>,
    pub(crate) group_receipts: Arc<crate::group_receipts::Book>,
}

impl Observer {
    fn push(&self, scope: Scope, recipient: &Jid, id: &str, evidence: Evidence) {
        if id.is_empty() || id.len() > 128 {
            return;
        }
        let peer = self.routes.peer(&scope, &recipient.to_string());
        let key = self.routes.receipt_key(&scope, &peer, id);
        // Status may remain at an older proven level on backpressure. Never
        // fill a gap from a clock, guessed identity or second send.
        let _ = self.updates.try_send(Observed {
            scope,
            receipt: Receipt {
                peer,
                key,
                evidence,
            },
        });
    }
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::ServerAck, EventKind::Receipt])
    }

    fn handle_event(&self, event: Arc<Event>) {
        let Some(client) = self.client.upgrade() else {
            return;
        };
        if !client.is_logged_in() || !client.is_socket_connected() {
            return;
        }
        let Some(scope) = self.routes.account_scope(&client) else {
            return;
        };
        let own_pn = client.pn().and_then(|jid| direct(&jid));
        let own_lid = client.lid().and_then(|jid| direct(&jid));
        let own = |jid: &Jid| own_pn.as_ref() == Some(jid) || own_lid.as_ref() == Some(jid);
        match &*event {
            Event::ServerAck(ack)
                if ack.class.as_deref() == Some("message") && ack.error.is_none() =>
            {
                let Some(address) = ack.from.as_ref().and_then(direct) else {
                    return;
                };
                if !own(&address) {
                    self.push(scope, &address, &ack.id, Evidence::Sent);
                }
            }
            Event::Receipt(receipt) => {
                // The pinned parser's group receipt DTO does not set is_group.
                // A canonical group chat, not the participant field, owns it.
                if let Some(group) = group_jid(&receipt.source.chat) {
                    self.group_receipts
                        .observe(&client, &self.routes, &scope, &group, receipt);
                    return;
                }
                if receipt.source.is_from_me || receipt.source.is_group {
                    return;
                }
                let evidence = match receipt.r#type {
                    ReceiptType::Delivered => Evidence::Delivered,
                    ReceiptType::Read => Evidence::Read,
                    _ => return,
                };
                let (Some(chat), Some(actor)) =
                    (direct(&receipt.source.chat), direct(&receipt.source.sender))
                else {
                    return;
                };
                if chat != actor
                    || own(&actor)
                    || receipt.message_ids.len() > crate::wire::MAX_RECEIPTS
                {
                    return;
                }
                // Only the pinned parser's explicit alternate supplied on
                // this very receipt, never a local lookup or display match.
                let alternate = receipt
                    .source
                    .sender_alt
                    .as_ref()
                    .and_then(direct)
                    .filter(|alt| actor.is_lid() && alt.is_pn() && !own(alt));
                for id in &receipt.message_ids {
                    self.push(scope, &actor, id.as_str(), evidence);
                    if let Some(alt) = &alternate {
                        self.push(scope, alt, id.as_str(), evidence);
                    }
                }
            }
            _ => {}
        }
    }
}
