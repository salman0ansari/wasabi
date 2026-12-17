//! Read-only review of saved linked messages after this device's read marker.
//! No SDK, outgoing receipt, read mutation, provider ID or media capability.
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Delivery, Error, Message, MessageId, Result, Store, decode_message};

use super::{
    Scope,
    compose_drafts::Route,
    find::{linked_row, stream_key},
    groups, lifecycle, media, polls,
};

const SCAN: usize = 256;
const PAGE: usize = 12;
const ORIGINAL_RADIUS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Boundary {
    revision: i64,
    through: MessageId,
    last: MessageId,
}

#[derive(Clone, Copy)]
pub struct Cursor {
    profile: [u8; 16],
    route: Route,
    snapshot: Boundary,
    after: MessageId,
}

pub enum Page {
    Saved {
        rows: Vec<Item>,
        next: Option<Cursor>,
    },
    Changed,
}

pub struct Item {
    pub created_ms: i64,
    pub group_author: Option<String>,
    pub content: Content,
    pub edited: bool,
    original: OriginalChoice,
}

impl Item {
    pub fn original_choice(&self) -> OriginalChoice {
        self.original
    }
}

/// Evidence from one actual retained unread row. The event key and the
/// read boundary never appear as caller-supplied IDs or UI text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct OriginalChoice {
    profile: [u8; 16],
    route: Route,
    boundary: Boundary,
    message: MessageId,
    created_ms: i64,
    event: Scope,
}

impl OriginalChoice {
    pub fn anchor(self) -> MessageId {
        self.message
    }
}

pub type Original = media::shelf::Original;

pub enum Content {
    Text(String),
    Attachment {
        kind: media::MediaKind,
        caption: Option<String>,
    },
    Poll {
        question: String,
    },
}

pub(crate) fn validate(route: Route, cursor: Option<Cursor>) -> Result<()> {
    route.validate()?;
    if cursor.is_some_and(|value| {
        value.route != route
            || value.after <= value.snapshot.through
            || value.after >= value.snapshot.last
    }) {
        return Err(Error::Invalid("linked unread cursor"));
    }
    Ok(())
}

pub(crate) fn validate_original(route: Route, choice: OriginalChoice) -> Result<()> {
    route.validate()?;
    if choice.route != route
        || route.account == route.peer
        || choice.boundary.revision < 0
        || choice.boundary.through < 0
        || choice.message <= choice.boundary.through
        || choice.message > choice.boundary.last
        || choice.created_ms <= 0
        || choice.event == [0; 32]
    {
        return Err(Error::MissingReference);
    }
    Ok(())
}

fn boundary(conn: &Connection, route: Route) -> Result<Boundary> {
    let current = conn
        .query_row(
            "SELECT coalesce(p.revision,0),coalesce(p.read_through,0),
                     coalesce((SELECT m.id FROM messages m WHERE m.conversation_id=r.conversation_id
                               ORDER BY m.id DESC LIMIT 1),0)
             FROM whatsapp_text_routes r
             LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
             WHERE r.conversation_id=?1 AND r.account_scope=?2 AND r.peer=?3 AND r.kind=?4
               AND coalesce(p.archived,0)=0
               AND (coalesce(p.read_through,0)=0 OR EXISTS(SELECT 1 FROM messages marker
                    WHERE marker.conversation_id=r.conversation_id AND marker.id=p.read_through))",
            params![route.conversation, route.account, route.peer, route.group],
            |row| {
                Ok(Boundary {
                    revision: row.get(0)?,
                    through: row.get(1)?,
                    last: row.get(2)?,
                })
            },
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    if current.revision < 0 || current.through < 0 || current.last < current.through {
        return Err(Error::InboundLedger);
    }
    Ok(current)
}

fn same_window(current: Boundary, snapshot: Boundary) -> bool {
    current.revision == snapshot.revision
        && current.through == snapshot.through
        && current.last >= snapshot.last
}

// The ordered local seek is bounded before joins, including on sparse pages.
// Every result must have the exact linked stream, intact request marker, and
// no outbox. Tombstones are discarded before any body crosses to the UI.
const SQL: &str = "
    WITH candidates AS MATERIALIZED (
        SELECT id FROM messages INDEXED BY messages_conversation_timeline
        WHERE conversation_id=?1 AND id>?2 AND id<=?3
        ORDER BY id ASC LIMIT ?4
    )
    SELECT m.id,m.conversation_id,
           CASE WHEN i.message_id IS NOT NULL AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
                THEN m.body END,
           m.reply_message_id,m.created_ms,
           CASE
             WHEN m.request_key='/inbound/' || i.stream_key || '/' || i.sequence THEN CASE ?6 WHEN 1 THEN 12 ELSE 8 END
             WHEN m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/attachment' THEN CASE ?6 WHEN 1 THEN 17 ELSE 16 END
             WHEN m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/poll' THEN CASE ?6 WHEN 1 THEN 19 ELSE 18 END
           END,
           0,0,i.message_id IS NOT NULL,i.event_key
    FROM candidates w JOIN messages m ON m.id=w.id
    LEFT JOIN inbound_events i ON i.message_id=w.id AND i.stream_key=?5
        AND m.request_key<>'/inbound/' || i.stream_key || '/' || i.sequence || '/location'
        AND length(i.event_key)=64 AND i.event_key NOT GLOB '*[^0-9a-f]*'
        AND i.event_key GLOB '*[1-9a-f]*'
        AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=w.id)
        AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
            WHERE l.conversation_id=?1 AND l.message_id=w.id AND l.kind=2)
        AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me h
            WHERE h.conversation_id=?1 AND h.message_id=w.id)
    ORDER BY w.id ASC";

impl Store {
    pub(crate) fn whatsapp_unread_page(
        &self,
        route: Route,
        cursor: Option<Cursor>,
    ) -> Result<Page> {
        validate(route, cursor)?;
        if cursor.is_some_and(|value| value.profile != self.profile) {
            return Err(Error::Invalid("linked unread cursor"));
        }
        let tx = self.conn.unchecked_transaction()?;
        let current = boundary(&tx, route)?;
        let (snapshot, after) = match cursor {
            Some(value) if same_window(current, value.snapshot) => (value.snapshot, value.after),
            Some(_) => return Ok(Page::Changed),
            None => (current, current.through),
        };
        let stream = stream_key(route);
        let mut rows = Vec::new();
        let mut originals = Vec::new();
        let mut last = after;
        let mut more = false;
        {
            let mut stmt = tx.prepare_cached(SQL)?;
            let mut found = stmt.query(params![
                route.conversation,
                after,
                snapshot.last,
                SCAN + 1,
                stream,
                route.group
            ])?;
            let mut scanned = 0;
            while let Some(row) = found.next()? {
                if scanned == SCAN || rows.len() == PAGE {
                    more = true;
                    break;
                }
                scanned += 1;
                let id = row.get::<_, MessageId>(0)?;
                if id <= last || id > snapshot.last {
                    return Err(Error::InboundLedger);
                }
                last = id;
                if row.get::<_, bool>(8)? {
                    let item = decode_message(row, 6)?;
                    if item.created_ms <= 0
                        || item.reply_to.is_some()
                        || crate::validate_message_text(&item.body).is_err()
                    {
                        return Err(Error::InboundLedger);
                    }
                    let event: String = row.get(9)?;
                    let event = media::opaque_event(&event).ok_or(Error::InboundLedger)?;
                    originals.push(OriginalChoice {
                        profile: self.profile,
                        route,
                        boundary: snapshot,
                        message: id,
                        created_ms: item.created_ms,
                        event,
                    });
                    rows.push(item);
                }
            }
        }
        groups::decorate_authors(&tx, &mut rows)?;
        media::decorate(&tx, &mut rows)?;
        lifecycle::decorate(&tx, &mut rows)?;
        polls::decorate(&tx, &mut rows)?;
        let rows = rows
            .into_iter()
            .zip(originals)
            .filter_map(|(row, original)| {
                (row.id == original.message)
                    .then(|| project(row, original))
                    .flatten()
            })
            .collect();
        tx.commit()?;
        Ok(Page::Saved {
            rows,
            next: more.then_some(Cursor {
                profile: self.profile,
                route,
                snapshot,
                after: last,
            }),
        })
    }

    pub(crate) fn whatsapp_unread_original(
        &self,
        route: Route,
        choice: OriginalChoice,
    ) -> Result<Original> {
        validate_original(route, choice)?;
        if choice.profile != self.profile {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        if !same_window(boundary(&tx, route)?, choice.boundary) {
            return Err(Error::MissingReference);
        }
        let chat = route.conversation;
        let anchor = choice.message;
        let stream = stream_key(route);
        let proof: Option<(String, i64)> = tx
            .query_row(
                "SELECT i.event_key,m.created_ms
                 FROM messages m JOIN inbound_events i ON i.message_id=m.id AND i.stream_key=?3
                 WHERE m.conversation_id=?1 AND m.id=?2
                   AND m.request_key IN ('/inbound/' || i.stream_key || '/' || i.sequence,
                     '/inbound/' || i.stream_key || '/' || i.sequence || '/attachment',
                     '/inbound/' || i.stream_key || '/' || i.sequence || '/poll')
                   AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)",
                params![chat, anchor, stream],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if !proof.is_some_and(|(event, created)| {
            media::opaque_event(&event) == Some(choice.event) && created == choice.created_ms
        }) || lifecycle::revoked(&tx, chat, anchor)?
        {
            return Err(Error::MissingReference);
        }
        let context = self.context_around(chat, anchor, ORIGINAL_RADIUS)?;
        let mut lines = Vec::with_capacity(context.rows.len());
        for row in context.rows {
            if row.conversation != chat || row.id <= 0 || row.created_ms <= 0 {
                return Err(Error::InboundLedger);
            }
            let received = match row.delivery {
                Delivery::WhatsAppReceived
                | Delivery::WhatsAppMediaReceived
                | Delivery::WhatsAppPollReceived => !route.group,
                Delivery::WhatsAppGroupReceived
                | Delivery::WhatsAppGroupMediaReceived
                | Delivery::WhatsAppGroupPollReceived => route.group,
                _ => false,
            };
            let saved_outgoing = row.id != anchor
                && matches!(
                    row.delivery,
                    Delivery::WhatsAppSent | Delivery::WhatsAppDelivered | Delivery::WhatsAppRead
                );
            if (!received && !saved_outgoing)
                || row.id > choice.boundary.last
                || row.revoked_on_whatsapp
                || lifecycle::revoked(&tx, chat, row.id)?
                || !linked_row(&tx, route, &stream, row.id)?
            {
                continue;
            }
            if let Some(line) = media::shelf::original_line(row, anchor, route.group) {
                lines.push(line);
            }
        }
        if context.anchor != anchor || !lines.iter().any(|line| line.message == anchor) {
            return Err(Error::MissingReference);
        }
        tx.commit()?;
        Ok(media::shelf::Original { anchor, lines })
    }
}

fn project(row: Message, original: OriginalChoice) -> Option<Item> {
    if row.revoked_on_whatsapp {
        return None;
    }
    let content = if let Some(poll) = row.linked_poll {
        Content::Poll {
            question: poll.question,
        }
    } else if let Some(media) = row.received_media {
        Content::Attachment {
            kind: media.declared.kind,
            caption: media.has_caption.then_some(row.body),
        }
    } else {
        Content::Text(row.body)
    };
    Some(Item {
        created_ms: row.created_ms,
        group_author: row.group_author.and_then(|author| author.label),
        content,
        edited: row.edited_on_whatsapp,
        original,
    })
}
