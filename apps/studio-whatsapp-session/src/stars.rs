//! Read only the pin's authenticated typed app-state observations. This
//! observer never requests history, sync or mutation and exports no address.
use std::sync::{Arc, Weak};

use tokio::sync::{mpsc, watch};
use whatsapp_rust::prelude::{Client, Event, EventHandler, EventInterest, EventKind};

use crate::{
    relations::{local, message_id},
    text::{Routes, direct, group_jid},
    wire::{Scope, StarChange, Target},
};

pub(crate) struct Observed {
    pub(crate) scope: Scope,
    pub(crate) change: StarChange,
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) changes: mpsc::Sender<Observed>,
    pub(crate) gap: watch::Sender<bool>,
}

impl Observer {
    fn incomplete(&self) {
        self.gap.send_if_modified(|gap| {
            let changed = !*gap;
            *gap = true;
            changed
        });
    }
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::StarUpdate])
    }

    fn handle_event(&self, event: Arc<Event>) {
        let Event::StarUpdate(update) = &*event else {
            return;
        };
        if *self.gap.borrow() || !message_id(&update.message_id) {
            return;
        }
        let Some(client) = self.client.upgrade() else {
            return;
        };
        if !client.is_logged_in() || !client.is_socket_connected() {
            return;
        }
        let Some(scope) = self.routes.account_scope(&client) else {
            return;
        };
        let Some(chat) = group_jid(&update.chat_jid).or_else(|| direct(&update.chat_jid)) else {
            return;
        };
        let group = chat.is_group();
        if !group && (local(&client, &chat) || (update.from_me && chat != update.chat_jid)) {
            return;
        }
        let peer = self.routes.peer(&scope, &chat.to_string());
        let group_own = group && update.from_me;
        let key = match (group, update.from_me, update.participant_jid.as_ref()) {
            // The pin's app-state index uses participant "0" for a message
            // authored by this account, including groups. Resolve this same
            // group+stanza digest only in the star ledger, never as a quote or
            // as a receipt. No fallback to a participant or alias.
            (_, true, None) => self.routes.receipt_key(&scope, &peer, &update.message_id),
            (false, false, None) => {
                self.routes
                    .message_reference(&scope, &peer, &chat, &update.message_id)
            }
            (true, false, Some(participant)) => {
                let Some(author) = direct(participant).filter(|actor| !local(&client, actor))
                else {
                    return;
                };
                self.routes
                    .message_reference(&scope, &peer, &author, &update.message_id)
            }
            // Conflicting own/participant evidence or unsupported shape.
            _ => return,
        };
        let Some(version_ms) = update
            .action_timestamp
            .map(|time| time.as_millis())
            .filter(|n| *n > 0)
        else {
            self.incomplete();
            return;
        };
        let Some(starred) = update.action.starred else {
            self.incomplete();
            return;
        };
        let change = StarChange {
            peer,
            target: Target {
                outgoing: update.from_me,
                key,
            },
            version_ms,
            starred,
            group_own,
        };
        self.routes.group_stars.observe(scope, change);
        if self.changes.try_send(Observed { scope, change }).is_err() {
            self.incomplete();
        }
    }
}
