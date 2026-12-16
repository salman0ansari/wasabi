//! Small passive facts about the exact authenticated group, never a roster
//! or a query. Group subjects are not guessed from sender or push names.
use crate::{
    relations::local,
    text::{Routes, direct, display_name, group_jid},
    wire::{GroupChange, GroupFact, Scope},
};
use std::sync::{Arc, Weak};
use tokio::sync::{mpsc, watch};
use whatsapp_rust::{
    prelude::{Client, Event, EventHandler, EventInterest, EventKind},
    wacore::stanza::groups::GroupNotificationAction,
};

pub(crate) struct Observed {
    pub(crate) scope: Scope,
    pub(crate) change: GroupChange,
}

#[derive(Clone, Copy)]
pub(crate) struct Membership {
    pub(crate) scope: Scope,
    pub(crate) peer: Scope,
    pub(crate) at_ms: i64,
    pub(crate) joined: bool,
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) updates: mpsc::Sender<Observed>,
    pub(crate) membership: watch::Sender<Option<Membership>>,
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[
            EventKind::GroupUpdate,
            EventKind::DisappearingModeChanged,
            EventKind::Notification,
        ])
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
        // These are vetoes only. A dirty aggregate or disappearing-mode
        // change can never establish membership or select a note.
        match &*event {
            Event::Notification(node)
                if node
                    .get()
                    .children()
                    .and_then(|children| children.first())
                    // Same pinned aggregate shape as parse_groups_dirty,
                    // without creating a second list of group identifiers.
                    .is_some_and(|first| first.tag.as_ref() == "groups_dirty") =>
            {
                self.routes.group_echo.withhold_voice(None);
                return;
            }
            Event::DisappearingModeChanged(change) => {
                if let Some(group) = group_jid(&change.from) {
                    let peer = self.routes.peer(&scope, &group.to_string());
                    self.routes.group_echo.withhold_voice(Some((scope, peer)));
                }
                return;
            }
            _ => (),
        }
        let Event::GroupUpdate(update) = &*event else {
            return;
        };
        let Some(group) = group_jid(&update.group_jid) else {
            return;
        };
        let peer = self.routes.peer(&scope, &group.to_string());
        self.routes.group_echo.invalidate(scope, peer);
        let at = update.timestamp.as_millis();
        let (at_ms, fact) = match &*update.action {
            GroupNotificationAction::Remove { participants, .. }
            | GroupNotificationAction::Add { participants, .. } => {
                // A canonical primary participant matching our exact live
                // account is sufficient evidence. Do not infer from aliases
                // carried in a different participant's payload.
                if at > 0
                    && (1..=1024).contains(&participants.len())
                    && participants
                        .iter()
                        .filter(|p| direct(&p.jid).is_some_and(|jid| local(&client, &jid)))
                        .take(2)
                        .count()
                        == 1
                {
                    self.membership.send_replace(Some(Membership {
                        scope,
                        peer,
                        at_ms: at,
                        joined: matches!(&*update.action, GroupNotificationAction::Add { .. }),
                    }));
                }
                return;
            }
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
        // Presentation only: no message receipt or permission is granted by
        // these optional facts. Pressure may leave last-observed values stale.
        let _ = self.updates.try_send(Observed {
            scope,
            change: GroupChange { peer, at_ms, fact },
        });
    }
}
