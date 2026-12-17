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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    PhotosVideos,
    Audio,
    Documents,
}

impl Filter {
    fn kinds(self) -> [Option<i64>; 3] {
        use MediaKind::{AudioOpus, ImageJpeg, ImagePng, Pdf, VideoMp4, VoiceOpus};
        match self {
            Self::All => [None, None, None],
            Self::PhotosVideos => [
                Some(ImageJpeg as i64),
                Some(ImagePng as i64),
                Some(VideoMp4 as i64),
            ],
            Self::Audio => [Some(AudioOpus as i64), Some(VoiceOpus as i64), None],
            Self::Documents => [Some(Pdf as i64), None, None],
        }
    }
}

#[derive(Clone, Copy)]
pub struct Cursor {
    profile: [u8; 16],
    route: Route,
    filter: Filter,
    through: MessageId,
}

pub struct Page {
    pub filter: Filter,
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

pub(crate) fn validate(route: Route, filter: Filter, cursor: Option<Cursor>) -> Result<()> {
    route.validate()?;
    if cursor.is_some_and(|cursor| {
        cursor.route != route || cursor.filter != filter || cursor.through <= 0
    }) {
        return Err(Error::Invalid("shared media cursor scope or category"));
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

// A work budget, not an attachment page: take the first unchecked message
// ID after at most SCAN indexed IDs from this conversation. The bounded
// range is then joined and filtered in the same SQLite read transaction.
const NEXT_WINDOW_SQL: &str = "
    SELECT id FROM messages INDEXED BY messages_conversation_timeline
    WHERE conversation_id=?1 AND id<=?2
    ORDER BY id DESC LIMIT 1 OFFSET ?3";

// Keep the bounded chat range outermost. Both joined tables have exact
// message-ID lookups; a missing category can't trigger an attachment scan.
const SQL: &str = "
    WITH scanned_messages AS MATERIALIZED (
        SELECT id,created_ms,conversation_id,request_key
        FROM messages INDEXED BY messages_conversation_timeline
        WHERE conversation_id=?1 AND id<=?2 AND id>?3
        ORDER BY id DESC
    )
    SELECT a.content_kind,a.declared_size,a.has_caption,a.duration_seconds,w.id,w.created_ms,
           CASE WHEN w.request_key='/inbound/' || e.stream_key || '/' || e.sequence || '/attachment'
             THEN e.event_key END
    FROM scanned_messages w
    CROSS JOIN whatsapp_received_attachments a
    CROSS JOIN inbound_events e
    WHERE a.message_id=w.id AND a.conversation_id=w.conversation_id
        AND e.message_id=w.id AND e.stream_key=?4 AND length(e.event_key)=64
        AND e.event_key NOT GLOB '*[^0-9a-f]*' AND e.event_key GLOB '*[1-9a-f]*'
        AND (?5 IS NULL OR a.content_kind IN (?5,?6,?7))
        AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=w.id)
        AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
            WHERE l.conversation_id=w.conversation_id AND l.message_id=w.id AND l.kind=2)
        AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me h
            WHERE h.conversation_id=w.conversation_id AND h.message_id=w.id)
    ORDER BY w.id DESC LIMIT ?8";

const ORIGINAL_SQL: &str = "
    SELECT a.content_kind,a.declared_size,a.has_caption,a.duration_seconds,m.created_ms,e.event_key
    FROM messages m
    JOIN whatsapp_received_attachments a ON a.message_id=m.id AND a.conversation_id=m.conversation_id
    JOIN inbound_events e ON e.message_id=m.id AND e.stream_key=?3
    WHERE m.conversation_id=?1 AND m.id=?2 AND length(e.event_key)=64
      AND m.request_key='/inbound/' || e.stream_key || '/' || e.sequence || '/attachment'
      AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)";

pub(in crate::whatsapp_text) fn original_line(
    row: Message,
    anchor: MessageId,
    group: bool,
) -> Option<OriginalLine> {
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
        filter: Filter,
        cursor: Option<Cursor>,
    ) -> Result<Page> {
        validate(route, filter, cursor)?;
        if cursor.is_some_and(|cursor| cursor.profile != self.profile) {
            return Err(Error::Invalid("shared media cursor scope"));
        }
        let tx = self.conn.unchecked_transaction()?;
        attest_route(&tx, route)?;
        let through = cursor.map_or(i64::MAX, |cursor| cursor.through);
        let next_window: Option<MessageId> = tx
            .query_row(
                NEXT_WINDOW_SQL,
                params![route.conversation, through, SCAN],
                |row| row.get(0),
            )
            .optional()?;
        if next_window.is_some_and(|id| id <= 0 || id > through) {
            return Err(Error::InboundLedger);
        }
        let stream = stream_key(route);
        let [first, second, third] = filter.kinds();
        let floor = next_window.unwrap_or(0);
        let mut rows = Vec::new();
        let mut next_through = next_window;
        {
            let mut stmt = tx.prepare_cached(SQL)?;
            // Only matching attachments count toward PAGE. The extra
            // match, if any, is the first unchecked item on the next page.
            let mut found = stmt.query(params![
                route.conversation,
                through,
                floor,
                stream,
                first,
                second,
                third,
                PAGE + 1
            ])?;
            while let Some(row) = found.next()? {
                let message: MessageId = row.get(4)?;
                if message <= floor || message > through {
                    return Err(Error::InboundLedger);
                }
                if rows.len() == PAGE {
                    next_through = Some(message);
                    break;
                }
                let created_ms = row.get(5)?;
                if created_ms <= 0 {
                    return Err(Error::InboundLedger);
                }
                let media = decode(row)?;
                // Preserve listing/copy eligibility for an older row with
                // no exact original-message marker; only Jump is withheld.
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
        tx.commit()?;
        let next = next_through.map(|through| Cursor {
            profile: self.profile,
            route,
            filter,
            through,
        });
        Ok(Page { filter, rows, next })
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
