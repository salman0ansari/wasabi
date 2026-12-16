//! Bounded, local search over text messages. The core writes this contentless
//! FTS5 index in the same transaction as enqueue or a pre-lease text edit. No legacy
//! data, query-operator syntax, fuzzy matching, prefix expansion, or language-
//! specific segmentation is assumed. Unicode61 handles case and Latin accents.

use rusqlite::{Transaction, params};

mod visibility;
pub use visibility::{SearchVisibility, VisibleSearchCursor, VisibleSearchPage, VisibleSearchText};

use crate::queued_text_edit::project_message_sql;
use crate::{ConversationId, Error, Message, MessageId, Result, Store, decode_message_with_image};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0004-search.sql");
const MAX_QUERY_BYTES: usize = 512;
const MAX_TERMS: usize = 16;
const MAX_RESULTS: usize = 100;

#[derive(Clone, Copy)]
pub struct SearchText<'a> {
    pub query: &'a str,
    /// When supplied, only this durable conversation is searched.
    pub conversation: Option<ConversationId>,
    /// Exclusive local message ID from the previous page.
    pub before: Option<MessageId>,
    pub limit: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SearchPage {
    /// Newest local message ID first, never ranked by the provider clock.
    pub rows: Vec<Message>,
    /// The next request uses this exclusive upper bound with the same query
    /// and scope. It is absent when the requested view is exhausted.
    pub next_before: Option<MessageId>,
}

impl SearchText<'_> {
    // Validate borrowed input before the worker allocates its owned command.
    pub(crate) fn validate(&self) -> Result<()> {
        if self.conversation.is_some_and(|id| id <= 0)
            || self.before.is_some_and(|id| id <= 0)
            || !(1..=MAX_RESULTS).contains(&self.limit)
        {
            return Err(Error::Invalid("search scope, cursor or limit"));
        }
        if self.query.len() > MAX_QUERY_BYTES
            || self
                .query
                .chars()
                .any(|c| c.is_control() && !c.is_whitespace())
        {
            return Err(Error::Invalid("search query"));
        }
        if self.query.split_whitespace().nth(MAX_TERMS).is_some() {
            return Err(Error::Invalid("search term count"));
        }
        Ok(())
    }
}

/// All whitespace-delimited chunks with word content are ANDed as quoted
/// literals. The tokenizer may split punctuation inside a chunk; those
/// sub-tokens stay adjacent. Punctuation-only input has no searchable terms.
pub(crate) fn expression(query: &str, conversation: Option<ConversationId>) -> Option<String> {
    let mut result = String::new();
    for part in query.split_whitespace() {
        if !part.chars().any(char::is_alphanumeric) {
            continue;
        }
        if !result.is_empty() {
            result.push_str(" AND ");
        }
        result.push_str("body : \"");
        for c in part.chars() {
            if c == '"' {
                result.push('"');
            }
            result.push(c);
        }
        result.push('"');
    }
    if result.is_empty() {
        return None;
    }
    if let Some(chat) = conversation {
        // This is generated from a validated integer, never caller syntax.
        result.push_str(&format!(" AND chat_scope : \"c{chat}\""));
    }
    Some(result)
}

impl Store {
    pub fn search_messages(&self, cmd: SearchText<'_>) -> Result<SearchPage> {
        cmd.validate()?;
        let Some(terms) = expression(cmd.query, cmd.conversation) else {
            return Ok(SearchPage {
                rows: Vec::new(),
                next_before: None,
            });
        };
        let through = cmd.before.map_or(i64::MAX, |id| id - 1);
        let mut stmt = self.conn.prepare_cached(project_message_sql!(
            "",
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
            "FROM message_fts
                 LEFT JOIN messages m ON m.id=message_fts.rowid
                 LEFT JOIN outbox o ON m.id=o.message_id
                 LEFT JOIN inbound_events i ON m.id=i.message_id
                 LEFT JOIN message_images a ON a.message_id=m.id",
            "WHERE message_fts MATCH ?1 AND message_fts.rowid<=?2
                     AND (i.message_id IS NULL OR m.request_key<>'/inbound/' || i.stream_key || '/' || i.sequence || '/location')
                     AND (?3 IS NULL OR m.conversation_id=?3 OR m.id IS NULL)
                 ORDER BY message_fts.rowid DESC LIMIT ?4",
        ))?;
        let results = stmt.query_map(
            params![terms, through, cmd.conversation, (cmd.limit + 1) as i64],
            decode_message_with_image,
        )?;
        let mut rows = results.collect::<rusqlite::Result<Vec<_>>>()?;
        crate::decorate_whatsapp_metadata(&self.conn, &mut rows)?;
        let next_before = if rows.len() > cmd.limit {
            rows.pop();
            rows.last().map(|last| last.id)
        } else {
            None
        };
        #[cfg(target_os = "linux")]
        rows.retain(|row| !row.revoked_on_whatsapp);
        Ok(SearchPage { rows, next_before })
    }
}

/// Index a new row or a replacement after exact removal of its old text.
/// Never insert another posting for an idempotent replay.
/// Direct virtual-table writes are compatible with trusted_schema disabled.
pub(crate) fn index_text(
    tx: &Transaction<'_>,
    id: MessageId,
    conversation: ConversationId,
    body: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO message_fts (rowid, body, chat_scope) VALUES (?1,?2,?3)",
        params![id, body, format!("c{conversation}")],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
