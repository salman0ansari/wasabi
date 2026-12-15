//! One saved local message's metadata, not transport activity or receipts.
//! No body, quote contents, identity keys, raw fingerprints or cache access.

use rusqlite::{OptionalExtension, params};

use crate::{ConversationId, Error, MessageId, Result, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalMessageState {
    IncomingSaved,
    OutgoingQueuedBeforeFirstClaim,
    OutgoingCanceledLocally,
    /// All other outgoing records, including any previously claimed row.
    /// Neither acceptance by a server nor delivery/read by a participant.
    OutgoingSaved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalMessageContent {
    Text,
    /// The bound database reference only. No file was opened or verified.
    PngReference {
        byte_size: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalMessageInfo {
    pub conversation: ConversationId,
    pub message: MessageId,
    /// Stored creation time in Unix milliseconds, not a transport timestamp.
    pub created_ms: i64,
    pub state: LocalMessageState,
    pub content: LocalMessageContent,
    pub edited_locally: bool,
    pub forwarded_locally: bool,
    pub has_quote: bool,
}

pub(crate) fn validate_scope(chat: ConversationId, message: MessageId) -> Result<()> {
    if chat <= 0 || message <= 0 {
        return Err(Error::Invalid("local message info scope"));
    }
    Ok(())
}

// Exact rowid/unique-key probes under one statement snapshot. Marker joins
// use the exact message PK so a corrupt sidecar in another chat fails closed
// instead of becoming an apparently ordinary text row. SQLite evaluates
// only bounded validity/length predicates on opaque fingerprints; none leave
// the engine. The quote lookup proves existence without selecting its data.
const LOCAL_MESSAGE_INFO_SQL: &str = "SELECT m.created_ms,
       CASE WHEN i.message_id IS NOT NULL THEN 0
            WHEN o.canceled_local_ms IS NOT NULL THEN 2
            WHEN o.attempt=0 THEN 1 ELSE 3 END,
       COALESCE(a.byte_size,0),
       e.message_id IS NOT NULL, f.message_id IS NOT NULL, m.reply_message_id IS NOT NULL
 FROM messages m
 JOIN conversations c ON c.id=m.conversation_id
 LEFT JOIN outbox o ON o.message_id=m.id
 LEFT JOIN inbound_events i ON i.message_id=m.id
 LEFT JOIN message_images a ON a.message_id=m.id
 LEFT JOIN message_text_edits e ON e.message_id=m.id
 LEFT JOIN forward_text_enqueues f ON f.message_id=m.id
 WHERE m.conversation_id=?1 AND m.id=?2 AND typeof(m.created_ms)='integer' AND m.created_ms>=0
   AND (m.reply_message_id IS NULL OR (
       m.reply_message_id>0 AND m.reply_message_id<m.id AND EXISTS (
           SELECT 1 FROM messages quote
           WHERE quote.id=m.reply_message_id AND quote.conversation_id=m.conversation_id
       )
   ))
   AND (
       (i.message_id IS NOT NULL AND o.message_id IS NULL
           AND i.sequence>0 AND EXISTS (
               SELECT 1 FROM inbound_streams stream
               WHERE stream.stream_key=i.stream_key AND stream.last_sequence>=i.sequence
           )
           AND a.message_id IS NULL AND e.message_id IS NULL AND f.message_id IS NULL)
       OR
       (i.message_id IS NULL AND o.message_id IS NOT NULL
           AND typeof(o.phase)='integer' AND o.phase BETWEEN 0 AND 5
           AND typeof(o.attempt)='integer' AND o.attempt>=0
           AND typeof(o.ready_ms)='integer' AND o.ready_ms>=0
           AND (o.attempt>0 OR (o.phase=0 AND o.ready_ms=m.created_ms))
           AND ((o.phase=1 AND typeof(o.leased_ms)='integer' AND typeof(o.deadline_ms)='integer'
                 AND o.leased_ms>=0 AND o.deadline_ms>o.leased_ms)
                OR (o.phase<>1 AND o.leased_ms IS NULL AND o.deadline_ms IS NULL))
           AND (o.canceled_local_ms IS NULL OR (
               typeof(o.canceled_local_ms)='integer' AND o.canceled_local_ms>=0
               AND o.phase=0 AND o.attempt=0 AND a.message_id IS NULL AND f.message_id IS NULL
           )))
   )
   AND (a.message_id IS NULL OR (
       o.phase=0 AND o.attempt=0 AND e.message_id IS NULL AND f.message_id IS NULL
       AND a.kind='image/png' AND typeof(a.byte_size)='integer' AND a.byte_size BETWEEN 1 AND 16777216
       AND CASE WHEN typeof(a.digest)='text' AND length(CAST(a.digest AS BLOB))=64
                THEN length(a.digest)=64 AND a.digest NOT GLOB '*[^0-9a-f]*' ELSE 0 END
   ))
   AND (e.message_id IS NULL OR (e.conversation_id=m.conversation_id
       AND typeof(e.revision)='integer' AND e.revision>0
       AND typeof(e.edited_ms)='integer' AND e.edited_ms>=0))
   AND (f.message_id IS NULL OR (f.conversation_id=m.conversation_id
       AND typeof(f.intent)='blob' AND length(f.intent)=32 AND e.message_id IS NULL
       AND m.reply_message_id IS NULL))";

impl Store {
    /// Read a fixed-size local snapshot from this Store's profile. Numeric
    /// IDs are not portable across workers/profiles. Unknown, cross-chat,
    /// detached and inconsistent metadata all return MissingReference.
    pub fn local_message_info(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<LocalMessageInfo> {
        validate_scope(chat, message)?;
        self.conn
            .query_row(LOCAL_MESSAGE_INFO_SQL, params![chat, message], |row| {
                let state = match row.get::<_, i64>(1)? {
                    0 => LocalMessageState::IncomingSaved,
                    1 => LocalMessageState::OutgoingQueuedBeforeFirstClaim,
                    2 => LocalMessageState::OutgoingCanceledLocally,
                    3 => LocalMessageState::OutgoingSaved,
                    other => return Err(rusqlite::Error::IntegralValueOutOfRange(1, other)),
                };
                let content = match row.get::<_, i64>(2)? {
                    0 => LocalMessageContent::Text,
                    byte_size @ 1..=16_777_216 => LocalMessageContent::PngReference {
                        byte_size: byte_size as u64,
                    },
                    other => return Err(rusqlite::Error::IntegralValueOutOfRange(2, other)),
                };
                Ok(LocalMessageInfo {
                    conversation: chat,
                    message,
                    created_ms: row.get(0)?,
                    state,
                    content,
                    edited_locally: row.get(3)?,
                    forwarded_locally: row.get(4)?,
                    has_quote: row.get(5)?,
                })
            })
            .optional()?
            .ok_or(Error::MissingReference)
    }
}

#[cfg(test)]
mod tests;
