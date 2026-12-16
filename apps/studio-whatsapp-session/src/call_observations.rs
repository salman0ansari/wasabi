//! Passive final outcomes from authenticated call-log syncd SET records.
//! Never subscribe to offers, terminates, or compressed call history.
use std::{
    sync::{Arc, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

use tokio::sync::{mpsc, watch};
use whatsapp_rust::{
    Jid,
    prelude::{Client, Event, EventHandler, EventInterest, EventKind, wa},
    types::events::CallLogSync,
};

use crate::{
    group_details::connected,
    relations::{local, message_id},
    text::{Routes, direct},
    wire::{CallObservation, CallOutcome, Scope},
};

#[derive(Clone, Copy)]
pub(crate) struct Ready {
    account: Scope,
    after_ms: i64,
}

impl Ready {
    pub(crate) fn current(account: Scope) -> Option<Self> {
        Some(Self {
            account,
            after_ms: wall_ms()?,
        })
    }
}

fn wall_ms() -> Option<i64> {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) ready: watch::Receiver<Option<Ready>>,
    pub(crate) updates: mpsc::Sender<CallObservation>,
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::CallLogSync])
    }

    fn handle_event(&self, event: Arc<Event>) {
        let Event::CallLogSync(call) = &*event else {
            return;
        };
        let Some(ready) = *self.ready.borrow() else {
            return;
        };
        let Some(client) = self.client.upgrade() else {
            return;
        };
        if connected(&client, &self.routes, ready.account)
            && let Some(observed) = project(&client, &self.routes, ready, call)
        {
            // Optional observations may be lost on pressure. Never change
            // transport acknowledgements or request any replay.
            let _ = self.updates.try_send(observed);
        }
    }
}

fn bare(address: &Jid) -> Option<Jid> {
    direct(address).filter(|id| id == address)
}

fn field(raw: &str) -> Option<Jid> {
    if raw.len() > 96 {
        return None;
    }
    bare(&raw.parse().ok()?)
}

fn project(
    client: &Client,
    routes: &Routes,
    ready: Ready,
    call: &CallLogSync,
) -> Option<CallObservation> {
    use wa::call_log_record::{CallResult, CallType};
    let record = &call.record;
    if call.from_full_sync
        || !message_id(&call.call_id)
        || record
            .call_id
            .as_deref()
            .is_some_and(|id| id != call.call_id.as_str())
        || record.call_type != Some(CallType::REGULAR)
        || record.group_jid.is_some()
        || record.is_call_link == Some(true)
        || record.call_link_token.is_some()
        || record.scheduled_call_id.is_some()
    {
        return None;
    }
    // Only the explicit call time (Unix seconds). The SDK mutation
    // timestamp can fall back to dispatch time; don't read it.
    let started_ms = record.start_time?.checked_mul(1_000)?;
    if started_ms <= ready.after_ms || started_ms > wall_ms()?.saturating_add(5_000) {
        return None;
    }
    let creator = bare(&call.call_creator_jid)?;
    if record
        .call_creator_jid
        .as_deref()
        .is_some_and(|raw| field(raw).as_ref() != Some(&creator))
    {
        return None;
    }
    let [first, second] = record.participants.as_slice() else {
        return None;
    };
    if first.guest_info.is_set() || second.guest_info.is_set() {
        return None;
    }
    let first = field(first.user_jid.as_deref()?)?;
    let second = field(second.user_jid.as_deref()?)?;
    let (own, remote) = match (local(client, &first), local(client, &second)) {
        (true, false) => (first, second),
        (false, true) => (second, first),
        _ => return None,
    };
    // Don't use the ambiguous isIncoming bit or infer a recipient from a
    // different event. Compare the exact typed creator with these two.
    let placed = creator == own;
    if placed != call.from_me || (!placed && creator != remote) {
        return None;
    }
    let outcome = match record.call_result? {
        CallResult::CONNECTED => CallOutcome::Connected,
        CallResult::MISSED if !placed => CallOutcome::Missed,
        CallResult::ACCEPTEDELSEWHERE if !placed => CallOutcome::AnsweredElsewhere,
        CallResult::REJECTED => CallOutcome::Rejected,
        CallResult::CANCELLED => CallOutcome::Cancelled,
        CallResult::FAILED => CallOutcome::Failed,
        _ => return None,
    };
    let peer = routes.peer(&ready.account, &remote.to_string());
    Some(CallObservation {
        account: ready.account,
        peer,
        key: routes.digest(
            b"live-direct-call-observation/v1",
            &[&ready.account, &peer, call.call_id.as_bytes()],
        ),
        started_ms,
        placed,
        outcome,
    })
}
