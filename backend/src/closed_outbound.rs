//! Exercise the real outbox only on three exact locally authored diagnostic
//! rows, in an app-owned synthetic Workspace. No transport, background runner,
//! retry, reconciliation or independent proof of a sink effect is provided.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    ConversationId, Delivery, Error, MessageId, Result, Store,
    closed_inbound::ClosedInboundRoute,
    delivery_driver::{FixtureStep, LEASE_MS, finish_closed_fixture},
};

// Advances only the verified synthetic row's virtual clock (not real time).
// The production composer keeps its original key and timestamp.
const TICK_AFTER_CREATE_MS: i64 = 60_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ClosedOutboundRoute(ClosedInboundRoute);

impl ClosedOutboundRoute {
    pub fn conversation(self) -> ConversationId {
        self.0.conversation()
    }
}

impl fmt::Debug for ClosedOutboundRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClosedOutboundRoute")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedOutboundSlot {
    Head,
    Follower,
    Independent,
}

impl ClosedOutboundSlot {
    pub const fn text(self) -> &'static str {
        match self {
            Self::Head => "Synthetic closed outbox head",
            Self::Follower => "Synthetic closed outbox follower",
            Self::Independent => "Synthetic closed outbox independent",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ClosedOutboundIntent {
    route: ClosedOutboundRoute,
    slot: ClosedOutboundSlot,
    row: Witness,
    quoted_head: Option<Witness>,
}

impl ClosedOutboundIntent {
    pub fn conversation(self) -> ConversationId {
        self.route.conversation()
    }

    pub fn message(self) -> MessageId {
        self.row.id
    }

    pub fn slot(self) -> ClosedOutboundSlot {
        self.slot
    }
}

impl fmt::Debug for ClosedOutboundIntent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClosedOutboundIntent")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedOutboundState {
    Queued,
    Leased,
    Uncertain,
    /// Persisted local confirmation in this fixture, not delivery or proof
    /// of any effect independently stored by the in-memory fixture sink.
    FixtureAccepted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClosedOutboundSnapshot {
    pub message: MessageId,
    pub state: ClosedOutboundState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedOutboundApply {
    /// The exact quoted Head is Uncertain, and the global selector cannot
    /// choose this Follower. Never consumes another chat's eligible row.
    Blocked,
    Applied(ClosedOutboundSnapshot),
    /// Already Uncertain or confirmed; no new attempt was made.
    AlreadyRecorded(ClosedOutboundSnapshot),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Witness {
    id: MessageId,
    created_ms: i64,
    request_key: [u8; 24],
    draft_revision: i64,
    quote: Option<MessageId>,
}

impl Witness {
    fn tick(self) -> Result<(i64, i64)> {
        let now = self
            .created_ms
            .checked_add(TICK_AFTER_CREATE_MS)
            .filter(|_| self.created_ms >= 0)
            .ok_or(Error::Invalid("closed outbox fixture time"))?;
        let deadline = now
            .checked_add(LEASE_MS)
            .ok_or(Error::Invalid("closed outbox fixture deadline"))?;
        Ok((now, deadline))
    }
}

struct ReadRow {
    witness: Witness,
    state: ClosedOutboundState,
}

impl ReadRow {
    fn snapshot(&self) -> ClosedOutboundSnapshot {
        ClosedOutboundSnapshot {
            message: self.witness.id,
            state: self.state,
        }
    }
}

struct CheckedRows {
    row: ReadRow,
    head: Option<ReadRow>,
}

impl CheckedRows {
    fn matches(&self, intent: ClosedOutboundIntent) -> bool {
        self.row.witness == intent.row
            && self.head.as_ref().map(|head| head.witness) == intent.quoted_head
    }
}

pub(crate) fn validate_chat(conversation: ConversationId) -> Result<()> {
    if conversation <= 0 {
        return Err(Error::Invalid("closed outbound chat"));
    }
    Ok(())
}

pub(crate) fn validate_message(message: MessageId) -> Result<()> {
    if message <= 0 {
        return Err(Error::Invalid("closed outbound message"));
    }
    Ok(())
}

fn native_key(key: &[u8]) -> Option<[u8; 24]> {
    if key.len() != 49 || key[32] != b':' {
        return None;
    }
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        }
    }
    let mut packed = [0; 24];
    let mut digits = key[..32].iter().chain(&key[33..]).copied();
    for byte in &mut packed {
        *byte = (hex(digits.next()?)? << 4) | hex(digits.next()?)?;
    }
    if packed[16..].iter().all(|&b| b == 0) {
        return None;
    }
    Some(packed)
}

// Indexed exact-row lookup; exact compiled body equality is checked inside
// SQLite. Only the bounded native key and structural fields are projected.
const SLOT_SQL: &str = "SELECT m.created_ms,m.reply_message_id,
        CASE WHEN typeof(m.request_key)='text'
                  AND length(CAST(m.request_key AS BLOB))=49 THEN m.request_key END,
        e.draft_revision,o.phase,o.attempt,o.ready_ms,o.leased_ms,o.deadline_ms
    FROM messages m
    JOIN draft_enqueues e ON e.message_id=m.id AND e.conversation_id=m.conversation_id
    JOIN outbox o ON o.message_id=m.id
    WHERE m.id=?1 AND m.conversation_id=?2
      AND typeof(m.body)='text' AND m.body=?3 COLLATE BINARY
      AND o.canceled_local_ms IS NULL
      AND EXISTS (
          SELECT 1 FROM conversation_drafts d
          WHERE d.conversation_id=m.conversation_id
            AND typeof(d.revision)='integer' AND d.revision>e.draft_revision)
      AND NOT EXISTS (SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
      AND NOT EXISTS (SELECT 1 FROM message_images a WHERE a.message_id=m.id)
      AND NOT EXISTS (SELECT 1 FROM forward_text_enqueues f WHERE f.message_id=m.id)
      AND NOT EXISTS (SELECT 1 FROM message_text_edits t WHERE t.message_id=m.id)";

fn read_slot(
    conn: &Connection,
    route: ClosedOutboundRoute,
    slot: ClosedOutboundSlot,
    message: MessageId,
) -> Result<ReadRow> {
    let (created_ms, quote, key, draft_revision, phase, attempt, ready, leased, deadline) = conn
        .query_row(
            SLOT_SQL,
            params![message, route.conversation(), slot.text()],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<MessageId>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                ))
            },
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    if draft_revision <= 0
        || match slot {
            ClosedOutboundSlot::Follower => quote.is_none_or(|head| head <= 0 || head >= message),
            ClosedOutboundSlot::Head | ClosedOutboundSlot::Independent => quote.is_some(),
        }
    {
        return Err(Error::Conflict);
    }
    let witness = Witness {
        id: message,
        created_ms,
        request_key: key
            .as_deref()
            .and_then(|key| native_key(key.as_bytes()))
            .ok_or(Error::Conflict)?,
        draft_revision,
        quote,
    };
    let (tick, lease_end) = witness.tick()?;
    let state = match (phase, attempt, leased, deadline) {
        (0, 0, None, None) if ready == created_ms => ClosedOutboundState::Queued,
        (1, 1, Some(start), Some(end))
            if ready == created_ms
                && start == tick
                && end == lease_end
                && slot != ClosedOutboundSlot::Follower =>
        {
            ClosedOutboundState::Leased
        }
        (3, 1, None, None)
            if (ready == tick || ready == created_ms) && slot != ClosedOutboundSlot::Follower =>
        {
            // Expiration leaves initial ready time unchanged. Even with no
            // acknowledged outcome it is never permission to retry.
            ClosedOutboundState::Uncertain
        }
        (4, 1, None, None) if ready == tick && slot == ClosedOutboundSlot::Independent => {
            ClosedOutboundState::FixtureAccepted
        }
        _ => return Err(Error::Conflict),
    };
    Ok(ReadRow { witness, state })
}

fn checked_rows(
    conn: &Connection,
    route: ClosedOutboundRoute,
    slot: ClosedOutboundSlot,
    message: MessageId,
) -> Result<CheckedRows> {
    route.0.verify_origin(conn)?;
    let row = read_slot(conn, route, slot, message)?;
    let head = if let Some(id) = row.witness.quote {
        let head = read_slot(conn, route, ClosedOutboundSlot::Head, id)?;
        if head.witness.draft_revision >= row.witness.draft_revision {
            return Err(Error::Conflict);
        }
        Some(head)
    } else {
        None
    };
    Ok(CheckedRows { row, head })
}

impl Store {
    /// Only the app's explicit scratch diagnostic may drive this route.
    /// This additionally binds an actual explicit Direct to the backend's
    /// local profile and held physical directory; no external address exists.
    pub fn closed_outbound_route(
        &self,
        conversation: ConversationId,
    ) -> Result<ClosedOutboundRoute> {
        validate_chat(conversation)?;
        self.closed_inbound_route(conversation)
            .map(ClosedOutboundRoute)
    }

    /// Attest one already-authored, ordinary composer row without writing.
    pub fn closed_outbound_row(
        &self,
        route: ClosedOutboundRoute,
        slot: ClosedOutboundSlot,
        message: MessageId,
    ) -> Result<ClosedOutboundIntent> {
        validate_message(message)?;
        self.verify_closed_owner(route.0)?;
        let tx = self.conn.unchecked_transaction()?;
        let rows = checked_rows(&tx, route, slot, message)?;
        tx.commit()?;
        Ok(ClosedOutboundIntent {
            route,
            slot,
            row: rows.row.witness,
            quoted_head: rows.head.map(|head| head.witness),
        })
    }

    pub fn closed_outbound_status(
        &self,
        intent: ClosedOutboundIntent,
    ) -> Result<ClosedOutboundSnapshot> {
        self.verify_closed_owner(intent.route.0)?;
        let tx = self.conn.unchecked_transaction()?;
        let rows = checked_rows(&tx, intent.route, intent.slot, intent.message())?;
        if !rows.matches(intent) {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        Ok(rows.row.snapshot())
    }

    /// Scoped exercise of the production eligibility/claim and exact-token
    /// finish. Unknown or lost results never cause another attempt.
    pub fn apply_closed_outbound(
        &mut self,
        intent: ClosedOutboundIntent,
    ) -> Result<ClosedOutboundApply> {
        self.verify_closed_owner(intent.route.0)?;
        let (tick, _) = intent.row.tick()?;
        let mut no_claim = None;
        let claim = self.claim_next_checked(tick, LEASE_MS, |conn, expired, candidate| {
            let rows = checked_rows(conn, intent.route, intent.slot, intent.message())?;
            // This closed diagnostic has no authority to sweep a different
            // outstanding lease, even when its own row won. Roll everything
            // back if the real selector's preliminary expiry changed rows.
            if !rows.matches(intent) || expired != 0 {
                return Err(Error::Conflict);
            }

            if intent.slot == ClosedOutboundSlot::Follower {
                if rows
                    .head
                    .is_some_and(|head| head.state == ClosedOutboundState::Uncertain)
                    && candidate != Some(intent.message())
                {
                    no_claim = Some(ClosedOutboundApply::Blocked);
                    return Ok(false);
                }
                return Err(Error::Conflict);
            }

            match rows.row.state {
                ClosedOutboundState::Queued if candidate == Some(intent.message()) => Ok(true),
                ClosedOutboundState::Queued => Err(Error::Conflict),
                ClosedOutboundState::Leased => Err(Error::StaleLease),
                ClosedOutboundState::Uncertain | ClosedOutboundState::FixtureAccepted => {
                    no_claim = Some(ClosedOutboundApply::AlreadyRecorded(rows.row.snapshot()));
                    Ok(false)
                }
            }
        })?;
        let Some(claim) = claim else {
            return no_claim.ok_or(Error::Conflict);
        };
        let token = claim.token;
        drop(claim);
        let step = match intent.slot {
            ClosedOutboundSlot::Head => FixtureStep::Unknown,
            ClosedOutboundSlot::Independent => FixtureStep::Accept,
            ClosedOutboundSlot::Follower => return Err(Error::Conflict),
        };
        let expected = match finish_closed_fixture(self, token, step, tick)? {
            Delivery::Uncertain => ClosedOutboundState::Uncertain,
            Delivery::Confirmed => ClosedOutboundState::FixtureAccepted,
            _ => return Err(Error::Conflict),
        };
        let observed = self.closed_outbound_status(intent)?;
        if observed.state != expected {
            return Err(Error::Conflict);
        }
        Ok(ClosedOutboundApply::Applied(observed))
    }
}

#[cfg(test)]
mod tests;
