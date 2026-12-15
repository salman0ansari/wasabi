//! Offline fixture contract for the exact upstream Rust client. The only
//! client operation here is registering a local event-bus observer on a
//! supplied client. This crate does not create or start a client, inject
//! credentials, open a socket, link an account, or persist upstream data.
#![forbid(unsafe_code)]

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
};

use whatsapp_rust::{
    Client,
    types::events::{BatchOrigin, Event, EventHandler, EventInterest, EventKind, Subscription},
};

#[cfg(feature = "link-intent-contract")]
pub mod link_intent;
mod plain;

pub const MAX_FIXTURE_EVENT_CAPACITY: usize = 256;
pub const MAX_FIXTURE_TEXT_BYTES: usize = 4_096;

const INTEREST: EventInterest = EventInterest::none()
    .with(EventKind::Messages)
    .with(EventKind::Connected)
    .with(EventKind::Disconnected);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionObservation {
    Connected,
    Disconnected,
}

#[derive(PartialEq, Eq)]
pub struct IncomingFixtureText {
    pub text: String,
}

impl fmt::Debug for IncomingFixtureText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IncomingFixtureText")
            .field("bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum FixtureEvent {
    Connection(ConnectionObservation),
    Text(IncomingFixtureText),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    UnobservedKind,
    UnsupportedBatch,
    NotOrdinaryInbound,
    NotPlainText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    Blank,
    TooLong,
    UnsafeControl,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FixtureProjection {
    Event(FixtureEvent),
    Skipped(Skip),
    Rejected(Rejection),
}

/// A deliberately partial projection of supplied typed event values, without
/// wire parsing, JIDs, IDs, or other addressing fields in its output.
/// It is an observation, not an authoritative state, replay filter, or
/// instruction to fetch anything from a service.
pub fn project_fixture_event(event: &Event) -> FixtureProjection {
    use FixtureProjection::{Event as Projected, Rejected, Skipped};
    match event {
        Event::Connected(_) => {
            Projected(FixtureEvent::Connection(ConnectionObservation::Connected))
        }
        Event::Disconnected(_) => Projected(FixtureEvent::Connection(
            ConnectionObservation::Disconnected,
        )),
        Event::Messages(batch) => {
            // Never walk unknown-size, captured, or backfill batches on the
            // client's synchronous dispatch path. "Live" here is a batch
            // shape, not a claim that replay is impossible.
            if batch.origin != BatchOrigin::Live || batch.hook_committed || batch.len() != 1 {
                return Skipped(Skip::UnsupportedBatch);
            }
            let Some(item) = batch.first() else {
                return Skipped(Skip::UnsupportedBatch);
            };
            let info = &item.info;
            let source = &info.source;
            // First slice intentionally accepts ordinary direct user text
            // only; group, status, business/media and recovery paths are
            // not silently turned into ordinary messages.
            if source.is_from_me
                || source.is_group
                || !(source.chat.is_pn() || source.chat.is_lid())
                || info.is_status_stanza
                || info.is_offline
                || info.unavailable_request_id.is_some()
                || info.device_sent_meta.is_some()
                || info.media_type.is_some()
                || info.bot_info.is_some()
                || info.verified_name.is_some()
                || info.edit != Default::default()
                || item.ephemeral_expiration.is_some()
                || item.comment_target.is_some()
                || item.edit_origin.is_some()
            {
                return Skipped(Skip::NotOrdinaryInbound);
            }
            let Some(text) = item.message.conversation.as_deref() else {
                return Skipped(Skip::NotPlainText);
            };
            if plain::has_other_payload(&item.message) {
                return Skipped(Skip::NotPlainText);
            }
            if let Err(reason) = validate(text) {
                return Rejected(reason);
            }
            Projected(FixtureEvent::Text(IncomingFixtureText {
                text: text.into(),
            }))
        }
        _ => Skipped(Skip::UnobservedKind),
    }
}

fn validate(text: &str) -> Result<(), Rejection> {
    if text.len() > MAX_FIXTURE_TEXT_BYTES {
        return Err(Rejection::TooLong);
    }
    if text.chars().any(|ch| {
        (ch.is_control() && !matches!(ch, '\t' | '\n'))
            || matches!(
                ch,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
    }) {
        return Err(Rejection::UnsafeControl);
    }
    if text.trim().is_empty() {
        return Err(Rejection::Blank);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCapacity;

impl fmt::Display for InvalidCapacity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "fixture event capacity must be 1..={MAX_FIXTURE_EVENT_CAPACITY}"
        )
    }
}
impl std::error::Error for InvalidCapacity {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventCounts {
    pub enqueued: u64,
    pub overflowed: u64,
    pub receiver_closed: u64,
    pub skipped: u64,
    pub rejected: u64,
}

#[derive(Default)]
struct Counts {
    enqueued: AtomicU64,
    overflowed: AtomicU64,
    receiver_closed: AtomicU64,
    skipped: AtomicU64,
    rejected: AtomicU64,
}

fn increment(count: &AtomicU64) {
    let _ = count.fetch_update(Relaxed, Relaxed, |value| value.checked_add(1));
}

struct Capture {
    sender: SyncSender<FixtureEvent>,
    counts: Arc<Counts>,
}

impl EventHandler for Capture {
    fn handle_event(&self, event: Arc<Event>) {
        match project_fixture_event(&event) {
            FixtureProjection::Event(event) => match self.sender.try_send(event) {
                Ok(()) => increment(&self.counts.enqueued),
                Err(TrySendError::Full(_)) => increment(&self.counts.overflowed),
                Err(TrySendError::Disconnected(_)) => increment(&self.counts.receiver_closed),
            },
            FixtureProjection::Skipped(_) => increment(&self.counts.skipped),
            FixtureProjection::Rejected(_) => increment(&self.counts.rejected),
        }
    }

    fn interest(&self) -> EventInterest {
        INTEREST
    }
}

/// Bounded, nonblocking observer of an explicitly supplied client. Dropping
/// the tap removes its local event registration and discards its queue. As
/// with the upstream bus, callbacks already in flight may finish concurrently.
#[must_use = "dropping the tap immediately unregisters its observer"]
pub struct FixtureEventTap {
    _registration: Subscription,
    receiver: Receiver<FixtureEvent>,
    counts: Arc<Counts>,
}

impl FixtureEventTap {
    /// Register on the real pinned Client's local bus; this does not invoke
    /// any client lifecycle, transport, storage, or messaging operations.
    pub fn attach(client: &Client, capacity: usize) -> Result<Self, InvalidCapacity> {
        Self::register(capacity, |interest, handler| {
            client.subscribe(interest, handler)
        })
    }

    fn register(
        capacity: usize,
        register: impl FnOnce(EventInterest, Arc<dyn EventHandler>) -> Subscription,
    ) -> Result<Self, InvalidCapacity> {
        if !(1..=MAX_FIXTURE_EVENT_CAPACITY).contains(&capacity) {
            return Err(InvalidCapacity);
        }
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let counts = Arc::new(Counts::default());
        let handler = Arc::new(Capture {
            sender,
            counts: Arc::clone(&counts),
        });
        let registration = register(INTEREST, handler);
        Ok(Self {
            _registration: registration,
            receiver,
            counts,
        })
    }

    pub fn try_recv(&self) -> Result<FixtureEvent, TryRecvError> {
        self.receiver.try_recv()
    }

    /// Relaxed counters are observational, not a transaction or ordering
    /// guarantee. Values saturate rather than wrap if a counter is exhausted.
    pub fn counts(&self) -> EventCounts {
        EventCounts {
            enqueued: self.counts.enqueued.load(Relaxed),
            overflowed: self.counts.overflowed.load(Relaxed),
            receiver_closed: self.counts.receiver_closed.load(Relaxed),
            skipped: self.counts.skipped.load(Relaxed),
            rejected: self.counts.rejected.load(Relaxed),
        }
    }
}

#[cfg(test)]
mod tests;
