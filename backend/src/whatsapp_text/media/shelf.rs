//! Metadata-only browse of retained, authenticated WhatsApp attachments.
//! This never returns captions, event keys, download capabilities, or bytes.

use rusqlite::params;

use crate::{Error, MessageId, Result, Store};

use super::{DeclaredMedia, MAX_LINKED_COPY, MediaKind, decode};
use crate::whatsapp_text::{compose_drafts::Route, lower_hex};

const SCAN: usize = 256;
const PAGE: usize = 24;

#[derive(Clone, Copy)]
pub struct Cursor {
    profile: [u8; 16],
    route: Route,
    before: MessageId,
}

pub struct Page {
    pub rows: Vec<Item>,
    pub next: Option<Cursor>,
}

#[derive(Clone, Copy)]
pub struct Item {
    pub message: MessageId,
    pub created_ms: i64,
    pub declared: DeclaredMedia,
}

impl Item {
    /// A declared type/length is only a candidate. The live worker still
    /// checks its bounded local capability cache after explicit review.
    pub fn copy_candidate(self) -> Option<(MediaKind, u64)> {
        self.declared
            .byte_size
            .filter(|bytes| (1..=MAX_LINKED_COPY).contains(bytes))
            .map(|bytes| (self.declared.kind, bytes))
    }
}

pub(crate) fn validate(route: Route, cursor: Option<Cursor>) -> Result<()> {
    route.validate()?;
    if cursor.is_some_and(|cursor| cursor.route != route || cursor.before <= 0) {
        return Err(Error::Invalid("shared media cursor scope"));
    }
    Ok(())
}

// The inner seek uses the existing (conversation_id,id DESC) timeline index
// and stops before joins. A sparse chat may require another explicit older
// window, but it never scans the rest of a profile or exposes other chats.
const SQL: &str = "
    WITH scanned_messages AS MATERIALIZED (
        SELECT id,created_ms,conversation_id
        FROM messages INDEXED BY messages_conversation_timeline
        WHERE conversation_id=?1 AND id<=?2
        ORDER BY id DESC LIMIT ?3
    )
    SELECT a.content_kind,a.declared_size,a.has_caption,a.duration_seconds,w.id,w.created_ms
    FROM scanned_messages w
    LEFT JOIN whatsapp_received_attachments a
        ON a.message_id=w.id AND a.conversation_id=w.conversation_id
        AND EXISTS(SELECT 1 FROM inbound_events e
            WHERE e.message_id=w.id AND e.stream_key=?4 AND length(e.event_key)=64
                AND e.event_key NOT GLOB '*[^0-9a-f]*'
                AND e.event_key GLOB '*[1-9a-f]*')
        AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=w.id)
        AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
            WHERE l.conversation_id=w.conversation_id AND l.message_id=w.id AND l.kind=2)
    ORDER BY w.id DESC";

impl Store {
    pub(crate) fn whatsapp_shared_media(
        &self,
        route: Route,
        cursor: Option<Cursor>,
    ) -> Result<Page> {
        validate(route, cursor)?;
        if cursor.is_some_and(|cursor| cursor.profile != self.profile) {
            return Err(Error::Invalid("shared media cursor scope"));
        }
        let tx = self.conn.unchecked_transaction()?;
        let matches: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM whatsapp_text_routes r
             WHERE r.conversation_id=?1 AND r.account_scope=?2 AND r.peer=?3 AND r.kind=?4)",
            params![route.conversation, route.account, route.peer, route.group],
            |row| row.get(0),
        )?;
        if !matches {
            return Err(Error::MissingReference);
        }
        let before = cursor.map_or(i64::MAX, |cursor| cursor.before - 1);
        let stream = format!(
            "{}/{}",
            if route.group {
                "/whatsapp-group-in/v1"
            } else {
                "/whatsapp-in/v1"
            },
            lower_hex(&route.peer)
        );
        let mut rows = Vec::new();
        let mut last = None;
        let mut more = false;
        {
            let mut stmt = tx.prepare_cached(SQL)?;
            let mut found = stmt.query(params![route.conversation, before, SCAN + 1, stream])?;
            let mut scanned = 0;
            while let Some(row) = found.next()? {
                if scanned == SCAN || rows.len() == PAGE {
                    more = true;
                    break;
                }
                scanned += 1;
                let message: MessageId = row.get(4)?;
                if message <= 0 {
                    return Err(Error::InboundLedger);
                }
                last = Some(message);
                if row.get::<_, Option<i64>>(0)?.is_some() {
                    let created_ms = row.get(5)?;
                    if created_ms <= 0 {
                        return Err(Error::InboundLedger);
                    }
                    rows.push(Item {
                        message,
                        created_ms,
                        declared: decode(row)?.declared,
                    });
                }
            }
        }
        tx.commit()?;
        let next = last.filter(|_| more).map(|before| Cursor {
            profile: self.profile,
            route,
            before,
        });
        Ok(Page { rows, next })
    }
}
