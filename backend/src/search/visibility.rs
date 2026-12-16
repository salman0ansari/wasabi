//! Scoped inbox search uses authoritative conversation preferences before
//! selecting a page. The legacy unscoped query and SQL plan are independent.
use std::fmt;

use rusqlite::params;
use sha2::{Digest, Sha256};

use super::{SearchText, expression};
use crate::queued_text_edit::project_message_sql;
use crate::{ConversationId, Error, Message, MessageId, Result, Store, decode_message_with_image};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchVisibility {
    /// Regular inbox, including conversations without stored preferences.
    Inbox,
    Archived,
}

#[derive(Clone, Copy)]
pub struct VisibleSearchText<'a> {
    pub query: &'a str,
    pub visibility: SearchVisibility,
    pub conversation: Option<ConversationId>,
    pub before: Option<VisibleSearchCursor>,
    pub limit: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VisibleSearchCursor {
    profile: [u8; 16],
    query: [u8; 32],
    visibility: SearchVisibility,
    conversation: Option<ConversationId>,
    before: MessageId,
}

impl fmt::Debug for VisibleSearchCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VisibleSearchCursor")
            .field("visibility", &self.visibility)
            .field("conversation", &self.conversation)
            .field("before", &self.before)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct VisibleSearchPage {
    /// Newest local message ID first, with visibility applied before LIMIT.
    pub rows: Vec<Message>,
    /// Continue the same normalized query, profile, visibility and chat.
    /// Each request reads current preferences. Refresh from page one after
    /// an archive/restore change to see newly visible rows above the anchor.
    pub next: Option<VisibleSearchCursor>,
}

fn query_scope(query: &str) -> [u8; 32] {
    Sha256::digest(query.trim().as_bytes()).into()
}

impl VisibleSearchText<'_> {
    pub(crate) fn validate(&self) -> Result<()> {
        SearchText {
            query: self.query,
            conversation: self.conversation,
            before: self.before.map(|cursor| cursor.before),
            limit: self.limit,
        }
        .validate()?;
        if self.before.is_some_and(|cursor| {
            cursor.visibility != self.visibility
                || cursor.conversation != self.conversation
                || cursor.query != query_scope(self.query)
        }) {
            return Err(Error::Invalid("visible search cursor scope"));
        }
        Ok(())
    }
}

// Visibility predicates must not turn a missing message/conversation into
// an apparently empty result. Retain those orphaned postings and let the
// strict row decoder refuse them. Healthy rows use the same delivery/image
// projections and FTS ordering as unscoped results.
const VISIBLE_SQL: &str = project_message_sql!(
    "",
    "CASE WHEN c.id IS NULL THEN NULL
          WHEN i.message_id IS NULL AND o.message_id IS NULL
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
     LEFT JOIN conversations c ON c.id=m.conversation_id
     LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
     LEFT JOIN outbox o ON m.id=o.message_id
     LEFT JOIN inbound_events i ON m.id=i.message_id
     LEFT JOIN message_images a ON a.message_id=m.id",
    "WHERE message_fts MATCH ?1 AND message_fts.rowid<=?2
        AND (?3 IS NULL OR m.conversation_id=?3 OR m.id IS NULL)
        AND (c.id IS NULL OR COALESCE(p.archived,0)=?4)
     ORDER BY message_fts.rowid DESC LIMIT ?5",
);

impl Store {
    pub fn search_visible_messages(&self, cmd: VisibleSearchText<'_>) -> Result<VisibleSearchPage> {
        cmd.validate()?;
        if cmd
            .before
            .is_some_and(|cursor| cursor.profile != self.profile)
        {
            return Err(Error::Invalid("visible search cursor scope"));
        }
        let Some(terms) = expression(cmd.query, cmd.conversation) else {
            return Ok(VisibleSearchPage {
                rows: Vec::new(),
                next: None,
            });
        };
        let through = cmd.before.map_or(i64::MAX, |cursor| cursor.before - 1);
        let mut stmt = self.conn.prepare_cached(VISIBLE_SQL)?;
        let results = stmt.query_map(
            params![
                terms,
                through,
                cmd.conversation,
                cmd.visibility == SearchVisibility::Archived,
                (cmd.limit + 1) as i64,
            ],
            decode_message_with_image,
        )?;
        let mut rows = results.collect::<rusqlite::Result<Vec<_>>>()?;
        crate::decorate_whatsapp_metadata(&self.conn, &mut rows)?;
        let next = if rows.len() > cmd.limit {
            rows.pop();
            rows.last().map(|row| VisibleSearchCursor {
                profile: self.profile,
                query: query_scope(cmd.query),
                visibility: cmd.visibility,
                conversation: cmd.conversation,
                before: row.id,
            })
        } else {
            None
        };
        #[cfg(target_os = "linux")]
        rows.retain(|row| !row.revoked_on_whatsapp);
        Ok(VisibleSearchPage { rows, next })
    }
}

#[cfg(test)]
mod tests;
