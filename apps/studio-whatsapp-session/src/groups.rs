//! Small passive facts about the exact authenticated group, never a roster
//! or a query. Group subjects are not guessed from sender or push names.
use crate::{
    text::{Routes, display_name, group_jid},
    wire::{GroupChange, GroupFact, Scope},
};
use std::sync::{Arc, Weak};
use tokio::sync::mpsc;
use whatsapp_rust::{
    prelude::{Client, Event, EventHandler, EventInterest, EventKind},
    wacore::stanza::groups::GroupNotificationAction,
};

pub(crate) struct Observed {
    pub(crate) scope: Scope,
    pub(crate) change: GroupChange,
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) updates: mpsc::Sender<Observed>,
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::GroupUpdate])
    }

    fn handle_event(&self, event: Arc<Event>) {
        let Event::GroupUpdate(update) = &*event else {
            return;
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
        let Some(group) = group_jid(&update.group_jid) else {
            return;
        };
        let at = update.timestamp.as_millis();
        let (at_ms, fact) = match &*update.action {
            GroupNotificationAction::Subject {
                subject,
                subject_time,
                ..
            } => {
                let subject = display_name(subject);
                if subject.is_empty() {
                    return;
                }
                let time = subject_time
                    .and_then(|secs| secs.checked_mul(1000))
                    .and_then(|ms| i64::try_from(ms).ok())
                    .filter(|ms| *ms > 0)
                    .unwrap_or(at);
                (time, GroupFact::Subject(subject))
            }
            GroupNotificationAction::Announce => (at, GroupFact::AdminPosting(true)),
            GroupNotificationAction::NotAnnounce => (at, GroupFact::AdminPosting(false)),
            GroupNotificationAction::Ephemeral { expiration, .. } if *expiration <= 31_536_000 => {
                (at, GroupFact::Disappearing(*expiration))
            }
            _ => return,
        };
        if at_ms <= 0 {
            return;
        }
        let peer = self.routes.peer(&scope, &group.to_string());
        // Presentation only: no message receipt or permission is granted by
        // these optional facts. Pressure may leave last-observed values stale.
        let _ = self.updates.try_send(Observed {
            scope,
            change: GroupChange { peer, at_ms, fact },
        });
    }
}
