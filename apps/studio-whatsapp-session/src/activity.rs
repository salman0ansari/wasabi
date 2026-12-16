//! Local event-bus observation only. No outgoing presence, subscriptions,
//! recording contents, actor display names, or database work.
use std::sync::{Arc, Weak};

use tokio::sync::watch;
use whatsapp_rust::{
    prelude::{Client, Event, EventHandler, EventInterest, EventKind},
    wacore::types::presence::ChatActivity,
};

use crate::{
    relations::local,
    text::{Routes, direct, group_jid},
    wire::{self, ActiveChat, Scope},
};

struct Entry {
    account: Scope,
    peer: Scope,
    actor: Scope,
    group: bool,
    kind: Option<wire::ChatActivity>,
    at_ns: u64,
    until_ns: u64,
}

#[derive(Default)]
pub(crate) struct Snapshot(Vec<Entry>);

impl Snapshot {
    pub(crate) fn live(&self, scope: Scope, now: u64) -> Vec<ActiveChat> {
        self.0
            .iter()
            .filter(|row| row.account == scope && row.at_ns <= now && now < row.until_ns)
            .filter_map(|row| {
                Some(ActiveChat {
                    peer: row.peer,
                    actor: row.actor,
                    group: row.group,
                    kind: row.kind?,
                    until_ns: row.until_ns,
                })
            })
            .collect()
    }

    fn receive(&mut self, next: Entry) {
        self.0
            .retain(|row| row.until_ns > next.at_ns && row.account == next.account);
        if let Some(row) = self
            .0
            .iter_mut()
            .find(|row| row.peer == next.peer && row.actor == next.actor && row.group == next.group)
        {
            // A pause only stops this actor. At equal clock stamps a pause
            // wins rather than resurrecting an indicator out of order.
            if next.at_ns > row.at_ns || (next.at_ns == row.at_ns && next.kind.is_none()) {
                *row = next;
            }
            return;
        }
        if self.0.len() >= wire::MAX_ACTIVITY
            && let Some((index, _)) = self.0.iter().enumerate().min_by_key(|(_, r)| r.at_ns)
        {
            self.0.swap_remove(index);
        }
        self.0.push(next);
    }
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) latest: watch::Sender<Snapshot>,
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::ChatPresence])
    }

    fn handle_event(&self, event: Arc<Event>) {
        let Event::ChatPresence(change) = &*event else {
            return;
        };
        let Some(client) = self.client.upgrade() else {
            return;
        };
        if !client.is_logged_in() || !client.is_socket_connected() || change.source.is_from_me {
            return;
        }
        let Some(account) = self.routes.account_scope(&client) else {
            return;
        };
        let Some(actor) = direct(&change.source.sender) else {
            return;
        };
        if local(&client, &actor) {
            return;
        }
        let chat = if change.source.is_group {
            let Some(group) = group_jid(&change.source.chat) else {
                return;
            };
            group
        } else {
            let Some(peer) = direct(&change.source.chat) else {
                return;
            };
            if peer != actor {
                return;
            }
            peer
        };
        let kind = match change.state {
            ChatActivity::Typing => Some(wire::ChatActivity::Composing),
            ChatActivity::RecordingAudio => Some(wire::ChatActivity::Recording),
            ChatActivity::Idle => None,
            _ => return,
        };
        let Some(at_ns) = wire::boot_ns() else {
            return;
        };
        let peer = self.routes.peer(&account, &chat.to_string());
        let group = change.source.is_group;
        let actor = if group {
            self.routes.digest(
                b"chat-activity",
                &[&account, &peer, actor.to_string().as_bytes()],
            )
        } else {
            peer
        };
        self.latest.send_modify(|snapshot| {
            snapshot.receive(Entry {
                account,
                peer,
                actor,
                group,
                kind,
                at_ns,
                until_ns: at_ns.saturating_add(wire::ACTIVITY_LIFE_NS),
            })
        });
    }
}
