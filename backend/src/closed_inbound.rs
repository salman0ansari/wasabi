//! Closed, local synthetic inbound: two fixed text records only. This is a
//! diagnostic bridge into the same Store, not a message receiver or provider
//! client. No caller-supplied event identity, address, text or credential.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::{
    ConversationId, Error, InboundReceipt, InboundText, MessageId, Result, Store,
    inbound::{InboundSlot, append_in_transaction, inspect_slot, read_cursor},
    local_chat_names,
    local_message_info::{LocalMessageContent, LocalMessageState, read_info},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ClosedInboundRoute {
    profile: [u8; 16],
    directory: (u64, u64),
    conversation: ConversationId,
    origin: [u8; 16],
}

impl ClosedInboundRoute {
    pub fn conversation(self) -> ConversationId {
        self.conversation
    }

    pub(crate) fn verify_origin(self, conn: &Connection) -> Result<()> {
        origin(conn, self.profile, self.conversation, Some(self.origin)).map(|_| ())
    }

    fn stream(self) -> String {
        // Legacy public inbound keys reject '/'. A fixed-width immutable
        // local Direct origin identifies this route within its own profile.
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut key = String::from("/closed-fixture/v1/");
        for byte in self.origin {
            key.push(char::from(HEX[usize::from(byte >> 4)]));
            key.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        key
    }
}

impl fmt::Debug for ClosedInboundRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClosedInboundRoute").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedFixtureStep {
    First,
    Second,
}

impl ClosedFixtureStep {
    pub const fn text(self) -> &'static str {
        match self {
            Self::First => "Synthetic closed intake one",
            Self::Second => "Synthetic closed intake two",
        }
    }

    pub const fn sequence(self) -> i64 {
        match self {
            Self::First => 1,
            Self::Second => 2,
        }
    }

    fn input(self, route: ClosedInboundRoute, stream: &str) -> InboundText<'_> {
        let (key, created_ms) = match self {
            Self::First => ("closed-fixture-v1-first", 1_700_000_000_000),
            Self::Second => ("closed-fixture-v1-second", 1_699_999_999_000),
        };
        InboundText {
            stream_key: stream,
            sequence: self.sequence(),
            event_key: key,
            conversation: route.conversation,
            text: self.text(),
            reply_to: None,
            created_ms,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedInboundReceipt {
    /// Only the exact next synthetic step may be definitely absent.
    Missing,
    Stored(MessageId),
}

pub(crate) fn validate_chat(conversation: ConversationId) -> Result<()> {
    if conversation <= 0 {
        return Err(Error::Invalid("closed inbound chat"));
    }
    Ok(())
}

const ORIGIN_SQL: &str = "SELECT CASE WHEN typeof(l.request_key)='blob'
             AND length(l.request_key)=16 AND l.request_key<>zeroblob(16) THEN l.request_key END
    FROM local_chat_creations l
    JOIN conversations c ON c.id=l.conversation_id
    LEFT JOIN fixture_groups g ON g.conversation_id=c.id
    WHERE c.id=?1 AND g.conversation_id IS NULL";

fn origin(
    conn: &Connection,
    profile: [u8; 16],
    conversation: ConversationId,
    expected: Option<[u8; 16]>,
) -> Result<[u8; 16]> {
    let stored: Option<Option<[u8; 16]>> = conn
        .query_row(ORIGIN_SQL, [conversation], |row| row.get(0))
        .optional()?;
    let stored = stored.flatten().ok_or(Error::MissingReference)?;
    if expected.is_some_and(|id| id != stored) {
        return Err(Error::MissingReference);
    }
    // Only after the typed origin matches do we validate any of its current
    // title metadata. An ordinary rename keeps the immutable origin.
    local_chat_names::read_name(conn, profile, conversation)?.ok_or(Error::MissingReference)?;
    Ok(stored)
}

struct Ledger {
    cursor: i64,
    slots: [Option<MessageId>; 2],
}

impl Ledger {
    fn receipt(&self, step: ClosedFixtureStep) -> Result<ClosedInboundReceipt> {
        let sequence = step.sequence();
        if let Some(id) = self.slots[(sequence - 1) as usize] {
            return Ok(ClosedInboundReceipt::Stored(id));
        }
        let expected = self.cursor + 1;
        if sequence != expected {
            return Err(Error::InboundGap {
                expected,
                found: sequence,
            });
        }
        Ok(ClosedInboundReceipt::Missing)
    }
}

fn ledger(conn: &Connection, route: ClosedInboundRoute, stream: &str) -> Result<Ledger> {
    let cursor = read_cursor(conn, stream)?;
    if !(0..=2).contains(&cursor)
        || conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM inbound_events WHERE stream_key=?1 AND sequence>2)",
            [stream],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(Error::InboundLedger);
    }

    let mut slots = [None; 2];
    // Both steps are known forever. Detect a contradictory prior receipt,
    // detached row or alien live state instead of manufacturing a Missing.
    for (index, step) in [ClosedFixtureStep::First, ClosedFixtureStep::Second]
        .into_iter()
        .enumerate()
    {
        match inspect_slot(conn, step.input(route, stream), cursor) {
            Ok(InboundSlot::Stored(id)) => {
                let info =
                    read_info(conn, route.conversation, id).map_err(|error| match error {
                        Error::MissingReference => Error::InboundLedger,
                        other => other,
                    })?;
                if info.state != LocalMessageState::IncomingSaved
                    || info.content != LocalMessageContent::Text
                    || info.has_quote
                {
                    return Err(Error::InboundLedger);
                }
                slots[index] = Some(id);
            }
            Ok(InboundSlot::Missing { .. }) => (),
            Err(Error::InboundGap { .. }) if step.sequence() > cursor + 1 => (),
            Err(error) => return Err(error),
        }
    }
    if let [Some(first), Some(second)] = slots
        && first >= second
    {
        return Err(Error::InboundLedger);
    }
    Ok(Ledger { cursor, slots })
}

impl Store {
    fn closed_inbound_directory(&self) -> Result<(u64, u64)> {
        self.attachment_profile
            .as_ref()
            .map(crate::attachments::AttachmentProfile::identity)
            .ok_or(Error::MissingReference)
    }

    pub(crate) fn verify_closed_owner(&self, route: ClosedInboundRoute) -> Result<()> {
        if route.profile != self.profile || route.directory != self.closed_inbound_directory()? {
            return Err(Error::MissingReference);
        }
        Ok(())
    }

    /// The UI must hold its own private Workspace authority. This route
    /// additionally binds the exact saved Direct, database and held directory;
    /// a same numeric conversation elsewhere never authorizes this diagnostic.
    pub fn closed_inbound_route(&self, conversation: ConversationId) -> Result<ClosedInboundRoute> {
        validate_chat(conversation)?;
        let directory = self.closed_inbound_directory()?;
        let tx = self.conn.unchecked_transaction()?;
        let origin = origin(&tx, self.profile, conversation, None)?;
        tx.commit()?;
        Ok(ClosedInboundRoute {
            profile: self.profile,
            directory,
            conversation,
            origin,
        })
    }

    pub fn apply_closed_inbound(
        &mut self,
        route: ClosedInboundRoute,
        step: ClosedFixtureStep,
    ) -> Result<InboundReceipt> {
        self.verify_closed_owner(route)?;
        let stream = route.stream();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        origin(&tx, route.profile, route.conversation, Some(route.origin))?;
        let result = match ledger(&tx, route, &stream)?.receipt(step)? {
            ClosedInboundReceipt::Stored(id) => InboundReceipt::Replayed(id),
            ClosedInboundReceipt::Missing => {
                append_in_transaction(&tx, step.input(route, &stream))?
            }
        };
        tx.commit()?;
        Ok(result)
    }

    /// No receipt query can append or advance a cursor. Readback of an
    /// ineligible or contradictory step never looks like a retryable absence.
    pub fn closed_inbound_receipt(
        &self,
        route: ClosedInboundRoute,
        step: ClosedFixtureStep,
    ) -> Result<ClosedInboundReceipt> {
        self.verify_closed_owner(route)?;
        let stream = route.stream();
        let tx = self.conn.unchecked_transaction()?;
        origin(&tx, route.profile, route.conversation, Some(route.origin))?;
        let found = ledger(&tx, route, &stream)?.receipt(step)?;
        tx.commit()?;
        Ok(found)
    }

    pub fn closed_inbound_cursor(&self, route: ClosedInboundRoute) -> Result<i64> {
        self.verify_closed_owner(route)?;
        let stream = route.stream();
        let tx = self.conn.unchecked_transaction()?;
        origin(&tx, route.profile, route.conversation, Some(route.origin))?;
        let cursor = ledger(&tx, route, &stream)?.cursor;
        tx.commit()?;
        Ok(cursor)
    }
}

#[cfg(test)]
mod tests;
