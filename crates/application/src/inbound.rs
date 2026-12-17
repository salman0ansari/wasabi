//! Application authority and commit proofs for capture of a bounded, ordinary
//! incoming direct-message subset. No provider call or ACK is made from here.

use std::{error::Error, fmt};

use wasabi_domain::{
    inbound::{DirectRoute, OriginalKey, ReceivedDirectText},
    outbox::DirectText,
};

use crate::session::{ReconnectTicket, SessionGate};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureError {
    /// Wrong link, retired reconnect epoch, invalid route or absent authority.
    StaleAuthority,
    /// The exact original key already has differing immutable data.
    Conflict,
    /// We have no proof of a successful durable commit. No ACK follows.
    Unavailable,
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::StaleAuthority => "incoming message is outside its authorized direct route",
            Self::Conflict => "incoming evidence conflicts with its saved original",
            Self::Unavailable => "incoming commit or snapshot is unavailable",
        })
    }
}

impl Error for CaptureError {}

pub type Result<T> = std::result::Result<T, CaptureError>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalMessageId(i64);

impl LocalMessageId {
    pub fn new(value: i64) -> Option<Self> {
        (value > 0).then_some(Self(value))
    }

    pub fn get(self) -> i64 {
        self.0
    }
}

impl fmt::Debug for LocalMessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalMessageId([redacted])")
    }
}

/// This type is constructed only after the exact session + route check.
pub struct EligibleText {
    route: DirectRoute,
    event: ReceivedDirectText,
}

impl EligibleText {
    pub fn route(&self) -> DirectRoute {
        self.route
    }

    pub fn event(&self) -> &ReceivedDirectText {
        &self.event
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Committed {
    Stored(LocalMessageId),
    Replay(LocalMessageId),
}

/// Neither a sender ID nor a general-purpose authorization. It can only be
/// matched back to the original callback the caller already holds.
#[derive(Debug)]
pub struct DurableCapture {
    key: OriginalKey,
    committed: Committed,
}

impl DurableCapture {
    pub fn matches(&self, key: OriginalKey) -> bool {
        self.key == key
    }

    pub fn committed(&self) -> Committed {
        self.committed
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ReceivedRow {
    pub id: LocalMessageId,
    pub created_ms: i64,
    pub body: DirectText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageCursor {
    route: DirectRoute,
    ceiling: LocalMessageId,
    created_ms: i64,
    before: LocalMessageId,
}

impl PageCursor {
    /// Intended for the storage implementation when returning a bounded page.
    /// No remote identity or raw protocol cursor is needed to open a page.
    pub fn new(
        route: DirectRoute,
        ceiling: LocalMessageId,
        created_ms: i64,
        before: LocalMessageId,
    ) -> Option<Self> {
        (created_ms > 0 && before <= ceiling).then_some(Self {
            route,
            ceiling,
            created_ms,
            before,
        })
    }

    pub fn ceiling(self) -> LocalMessageId {
        self.ceiling
    }

    pub fn before(self) -> (i64, LocalMessageId) {
        (self.created_ms, self.before)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ReceivedPage {
    /// Oldest to newest inside this bounded page.
    pub rows: Vec<ReceivedRow>,
    pub older: Option<PageCursor>,
}

pub struct CurrentWindow {
    route: DirectRoute,
    cursor: Option<PageCursor>,
    require_saved_route: bool,
}

impl CurrentWindow {
    pub fn route(&self) -> DirectRoute {
        self.route
    }

    pub fn cursor(&self) -> Option<PageCursor> {
        self.cursor
    }

    pub fn requires_saved_route(&self) -> bool {
        self.require_saved_route
    }
}

pub trait InboundStore {
    /// Return Stored/Replay only after the original row and local projection
    /// are committed durably or an identical earlier commit is verified.
    fn commit_exact(&mut self, text: EligibleText) -> Result<Committed>;

    fn read_current(&mut self, window: CurrentWindow) -> Result<ReceivedPage>;
}

/// Run synchronously on the authoritative account writer; no transaction may
/// cross an adapter await. The caller keeps the original callback until a
/// matching DurableCapture is returned. Any error means no success ACK.
pub fn capture(
    writer: &mut impl InboundStore,
    session: &SessionGate,
    epoch: &ReconnectTicket,
    held: DirectRoute,
    event: ReceivedDirectText,
) -> Result<DurableCapture> {
    let key = event.key();
    if !session.capture_allowed(epoch, held.scope()) || !held.matches_incoming(key) {
        return Err(CaptureError::StaleAuthority);
    }
    let committed = writer.commit_exact(EligibleText { route: held, event })?;
    Ok(DurableCapture { key, committed })
}

/// Current capture proof only. A separate vault-owned authorization will allow
/// offline reads later; this M0 path does not treat a store handle as a route
/// or unlock token, and is not a GPUI entry point.
pub fn read_current(
    reader: &mut impl InboundStore,
    session: &SessionGate,
    epoch: &ReconnectTicket,
    held: DirectRoute,
    cursor: Option<PageCursor>,
) -> Result<ReceivedPage> {
    if !session.capture_allowed(epoch, held.scope())
        || cursor.is_some_and(|cursor| cursor.route != held)
    {
        return Err(CaptureError::StaleAuthority);
    }
    reader.read_current(CurrentWindow {
        route: held,
        cursor,
        require_saved_route: false,
    })
}

// The desktop-thread use case supplies the exact current vaulted authority.
// Not a general-purpose public query or a way to discover a route.
pub(super) fn read_saved_local(
    reader: &mut impl InboundStore,
    held: DirectRoute,
    cursor: Option<PageCursor>,
) -> Result<ReceivedPage> {
    if cursor.is_some_and(|cursor| cursor.route != held) {
        return Err(CaptureError::StaleAuthority);
    }
    reader.read_current(CurrentWindow {
        route: held,
        cursor,
        require_saved_route: true,
    })
}
