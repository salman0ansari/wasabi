//! Private preview sidecar. A real same-route original, not the presence of
//! a link in the body or a UI hint, authorizes reveal.
use rusqlite::{OptionalExtension, Row, Transaction, named_params, params};

use crate::{ConversationId, Delivery, Error, Message, MessageId, Result, Store};

use super::{
    Scope,
    compose_drafts::{self, Route},
    find::stream_key,
    group_mentions,
    link_preview_text::{SUMMARY_LIMIT, TITLE_LIMIT, body_has_host, host_valid, phrase_valid},
};

pub struct Preview {
    pub host: String,
    pub title: String,
    pub summary: Option<String>,
}

pub struct TimelinePage {
    pub rows: Vec<Message>,
    pub preview_ids: Vec<MessageId>,
    pub mention_ids: Vec<MessageId>,
}

impl Preview {
    pub(super) fn belongs_to(&self, body: &str) -> bool {
        host_valid(&self.host)
            && phrase_valid(&self.title, TITLE_LIMIT)
            && self
                .summary
                .as_deref()
                .is_none_or(|text| phrase_valid(text, SUMMARY_LIMIT))
            && body_has_host(body, &self.host)
    }

    pub(super) fn charge(&self) -> usize {
        6 + self.host.len() + self.title.len() + self.summary.as_ref().map_or(0, String::len)
    }
}

pub(super) fn attach(
    tx: &Transaction<'_>,
    chat: ConversationId,
    message: MessageId,
    original_key: Scope,
    author: Option<Scope>,
    preview: &Preview,
) -> Result<()> {
    // Only the first exact committed intake calls this. A redelivery may
    // confirm the original body but cannot install or replace a preview.
    tx.execute(
        "INSERT INTO whatsapp_received_link_previews
         (conversation_id,message_id,original_key,group_author,host,title,summary)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            chat,
            message,
            original_key,
            author,
            preview.host,
            preview.title,
            preview.summary
        ],
    )?;
    Ok(())
}

// The single-message reveal and Links list use the same intact-original proof.
// The original body is read only inside the SQLite actor, to check that its
// existing host still matches. The list never returns that body or a summary.
macro_rules! saved_preview_sql {
    ($messages:literal, $tail:literal) => {
        concat!(
            "SELECT p.host,p.title,p.summary,m.body,m.id FROM ",
            $messages,
            " CROSS JOIN whatsapp_received_link_previews p
              CROSS JOIN inbound_events i
              CROSS JOIN whatsapp_message_references x
              JOIN whatsapp_text_routes r ON r.conversation_id=m.conversation_id
              LEFT JOIN conversation_preferences prefs ON prefs.conversation_id=m.conversation_id
              LEFT JOIN whatsapp_group_authors g ON g.conversation_id=m.conversation_id AND g.message_id=m.id
              WHERE m.conversation_id=:chat
                 AND p.conversation_id=m.conversation_id AND p.message_id=m.id
                 AND i.message_id=m.id AND x.conversation_id=m.conversation_id AND x.message_id=m.id
                 AND r.account_scope=:account AND r.peer=:peer AND r.kind=:group
                 AND r.peer<>r.account_scope AND length(r.route) BETWEEN 29 AND 96
                 AND i.stream_key=:stream AND i.sequence>0
                 AND length(i.event_key)=64 AND i.event_key NOT GLOB '*[^0-9a-f]*'
                 AND i.event_key GLOB '*[1-9a-f]*'
                 AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence
                 AND m.created_ms>0 AND m.reply_message_id IS NULL
                 AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
                 AND length(p.original_key)=32 AND p.original_key<>zeroblob(32) AND p.original_key=x.own_key
                 AND x.forwarded=0 AND x.quote_kind IS NULL AND x.quote_key IS NULL
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_message_references y
                      WHERE y.conversation_id=m.conversation_id AND y.own_key=x.own_key AND y.message_id<>m.id)
                 AND coalesce(prefs.archived,0)=0
                 AND ((:group=0 AND g.message_id IS NULL AND p.group_author IS NULL)
                      OR (:group=1 AND length(p.group_author)=32 AND p.group_author<>zeroblob(32) AND p.group_author=g.actor))
                 AND length(CAST(p.host AS BLOB)) BETWEEN 3 AND 253
                 AND length(CAST(p.title AS BLOB)) BETWEEN 1 AND 160
                 AND (p.summary IS NULL OR length(CAST(p.summary AS BLOB)) BETWEEN 1 AND 320)
                 AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle s WHERE s.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me f WHERE f.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls t WHERE t.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations l WHERE l.message_id=m.id)",
            $tail
        )
    };
}

const ONE: &str = saved_preview_sql!("messages m", " AND m.id=:message");
const SHELF: &str = saved_preview_sql!(
    "messages m INDEXED BY messages_conversation_timeline",
    " AND m.id<=:through AND m.id>:floor ORDER BY m.id DESC LIMIT :limit"
);

const SCAN: usize = 256;
const PAGE: usize = 24;

#[derive(Clone, Copy)]
pub struct ShelfCursor {
    profile: [u8; 16],
    route: Route,
    through: MessageId,
}

pub struct ShelfItem {
    message: MessageId,
    pub host: String,
    pub title: String,
}

pub struct ShelfPage {
    pub rows: Vec<ShelfItem>,
    pub next: Option<ShelfCursor>,
}

impl ShelfPage {
    pub fn contains_message(&self, message: MessageId) -> bool {
        self.rows.iter().any(|row| row.message == message)
    }
}

pub(crate) fn validate_shelf(route: Route, cursor: Option<ShelfCursor>) -> Result<()> {
    route.validate()?;
    if route.account == route.peer
        || cursor.is_some_and(|cursor| cursor.route != route || cursor.through <= 0)
    {
        return Err(Error::MissingReference);
    }
    Ok(())
}

fn read_preview(row: &Row<'_>) -> rusqlite::Result<(Preview, String)> {
    Ok((
        Preview {
            host: row.get(0)?,
            title: row.get(1)?,
            summary: row.get(2)?,
        },
        row.get(3)?,
    ))
}

impl Store {
    /// Only a normal linked timeline page requests presence hints. Inbox,
    /// FTS, other message contexts, notifications and old readers are unchanged.
    pub(crate) fn whatsapp_page_with_previews(
        &self,
        route: Route,
        limit: usize,
        mentions: bool,
    ) -> Result<TimelinePage> {
        route.validate()?;
        let tx = self.conn.unchecked_transaction()?;
        let current: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM whatsapp_text_routes r WHERE r.conversation_id=?1 AND
               r.account_scope=?2 AND r.peer=?3 AND r.kind=?4 AND length(r.route) BETWEEN 29 AND 96)",
            params![route.conversation, route.account, route.peer, route.group],
            |row| row.get(0),
        )?;
        if !current {
            return Err(Error::MissingReference);
        }
        let rows = self.page(route.conversation, None, limit)?;
        let mut preview_ids = Vec::new();
        let delivery = if route.group {
            Delivery::WhatsAppGroupReceived
        } else {
            Delivery::WhatsAppReceived
        };
        let mut present = tx.prepare_cached(
            "SELECT EXISTS(
                 SELECT 1 FROM whatsapp_received_link_previews p
                 JOIN whatsapp_message_references x
                   ON x.conversation_id=p.conversation_id AND x.message_id=p.message_id
                 LEFT JOIN conversation_preferences prefs ON prefs.conversation_id=p.conversation_id
                 WHERE p.conversation_id=?1 AND p.message_id=?2 AND p.original_key=x.own_key AND x.forwarded=0
                   AND coalesce(prefs.archived,0)=0
                   AND NOT EXISTS(SELECT 1 FROM whatsapp_message_references y
                        WHERE y.conversation_id=p.conversation_id AND y.own_key=x.own_key AND y.message_id<>p.message_id))",
        )?;
        for row in rows.iter().filter(|row| {
            row.delivery == delivery
                && !row.revoked_on_whatsapp
                && !row.edited_on_whatsapp
                && row.body.contains("https://")
        }) {
            let exists: bool =
                present.query_row(params![route.conversation, row.id], |r| r.get(0))?;
            if exists {
                preview_ids.push(row.id);
            }
        }
        drop(present);
        let mention_ids = if mentions {
            group_mentions::page_ids(&tx, route, &rows)?
        } else {
            Vec::new()
        };
        tx.commit()?;
        Ok(TimelinePage {
            rows,
            preview_ids,
            mention_ids,
        })
    }

    pub(crate) fn whatsapp_link_preview(
        &self,
        route: Route,
        message: MessageId,
    ) -> Result<Preview> {
        route.validate()?;
        if message <= 0 {
            return Err(Error::MissingReference);
        }
        let (preview, body) = self
            .conn
            .query_row(
                ONE,
                named_params! {
                    ":chat": route.conversation,
                    ":account": route.account,
                    ":peer": route.peer,
                    ":group": route.group,
                    ":stream": stream_key(route),
                    ":message": message,
                },
                read_preview,
            )
            .optional()?
            .ok_or(Error::MissingReference)?;
        if !preview.belongs_to(&body) {
            return Err(Error::InboundLedger);
        }
        Ok(preview)
    }

    pub(crate) fn whatsapp_shared_links(
        &self,
        route: Route,
        cursor: Option<ShelfCursor>,
    ) -> Result<ShelfPage> {
        validate_shelf(route, cursor)?;
        if cursor.is_some_and(|cursor| cursor.profile != self.profile) {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        compose_drafts::current_route(&tx, route)?;
        let through = cursor.map_or(i64::MAX, |cursor| cursor.through);
        // Find the first unchecked ID after at most SCAN messages in this
        // chat. A chat with sparse links still gets a bounded indexed read,
        // even when this page has no eligible preview.
        let mut next = tx
            .query_row(
                "SELECT id FROM messages INDEXED BY messages_conversation_timeline
               WHERE conversation_id=?1 AND id<=?2 ORDER BY id DESC LIMIT 1 OFFSET ?3",
                params![route.conversation, through, SCAN],
                |row| row.get::<_, MessageId>(0),
            )
            .optional()?;
        if next.is_some_and(|id| id <= 0 || id > through) {
            return Err(Error::InboundLedger);
        }
        let floor = next.unwrap_or(0);
        let mut rows = Vec::with_capacity(PAGE);
        {
            let mut stmt = tx.prepare_cached(SHELF)?;
            let mut found = stmt.query(named_params! {
                ":chat": route.conversation,
                ":account": route.account,
                ":peer": route.peer,
                ":group": route.group,
                ":stream": stream_key(route),
                ":through": through,
                ":floor": floor,
                ":limit": PAGE + 1,
            })?;
            while let Some(row) = found.next()? {
                let message = row.get(4)?;
                if message <= floor || message > through {
                    return Err(Error::InboundLedger);
                }
                let (preview, body) = read_preview(row)?;
                if !preview.belongs_to(&body) {
                    return Err(Error::InboundLedger);
                }
                if rows.len() == PAGE {
                    next = Some(message);
                    break;
                }
                rows.push(ShelfItem {
                    message,
                    host: preview.host,
                    title: preview.title,
                });
            }
        }
        tx.commit()?;
        Ok(ShelfPage {
            rows,
            next: next.map(|through| ShelfCursor {
                profile: self.profile,
                route,
                through,
            }),
        })
    }
}
