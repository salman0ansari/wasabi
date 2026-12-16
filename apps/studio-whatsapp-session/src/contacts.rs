//! Passive account app-state observation only. Never issue a contact,
//! address-book, usync, history, write or lookup request.
use std::sync::{Arc, Weak};

use crate::{
    text::{Routes, direct, display_name},
    wire::{Contact, SavedContact, Scope},
};
use tokio::sync::{mpsc, watch};
use whatsapp_rust::{
    Jid,
    prelude::{Client, Event, EventHandler, EventInterest, EventKind},
};

pub(crate) const CAPACITY: usize = 2048;

pub(crate) struct Observed {
    pub(crate) scope: Scope,
    pub(crate) contact: Contact,
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) changes: mpsc::Sender<Observed>,
    pub(crate) gap: watch::Sender<bool>,
}

impl Observer {
    fn gap(&self) {
        self.gap.send_if_modified(|gap| {
            if *gap {
                false
            } else {
                *gap = true;
                true
            }
        });
    }

    fn observe(&self, jid: &Jid, scope: Scope, version: Option<i64>, name: Option<&str>) {
        // The pin's typed "contact" app-state action is indexed by a bare
        // phone-number JID. Do not invent LID mappings from display metadata.
        if !jid.is_pn() || jid.device != 0 || jid.agent != 0 {
            return;
        }
        let Some(jid) = direct(jid) else {
            return;
        };
        let Some(version_ms) = version.filter(|n| *n > 0) else {
            // A real remove without a usable order must not leave a possibly
            // withdrawn saved contact selectable.
            if name.is_none() {
                self.gap();
            }
            return;
        };
        let address = jid.to_string();
        let peer = self.routes.peer(&scope, &address);
        let saved = if let Some(name) = name {
            let Some(ending) = jid
                .user
                .get(jid.user.len().saturating_sub(4)..)
                .filter(|s| s.len() == 4)
            else {
                return;
            };
            let label = if name.is_empty() {
                format!("Saved contact ending {ending}")
            } else {
                name.to_owned()
            };
            let Ok(route) = self.routes.seal(&scope, &peer, &address) else {
                self.gap();
                return;
            };
            Some(SavedContact {
                label,
                ending: ending.to_owned(),
                route,
            })
        } else {
            None
        };
        let item = Observed {
            scope,
            contact: Contact {
                peer,
                version_ms,
                saved,
            },
        };
        if self.changes.try_send(item).is_err() {
            self.gap();
        }
    }
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::ContactUpdate, EventKind::ContactRemoved])
    }

    fn handle_event(&self, event: Arc<Event>) {
        if *self.gap.borrow() {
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
        match &*event {
            Event::ContactUpdate(update) => {
                if client.pn().and_then(|me| direct(&me)).as_ref() == Some(&update.jid) {
                    return; // Never turn the linked owner's address into a recipient.
                }
                let mut name = display_name(update.action.full_name.as_deref().unwrap_or_default());
                if name.is_empty() {
                    name = display_name(update.action.first_name.as_deref().unwrap_or_default());
                }
                self.observe(
                    &update.jid,
                    scope,
                    update.action_timestamp.map(|ts| ts.as_millis()),
                    Some(&name),
                );
            }
            Event::ContactRemoved(remove) => {
                self.observe(
                    &remove.jid,
                    scope,
                    remove.action_timestamp.map(|ts| ts.as_millis()),
                    None,
                );
            }
            _ => {}
        }
    }
}
