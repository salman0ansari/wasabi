//! A bounded, exact local-message anchor. Unlike a page before a cursor,
//! this never substitutes a nearby row when a particular match is absent.

use rusqlite::params;

use crate::queued_text_edit::project_message_sql;
use crate::{ConversationId, Error, Message, MessageId, Result, Store, decode_message_with_image};

const MAX_RADIUS: usize = 100;

#[derive(Debug, PartialEq, Eq)]
pub struct MessageContext {
    pub anchor: MessageId,
    /// Exact anchor and up to radius neighboring messages on each side, in
    /// ascending local ID order (oldest committed first).
    pub rows: Vec<Message>,
}

pub(crate) fn validate(chat: ConversationId, message: MessageId, radius: usize) -> Result<()> {
    if chat <= 0 || message <= 0 || radius > MAX_RADIUS {
        return Err(Error::Invalid("message context scope, anchor or radius"));
    }
    Ok(())
}

impl Store {
    /// Open the exact match in one SQLite statement (one read snapshot). The
    /// closest older and newer rows are chosen by stable local message IDs,
    /// not timestamps or the current newest page. A missing anchor and an
    /// anchor in a different conversation produce the same error.
    pub fn context_around(
        &self,
        chat: ConversationId,
        message: MessageId,
        radius: usize,
    ) -> Result<MessageContext> {
        validate(chat, message, radius)?;
        let mut stmt = self.conn.prepare_cached(project_message_sql!(
            "WITH anchor AS (
                 SELECT id FROM messages WHERE conversation_id=?1 AND id=?2
             ), older AS (
                 SELECT id FROM messages
                 WHERE conversation_id=?1 AND id<?2 AND EXISTS(SELECT 1 FROM anchor)
                 ORDER BY id DESC LIMIT ?3
             ), newer AS (
                 SELECT id FROM messages
                 WHERE conversation_id=?1 AND id>?2 AND EXISTS(SELECT 1 FROM anchor)
                 ORDER BY id ASC LIMIT ?3
             ), context_ids AS (
                 SELECT id FROM older UNION ALL SELECT id FROM anchor UNION ALL SELECT id FROM newer
             )",
            "CASE WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/0' THEN 9
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/1' THEN 10
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/2' THEN 11
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/3' THEN 13
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/4' THEN 14
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/5' THEN 15
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-self/v1/*'
                           AND length(m.request_key)=82
                           AND substr(m.request_key,19) NOT GLOB '*[^0-9a-f]*'
                           AND substr(m.request_key,19) GLOB '*[1-9a-f]*' THEN 22
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-device-out/v1/*'
                           AND length(m.request_key)=88
                           AND substr(m.request_key,25) NOT GLOB '*[^0-9a-f]*'
                           AND substr(m.request_key,25) GLOB '*[1-9a-f]*' THEN 23
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-group-device-out/v1/*'
                           AND length(m.request_key)=94
                           AND substr(m.request_key,31) NOT GLOB '*[^0-9a-f]*'
                           AND substr(m.request_key,31) GLOB '*[1-9a-f]*' THEN 23
                      WHEN i.stream_key GLOB '/whatsapp-group-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key GLOB '*/attachment' THEN 17
                      WHEN i.stream_key GLOB '/whatsapp-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key GLOB '*/attachment' THEN 16
                      WHEN i.stream_key GLOB '/whatsapp-group-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key GLOB '*/poll' THEN 19
                      WHEN i.stream_key GLOB '/whatsapp-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key GLOB '*/poll' THEN 18
                      WHEN i.stream_key GLOB '/whatsapp-group-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/location' THEN 21
                      WHEN i.stream_key GLOB '/whatsapp-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/location' THEN 20
                      WHEN i.stream_key GLOB '/whatsapp-group-in/v1/*' AND o.message_id IS NULL THEN 12
                      WHEN i.stream_key GLOB '/whatsapp-in/v1/*' AND o.message_id IS NULL THEN 8
                      WHEN i.message_id IS NOT NULL AND o.message_id IS NULL THEN 6
                  WHEN i.message_id IS NULL AND typeof(o.phase)='integer' AND o.phase=0
                       AND typeof(o.attempt)='integer' AND o.attempt=0
                       AND o.leased_ms IS NULL AND o.deadline_ms IS NULL
                       AND typeof(o.canceled_local_ms)='integer' AND o.canceled_local_ms>=0 THEN 7
                  WHEN i.message_id IS NULL AND typeof(o.phase)='integer'
                       AND o.phase BETWEEN 0 AND 5 AND o.canceled_local_ms IS NULL THEN o.phase
                  ELSE NULL END, a.digest, a.kind, a.byte_size,
             EXISTS(SELECT 1 FROM forward_text_enqueues f WHERE f.message_id=m.id)",
            "FROM context_ids c JOIN messages m ON m.id=c.id
             LEFT JOIN outbox o ON m.id=o.message_id
             LEFT JOIN inbound_events i ON m.id=i.message_id
             LEFT JOIN message_images a ON a.message_id=m.id",
            "ORDER BY m.id ASC",
        ))?;
        let rows = stmt.query_map(
            params![chat, message, radius as i64],
            decode_message_with_image,
        )?;
        let mut rows: Vec<Message> = rows.collect::<rusqlite::Result<_>>()?;
        crate::decorate_whatsapp_metadata(&self.conn, &mut rows)?;
        if rows.is_empty() {
            return Err(Error::MissingReference);
        }
        Ok(MessageContext {
            anchor: message,
            rows,
        })
    }
}

#[cfg(test)]
mod tests;
