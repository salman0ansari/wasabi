//! Metadata-only browse of retained, authenticated WhatsApp attachments.
//! The shelf itself reveals only metadata. An exact item can separately
//! open read-only saved context, never a download capability or media bytes.

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Delivery, Error, Message, MessageId, Result, Store};

use super::{DeclaredMedia, MediaKind, ReceivedMedia, decode, opaque_event};
use crate::whatsapp_text::{
    Scope,
    compose_drafts::Route,
    find::{linked_row, stream_key},
    label_valid, lifecycle,
};

const SCAN: usize = 256;
const PAGE: usize = 24;
const ORIGINAL_RADIUS: usize = 8;
const NEIGHBOR_TEXT_BYTES: usize = 1_200;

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
    original: Option<OriginalChoice>,
}

/// Opaque evidence from an actual shelf row, scoped to its database and
/// exact route/attachment event. It is not a capability to access the file.
#[derive(Clone, Copy)]
pub struct OriginalChoice {
    profile: [u8; 16],
    route: Route,
    message: MessageId,
    created_ms: i64,
    event: Scope,
    media: ReceivedMedia,
}

pub struct OriginalLine {
    pub message: MessageId,
    pub created_ms: i64,
    pub author: String,
    pub kind: Option<&'static str>,
    pub body: String,
}

pub struct Original {
    pub anchor: MessageId,
    pub lines: Vec<OriginalLine>,
}

impl Item {
    pub fn original_choice(self) -> Option<OriginalChoice> {
        self.original
    }

    /// A declared type/length is only a candidate. The live worker still
    /// checks its bounded local capability cache after explicit review.
    pub fn copy_candidate(self) -> Option<(MediaKind, u64)> {
        self.declared
            .byte_size
            .filter(|bytes| self.declared.kind.supported_copy(*bytes))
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

pub(crate) fn validate_original(route: Route, choice: OriginalChoice) -> Result<()> {
    route.validate()?;
    if choice.route != route
        || choice.message <= 0
        || choice.created_ms <= 0
        || choice.event == [0; 32]
    {
        return Err(Error::MissingReference);
    }
    Ok(())
}

fn attest_route(conn: &Connection, route: Route) -> Result<()> {
    let present: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM whatsapp_text_routes r
         WHERE r.conversation_id=?1 AND r.account_scope=?2 AND r.peer=?3 AND r.kind=?4
           AND typeof(r.route)='blob' AND length(r.route) BETWEEN 29 AND 96)",
        params![route.conversation, route.account, route.peer, route.group],
        |row| row.get(0),
    )?;
    if present {
        Ok(())
    } else {
        Err(Error::MissingReference)
    }
}

// The inner seek uses the existing (conversation_id,id DESC) timeline index
// and stops before joins. A sparse chat may require another explicit older
// window, but it never scans the rest of a profile or exposes other chats.
const SQL: &str = "
    WITH scanned_messages AS MATERIALIZED (
        SELECT id,created_ms,conversation_id,request_key
        FROM messages INDEXED BY messages_conversation_timeline
        WHERE conversation_id=?1 AND id<=?2
        ORDER BY id DESC LIMIT ?3
    )
    SELECT a.content_kind,a.declared_size,a.has_caption,a.duration_seconds,w.id,w.created_ms,
           CASE WHEN a.message_id IS NOT NULL
             AND w.request_key='/inbound/' || e.stream_key || '/' || e.sequence || '/attachment'
             THEN e.event_key END
    FROM scanned_messages w
    LEFT JOIN inbound_events e ON e.message_id=w.id AND e.stream_key=?4 AND length(e.event_key)=64
        AND e.event_key NOT GLOB '*[^0-9a-f]*' AND e.event_key GLOB '*[1-9a-f]*'
    LEFT JOIN whatsapp_received_attachments a
        ON a.message_id=w.id AND a.conversation_id=w.conversation_id
        AND e.message_id IS NOT NULL
        AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=w.id)
        AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
            WHERE l.conversation_id=w.conversation_id AND l.message_id=w.id AND l.kind=2)
        AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me h
            WHERE h.conversation_id=w.conversation_id AND h.message_id=w.id)
    ORDER BY w.id DESC";

const ORIGINAL_SQL: &str = "
    SELECT a.content_kind,a.declared_size,a.has_caption,a.duration_seconds,m.created_ms,e.event_key
    FROM messages m
    JOIN whatsapp_received_attachments a ON a.message_id=m.id AND a.conversation_id=m.conversation_id
    JOIN inbound_events e ON e.message_id=m.id AND e.stream_key=?3
    WHERE m.conversation_id=?1 AND m.id=?2 AND length(e.event_key)=64
      AND m.request_key='/inbound/' || e.stream_key || '/' || e.sequence || '/attachment'
      AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)";

fn original_line(row: Message, anchor: MessageId, group: bool) -> Option<OriginalLine> {
    let author = match row.delivery {
        Delivery::WhatsAppReceived
        | Delivery::WhatsAppMediaReceived
        | Delivery::WhatsAppPollReceived
            if !group =>
        {
            "Received".to_owned()
        }
        Delivery::WhatsAppGroupReceived
        | Delivery::WhatsAppGroupMediaReceived
        | Delivery::WhatsAppGroupPollReceived
            if group =>
        {
            row.group_author
                .and_then(|author| author.label)
                .filter(|label| !label.is_empty() && label_valid(label))
                .unwrap_or_else(|| "Group participant".to_owned())
        }
        Delivery::WhatsAppSubmitted
        | Delivery::WhatsAppSent
        | Delivery::WhatsAppDelivered
        | Delivery::WhatsAppRead => "You".to_owned(),
        _ => return None,
    };
    let (kind, mut body) = match row.received_media {
        Some(media) => (
            Some(media.declared.kind.label()),
            if media.has_caption {
                row.body
            } else {
                String::new()
            },
        ),
        None if matches!(
            row.delivery,
            Delivery::WhatsAppPollReceived | Delivery::WhatsAppGroupPollReceived
        ) =>
        {
            (Some("WhatsApp poll"), String::new())
        }
        None => (None, row.body),
    };
    if row.id != anchor && body.len() > NEIGHBOR_TEXT_BYTES {
        body.truncate(body.floor_char_boundary(NEIGHBOR_TEXT_BYTES));
        body.push('…');
    }
    Some(OriginalLine {
        message: row.id,
        created_ms: row.created_ms,
        author,
        kind,
        body,
    })
}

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
        attest_route(&tx, route)?;
        let before = cursor.map_or(i64::MAX, |cursor| cursor.before - 1);
        let stream = stream_key(route);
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
                    let media = decode(row)?;
                    // Keep the previous metadata/copy path for any legacy
                    // attachment that lacks the exact current row marker.
                    let original = if let Some(event) = row.get::<_, Option<String>>(6)? {
                        Some(OriginalChoice {
                            profile: self.profile,
                            route,
                            message,
                            created_ms,
                            event: opaque_event(&event).ok_or(Error::InboundLedger)?,
                            media,
                        })
                    } else {
                        None
                    };
                    rows.push(Item {
                        message,
                        created_ms,
                        declared: media.declared,
                        original,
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

    pub(crate) fn whatsapp_shared_media_original(
        &self,
        route: Route,
        choice: OriginalChoice,
    ) -> Result<Original> {
        validate_original(route, choice)?;
        if choice.profile != self.profile {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        attest_route(&tx, route)?;
        let chat = route.conversation;
        let anchor = choice.message;
        let stream = stream_key(route);
        if lifecycle::revoked(&tx, chat, anchor)? {
            return Err(Error::MissingReference);
        }
        let (media, created_ms, event) = tx
            .query_row(ORIGINAL_SQL, params![chat, anchor, stream], |row| {
                Ok((
                    decode(row)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .optional()?
            .ok_or(Error::MissingReference)?;
        if media != choice.media
            || created_ms != choice.created_ms
            || opaque_event(&event) != Some(choice.event)
        {
            return Err(Error::MissingReference);
        }
        // Use the same held connection/snapshot as the shelf proof. The
        // tightly bounded context never substitutes for a missing anchor.
        let context = self.context_around(chat, anchor, ORIGINAL_RADIUS)?;
        let media_delivery = if route.group {
            Delivery::WhatsAppGroupMediaReceived
        } else {
            Delivery::WhatsAppMediaReceived
        };
        let mut lines = Vec::with_capacity(context.rows.len());
        for row in context.rows {
            if row.conversation != chat || row.id <= 0 || row.created_ms <= 0 {
                return Err(Error::InboundLedger);
            }
            if (row.id == anchor
                && (row.received_media != Some(media) || row.delivery != media_delivery))
                || row.revoked_on_whatsapp
                || lifecycle::revoked(&tx, chat, row.id)?
                || !linked_row(&tx, route, &stream, row.id)?
            {
                continue;
            }
            if let Some(line) = original_line(row, anchor, route.group) {
                lines.push(line);
            }
        }
        if context.anchor != anchor || !lines.iter().any(|line| line.message == anchor) {
            return Err(Error::MissingReference);
        }
        tx.commit()?;
        Ok(Original { anchor, lines })
    }
}
