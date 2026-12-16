//! Own setting_pushName observations only. Never use the device's cached
//! push name (which may be locally supplied) or other people's push names.
use std::{
    sync::{Arc, Weak, atomic::Ordering::SeqCst},
    time::Duration,
};
use tokio::sync::watch;
use whatsapp_rust::prelude::{Client, Event, EventHandler, EventInterest, EventKind};

use crate::{
    APPROVED, DialGate, LINKED, REAUTH, RESUME,
    group_details::connected,
    protocol_store::WorkerStore,
    text::Routes,
    wire::{
        DisplayNameAccess, DisplayNameOutcome, DisplayNameSnapshot, DisplayNameTicket, Scope,
        valid_display_name,
    },
};

#[derive(Default)]
pub(crate) struct Observation {
    serial: u64,
    account: Option<Scope>,
    name: Option<String>,
}

impl Observation {
    fn allows(&self, account: Scope) -> bool {
        self.serial != u64::MAX && self.account.is_none_or(|owner| owner == account)
    }
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) gate: Arc<DialGate>,
    pub(crate) latest: watch::Sender<Observation>,
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::SelfPushNameUpdated])
    }

    fn handle_event(&self, event: Arc<Event>) {
        let Event::SelfPushNameUpdated(event) = &*event else {
            return;
        };
        if !event.from_server
            || !matches!(
                self.gate.0.load(SeqCst),
                APPROVED | REAUTH | RESUME | LINKED
            )
        {
            return;
        }
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let Some(account) = self.routes.account_scope(&client) else {
            return;
        };
        if !connected(&client, &self.routes, account) {
            return;
        }
        self.latest.send_modify(|current| {
            // Same-session startup observations can precede LINKED. They only
            // cross the wire after normal link/physical store/account checks.
            // An invalid new name invalidates an older review, rather than
            // forwarding raw controls or continuing to report an older name.
            if current.allows(account) {
                current.serial = current.serial.saturating_add(1);
                current.account = Some(account);
                current.name = valid_display_name(&event.new_name).then(|| event.new_name.clone());
            } else {
                current.serial = u64::MAX;
                current.name = None;
            }
        });
    }
}

fn item(routes: &Routes, scope: Scope) -> Scope {
    routes.digest(b"own-display-name-in-flight/v1", &[&scope])
}

pub(crate) struct Offer {
    pub(crate) ticket: DisplayNameTicket,
    access: DisplayNameAccess,
    serial: u64,
}

pub(crate) fn review(
    routes: &Routes,
    store: Option<&WorkerStore>,
    ticket: DisplayNameTicket,
    observations: &watch::Receiver<Observation>,
) -> (DisplayNameOutcome, Option<Offer>) {
    let item = item(routes, ticket.scope);
    let pending = store.and_then(|store| store.display_name_pending(item).ok());
    let snapshot = observations.borrow();
    if !snapshot.allows(ticket.scope) {
        return (DisplayNameOutcome::NotStarted, None);
    }
    let access = match pending {
        Some(false) => DisplayNameAccess::issue(),
        Some(true) => DisplayNameAccess::Pending,
        None => DisplayNameAccess::Unavailable,
    };
    (
        DisplayNameOutcome::Reviewed(DisplayNameSnapshot {
            name: snapshot.name.clone(),
            access,
        }),
        access.remaining().map(|_| Offer {
            ticket,
            serial: snapshot.serial,
            access,
        }),
    )
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    store: Arc<WorkerStore>,
    reviewed: Offer,
    name: String,
    mut observations: watch::Receiver<Observation>,
) -> DisplayNameOutcome {
    use DisplayNameOutcome::{NotStarted, Observed, Stale, Unknown};
    let scope = reviewed.ticket.scope;
    let current = |snapshot: &Observation| {
        reviewed.access.remaining().is_some()
            && snapshot.allows(scope)
            && snapshot.serial == reviewed.serial
            && snapshot.name.as_deref() != Some(name.as_str())
    };
    if !valid_display_name(&name) || !connected(&client, &routes, scope) {
        return NotStarted;
    }
    if !current(&observations.borrow()) {
        return Stale;
    }
    let item = item(&routes, scope);
    match store.display_name_pending(item) {
        Ok(false) => (),
        Ok(true) => return Unknown,
        Err(_) => return NotStarted,
    }
    let Ok(fence) = store.reserve_display_name(scope, item) else {
        return NotStarted;
    };
    if !connected(&client, &routes, scope) || !current(&observations.borrow()) {
        return if fence.release().is_ok() {
            Stale
        } else {
            Unknown
        };
    }

    let operation = async {
        // The public name-only app-state operation doesn't announce presence
        // or set the SDK's cached device name optimistically. Its Ok means a
        // request result, not that the proposed name was observed. The SDK
        // can handle an explicit app-state version conflict internally.
        client.profile().sync_push_name(&name).await.ok()?;
        loop {
            if !connected(&client, &routes, scope) {
                return None;
            }
            {
                let snapshot = observations.borrow_and_update();
                if !snapshot.allows(scope) {
                    return None;
                }
                if snapshot.serial > reviewed.serial
                    && snapshot.account == Some(scope)
                    && snapshot.name.as_deref() == Some(name.as_str())
                {
                    return snapshot.name.clone().map(|name| (snapshot.serial, name));
                }
            }
            observations.changed().await.ok()?;
        }
    };
    let Ok(Some((serial, name))) = tokio::time::timeout(Duration::from_secs(25), operation).await
    else {
        // A missing/uncertain echo, interrupted worker, or ambiguous RPC must
        // not authorize another setting write, even after reconnect.
        return Unknown;
    };
    let still_observed = {
        let snapshot = observations.borrow();
        snapshot.serial == serial && snapshot.account == Some(scope)
    };
    if still_observed && connected(&client, &routes, scope) && fence.release().is_ok() {
        Observed(name)
    } else {
        Unknown
    }
}
