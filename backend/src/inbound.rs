//! Durable, strictly ordered inbound text ingestion. Each opaque stream is
//! scoped to one local profile and may span conversations. The backend does
//! not consume vendor wire types or invent a resolution for absent quotes.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::{ConversationId, Error, MessageId, Result, Store, validate_time};

/// A normalized inbound text effect. Sequence starts at 1 independently for
/// each stream; event_key is a stable ID independent of sequence. Both keys
/// are opaque and case-sensitive. created_ms is part of the replay identity.
#[derive(Clone, Copy)]
pub struct InboundText<'a> {
    pub stream_key: &'a str,
    pub sequence: i64,
    pub event_key: &'a str,
    pub conversation: ConversationId,
    pub text: &'a str,
    pub reply_to: Option<MessageId>,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundReceipt {
    Applied(MessageId),
    Replayed(MessageId),
}

fn validate_key(key: &str, label: &'static str) -> Result<()> {
    // Same compact lexical family as outbound request keys, with no '/'.
    if key.is_empty()
        || key.len() > 96
        || !key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-:".contains(&c))
    {
        return Err(Error::Invalid(label));
    }
    Ok(())
}

impl Store {
    /// Highest committed sequence, or zero for a stream not yet seen.
    pub fn inbound_cursor(&self, stream_key: &str) -> Result<i64> {
        validate_key(stream_key, "inbound stream key")?;
        read_cursor(&self.conn, stream_key)
    }

    /// Insert the message, receipt, and cursor in one transaction. A retry
    /// after an unknown commit result can safely resubmit the exact event.
    /// Gaps and unresolved quotes are explicitly refused, not buffered.
    pub fn ingest_text(&mut self, cmd: InboundText<'_>) -> Result<InboundReceipt> {
        validate_key(cmd.stream_key, "inbound stream key")?;
        validate_key(cmd.event_key, "inbound event key")?;
        validate_payload(cmd)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = append_in_transaction(&tx, cmd)?;
        tx.commit()?;
        Ok(result)
    }
}

fn validate_payload(cmd: InboundText<'_>) -> Result<()> {
    if cmd.sequence <= 0 {
        return Err(Error::Invalid("inbound sequence"));
    }
    if cmd.conversation <= 0 || cmd.reply_to.is_some_and(|id| id <= 0) {
        return Err(Error::Invalid("conversation or quote"));
    }
    if cmd.text.trim().is_empty() || cmd.text.len() > 16_384 || cmd.text.contains('\0') {
        return Err(Error::Invalid("message text"));
    }
    validate_time(cmd.created_ms)
}

pub(crate) enum InboundSlot {
    Missing { cursor: i64 },
    Stored(MessageId),
}

/// Read the authoritative exact slot and sequence before any insertion.
/// Both callers supply a snapshot; only the legacy public entry accepts
/// lexical string keys, and it validates both before reaching this seam.
pub(crate) fn inspect_slot(
    conn: &Connection,
    cmd: InboundText<'_>,
    cursor: i64,
) -> Result<InboundSlot> {
    let receipt = conn
        .query_row(
            "SELECT e.event_key, m.id, m.conversation_id, m.body, m.reply_message_id, m.created_ms
             FROM inbound_events e JOIN messages m ON m.id=e.message_id
             WHERE e.stream_key=?1 AND e.sequence=?2",
            params![cmd.stream_key, cmd.sequence],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, MessageId>(1)?,
                    row.get::<_, ConversationId>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<MessageId>>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()?;
    if let Some((event_key, id, conversation, body, reply_to, created_ms)) = receipt {
        if cmd.sequence > cursor {
            return Err(Error::InboundLedger);
        }
        if event_key != cmd.event_key
            || conversation != cmd.conversation
            || body != cmd.text
            || reply_to != cmd.reply_to
            || created_ms != cmd.created_ms
        {
            return Err(Error::Conflict);
        }
        return Ok(InboundSlot::Stored(id));
    }

    if cmd.sequence <= cursor {
        // The cursor must never outrun its own committed receipts.
        return Err(Error::InboundLedger);
    }
    let key_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM inbound_events WHERE stream_key=?1 AND event_key=?2)",
        params![cmd.stream_key, cmd.event_key],
        |row| row.get(0),
    )?;
    if key_exists {
        return Err(Error::Conflict);
    }
    let expected = cursor.checked_add(1).ok_or(Error::InboundLedger)?;
    if cmd.sequence != expected {
        return Err(Error::InboundGap {
            expected,
            found: cmd.sequence,
        });
    }
    Ok(InboundSlot::Missing { cursor })
}

/// Caller owns an IMMEDIATE transaction and has already validated scope
/// and command input. The old raw entry and the closed fixed input commit
/// the same atomic message/FTS/receipt/cursor core.
pub(crate) fn append_in_transaction(
    tx: &Transaction<'_>,
    cmd: InboundText<'_>,
) -> Result<InboundReceipt> {
    append_with_kind(tx, cmd, InboundKind::Text)
}

/// Only linked media may omit the text index. The fixed storage marker is
/// never projected as a caption or indexed as message content.
#[cfg(target_os = "linux")]
pub(crate) fn append_metadata_in_transaction(
    tx: &Transaction<'_>,
    cmd: InboundText<'_>,
    has_caption: bool,
) -> Result<InboundReceipt> {
    append_with_kind(tx, cmd, InboundKind::Attachment(has_caption))
}

#[cfg(target_os = "linux")]
pub(crate) fn append_poll_in_transaction(
    tx: &Transaction<'_>,
    cmd: InboundText<'_>,
) -> Result<InboundReceipt> {
    append_with_kind(tx, cmd, InboundKind::Poll)
}

#[cfg(target_os = "linux")]
pub(crate) fn append_location_in_transaction(
    tx: &Transaction<'_>,
    cmd: InboundText<'_>,
) -> Result<InboundReceipt> {
    append_with_kind(tx, cmd, InboundKind::Location)
}

#[derive(Clone, Copy)]
enum InboundKind {
    Text,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Attachment(bool),
    #[cfg(target_os = "linux")]
    Poll,
    #[cfg(target_os = "linux")]
    Location,
}

fn append_with_kind(
    tx: &Transaction<'_>,
    cmd: InboundText<'_>,
    kind: InboundKind,
) -> Result<InboundReceipt> {
    let cursor = match inspect_slot(tx, cmd, read_cursor(tx, cmd.stream_key)?)? {
        InboundSlot::Stored(message) => return Ok(InboundReceipt::Replayed(message)),
        InboundSlot::Missing { cursor } => cursor,
    };
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversations WHERE id=?1)
                 AND (?2 IS NULL OR EXISTS(
                    SELECT 1 FROM messages WHERE conversation_id=?1 AND id=?2))",
        params![cmd.conversation, cmd.reply_to],
        |row| row.get(0),
    )?;
    if !valid {
        return Err(Error::MissingReference);
    }

    // This internal request key uses a reserved '/' character which no
    // valid outbound caller can store. The last slash separates the
    // decimal sequence. Legacy stream keys have no slash; only the internal
    // fixed closed-fixture namespace uses a slash-prefixed stream key.
    let mut request_key = format!("/inbound/{}/{}", cmd.stream_key, cmd.sequence);
    match kind {
        InboundKind::Text => (),
        InboundKind::Attachment(_) => request_key.push_str("/attachment"),
        #[cfg(target_os = "linux")]
        InboundKind::Poll => request_key.push_str("/poll"),
        #[cfg(target_os = "linux")]
        InboundKind::Location => request_key.push_str("/location"),
    }
    tx.execute(
        "INSERT INTO messages(conversation_id,request_key,body,reply_message_id,created_ms)
             VALUES (?1,?2,?3,?4,?5)",
        params![
            cmd.conversation,
            request_key,
            cmd.text,
            cmd.reply_to,
            cmd.created_ms
        ],
    )?;
    let message = tx.last_insert_rowid();
    if matches!(kind, InboundKind::Text | InboundKind::Attachment(true)) {
        crate::search::index_text(tx, message, cmd.conversation, cmd.text)?;
    }
    tx.execute(
        "INSERT INTO inbound_streams (stream_key,last_sequence) VALUES (?1,0)
             ON CONFLICT(stream_key) DO NOTHING",
        [cmd.stream_key],
    )?;
    tx.execute(
            "INSERT INTO inbound_events (stream_key,sequence,event_key,message_id) VALUES (?1,?2,?3,?4)",
            params![cmd.stream_key, cmd.sequence, cmd.event_key, message],
        )?;
    let changed = tx.execute(
        "UPDATE inbound_streams SET last_sequence=?3 WHERE stream_key=?1 AND last_sequence=?2",
        params![cmd.stream_key, cursor, cmd.sequence],
    )?;
    if changed != 1 {
        return Err(Error::InboundLedger);
    }
    Ok(InboundReceipt::Applied(message))
}

pub(crate) fn read_cursor(conn: &rusqlite::Connection, stream_key: &str) -> Result<i64> {
    let last = conn
        .query_row(
            "SELECT last_sequence FROM inbound_streams WHERE stream_key=?1",
            [stream_key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(last.unwrap_or(0))
}

#[cfg(test)]
mod tests;
