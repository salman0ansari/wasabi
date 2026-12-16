//! Normal authenticated app-state events only. Neither the Studio nor this
//! observer requests app-state or invokes the SDK's setting mutation methods.
use std::sync::{Arc, Weak};

use tokio::sync::{mpsc, watch};
use whatsapp_rust::prelude::{Client, Event, EventHandler, EventInterest, EventKind};

use crate::{
    relations::local,
    text::{Routes, direct, group_jid},
    wire::{InboxObservation, ObservedField, Scope},
};

pub(crate) struct Observation {
    pub(crate) scope: Scope,
    pub(crate) change: InboxObservation,
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) changes: mpsc::Sender<Observation>,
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
        EventInterest::of(&[
            EventKind::ArchiveUpdate,
            EventKind::PinUpdate,
            EventKind::MuteUpdate,
            EventKind::MarkChatAsReadUpdate,
        ])
    }

    fn handle_event(&self, event: Arc<Event>) {
        if *self.gap.borrow() {
            return;
        }
        let (jid, field, version, enabled, until) = match &*event {
            Event::ArchiveUpdate(item) => (
                &item.jid,
                ObservedField::Archive,
                item.action_timestamp,
                item.action.archived,
                None,
            ),
            Event::PinUpdate(item) => (
                &item.jid,
                ObservedField::Pin,
                item.action_timestamp,
                item.action.pinned,
                None,
            ),
            Event::MuteUpdate(item) => (
                &item.jid,
                ObservedField::Mute,
                item.action_timestamp,
                item.action.muted,
                item.action.mute_end_timestamp,
            ),
            Event::MarkChatAsReadUpdate(item) => (
                &item.jid,
                ObservedField::Read,
                item.action_timestamp,
                item.action.read,
                None,
            ),
            _ => return,
        };
        let Some(client) = self.client.upgrade() else {
            return;
        };
        if !client.is_logged_in() || !client.is_socket_connected() {
            return;
        }
        let Some(scope) = self.routes.account_scope(&client) else {
            return;
        };
        let Some(chat) = group_jid(jid).or_else(|| direct(jid)) else {
            return;
        };
        let group = chat.is_group();
        if !group && local(&client, &chat) {
            return;
        }
        // A missing boolean is not "off", and the dispatch timestamp may
        // be fabricated locally. Do not order a replacement with either.
        let (Some(enabled), Some(version_ms)) =
            (enabled, version.map(|t| t.as_millis()).filter(|t| *t > 0))
        else {
            self.incomplete();
            return;
        };
        let mute_until_ms = if field == ObservedField::Mute && enabled {
            // Pinned SDK uses -1 for indefinitely and positive epoch-ms for
            // a timed mute. Unknown/other data has no expiry claim.
            until.filter(|t| *t == -1 || *t > 0)
        } else {
            None
        };
        let change = InboxObservation {
            peer: self.routes.peer(&scope, &chat.to_string()),
            group,
            field,
            version_ms,
            enabled,
            mute_until_ms,
        };
        if self
            .changes
            .try_send(Observation { scope, change })
            .is_err()
        {
            self.incomplete();
        }
    }
}
