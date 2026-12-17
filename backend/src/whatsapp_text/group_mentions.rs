//! One positive fact from authenticated group text, never a mention list.
use rusqlite::{OptionalExtension, Row, Transaction, named_params, params};
use sha2::{Digest, Sha256};

use crate::{ConversationId, Delivery, Error, Message, MessageId, Result, Store};

use super::{
    Scope,
    compose_drafts::{self, Route},
    find::stream_key,
    media::opaque_event,
};

pub(super) fn attach(tx: &Transaction<'_>, chat: ConversationId, message: MessageId) -> Result<()> {
    tx.execute(
        "INSERT INTO whatsapp_received_group_mentions(conversation_id,message_id)
         VALUES(?1,?2)",
        params![chat, message],
    )?;
    Ok(())
}

// The exact selected route and the already-bounded latest page are checked
// in one read transaction. No mention metadata enters the generic Message,
// older/search projections, Inbox summaries, notifications, or receipts.
pub(super) fn page_ids(
    tx: &Transaction<'_>,
    route: Route,
    rows: &[Message],
) -> Result<Vec<MessageId>> {
    if !route.group || route.account == route.peer {
        return Ok(Vec::new());
    }
    let stream = stream_key(route);
    let mut find = tx.prepare_cached(
        "SELECT EXISTS(
           SELECT 1 FROM whatsapp_received_group_mentions h
           JOIN messages m ON m.id=h.message_id AND m.conversation_id=h.conversation_id
           JOIN whatsapp_text_routes r ON r.conversation_id=m.conversation_id
           JOIN inbound_events i ON i.message_id=m.id
           JOIN whatsapp_group_authors g ON g.message_id=m.id AND g.conversation_id=m.conversation_id
           JOIN whatsapp_message_references x ON x.message_id=m.id AND x.conversation_id=m.conversation_id
           LEFT JOIN conversation_preferences prefs ON prefs.conversation_id=m.conversation_id
           WHERE h.message_id=?1 AND h.conversation_id=?2
             AND r.account_scope=?3 AND r.peer=?4 AND r.kind=1
             AND length(r.route) BETWEEN 29 AND 96 AND coalesce(prefs.archived,0)=0
             AND i.stream_key=?5 AND length(i.event_key)=64 AND i.event_key NOT GLOB '*[^0-9a-f]*'
             AND i.event_key GLOB '*[1-9a-f]*' AND i.sequence>0
             AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence
             AND m.created_ms>0 AND m.reply_message_id IS NULL
             AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
             AND length(g.actor)=32 AND g.actor<>zeroblob(32)
             AND length(x.own_key)=32 AND x.own_key<>zeroblob(32)
             AND x.forwarded=0 AND x.quote_kind IS NULL AND x.quote_key IS NULL
             AND NOT EXISTS(SELECT 1 FROM whatsapp_message_references y
                 WHERE y.conversation_id=m.conversation_id AND y.own_key=x.own_key AND y.message_id<>m.id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle s WHERE s.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me f WHERE f.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls p WHERE p.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations l WHERE l.message_id=m.id)
        )",
    )?;
    let mut ids = Vec::new();
    for row in rows.iter().filter(|row| {
        row.conversation == route.conversation
            && row.delivery == Delivery::WhatsAppGroupReceived
            && !row.edited_on_whatsapp
            && !row.revoked_on_whatsapp
    }) {
        if find.query_row(
            params![
                row.id,
                route.conversation,
                route.account,
                route.peer,
                stream
            ],
            |r| r.get::<_, bool>(0),
        )? {
            ids.push(row.id);
        }
    }
    Ok(ids)
}

// No new index or profile-wide mention scan. Read at most the newest
// exact group's 256 timeline IDs, then apply intact provenance before showing
// a smaller result set. A sparse older match is outside this saved window.
const RECENT_SCAN: usize = 256;
const SAVED_LIMIT: usize = 24;
const CONTEXT_RADIUS: usize = 8;
const UTC_LIMIT_MS: i64 = 253_402_300_800_000;

/// Bound to the observed row in the exact private profile and chat. No
/// sender, provider ID, or address is exposed to the presentation layer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    profile: [u8; 16],
    route: Route,
    message: MessageId,
    through: MessageId,
    created_ms: i64,
    event: Scope,
    author: Scope,
    identity: Scope,
    body_digest: [u8; 32],
}

impl Choice {
    /// Compare with a local lifecycle notice without exposing the row ID.
    pub fn matches_message(self, conversation: ConversationId, message: MessageId) -> bool {
        self.route.conversation == conversation && self.message == message
    }
}

pub struct SavedMention {
    pub choice: Choice,
    pub body: String,
    pub created_ms: i64,
}

pub struct ContextRow {
    pub body: String,
    pub created_ms: i64,
    pub selected: bool,
}

pub(crate) fn validate_saved(route: Route) -> Result<()> {
    route.validate()?;
    if !route.group || route.account == route.peer {
        return Err(Error::MissingReference);
    }
    Ok(())
}

pub(crate) fn validate_context(route: Route, choice: Choice) -> Result<()> {
    validate_saved(route)?;
    if choice.route != route
        || choice.message <= 0
        || choice.through < choice.message
        || !(1..UTC_LIMIT_MS).contains(&choice.created_ms)
    {
        return Err(Error::MissingReference);
    }
    Ok(())
}

fn attest_saved(tx: &Transaction<'_>, route: Route) -> Result<()> {
    compose_drafts::current_route(tx, route)?;
    let allowed = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM whatsapp_text_routes r
            WHERE r.conversation_id=?1 AND length(r.route) BETWEEN 29 AND 96
              AND NOT EXISTS(SELECT 1 FROM whatsapp_group_observations g
                  WHERE g.account_scope=r.account_scope AND g.peer=r.peer AND g.expiration>0)
        )",
        [route.conversation],
        |row| row.get::<_, bool>(0),
    )?;
    if !allowed {
        return Err(Error::MissingReference);
    }
    Ok(())
}

// The v47 sidecar was admitted only for an authenticated primary mention
// of this held member in an ordinary text. Generic received texts lack that
// stronger proof, so even neighboring context projects only proven rows.
macro_rules! saved_mention_rows {
    () => {
        "SELECT m.id,m.created_ms,m.body,i.event_key,a.actor,x.own_key
           FROM candidates c
           CROSS JOIN messages m
           CROSS JOIN whatsapp_received_group_mentions h
           CROSS JOIN inbound_events i
           CROSS JOIN whatsapp_group_authors a
           CROSS JOIN whatsapp_message_references x
          WHERE m.id=c.id AND m.conversation_id=:chat
            AND h.message_id=m.id AND h.conversation_id=m.conversation_id
            AND i.message_id=m.id AND i.stream_key=:stream AND i.sequence>0
            AND length(i.event_key)=64 AND i.event_key NOT GLOB '*[^0-9a-f]*'
            AND i.event_key GLOB '*[1-9a-f]*'
            AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence
            AND m.created_ms>0 AND m.created_ms<:utc_limit AND m.reply_message_id IS NULL
            AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
            AND instr(CAST(m.body AS BLOB),x'00')=0
            AND a.message_id=m.id AND a.conversation_id=m.conversation_id
            AND length(a.actor)=32 AND a.actor<>zeroblob(32)
            AND x.message_id=m.id AND x.conversation_id=m.conversation_id
            AND length(x.own_key)=32 AND x.own_key<>zeroblob(32)
            AND x.forwarded=0 AND x.quote_kind IS NULL AND x.quote_key IS NULL
            AND NOT EXISTS(SELECT 1 FROM whatsapp_message_references y
                WHERE y.conversation_id=m.conversation_id AND y.own_key=x.own_key AND y.message_id<>m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle s WHERE s.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me f WHERE f.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM message_images z WHERE z.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments z WHERE z.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls z WHERE z.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations z WHERE z.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_received_link_previews z WHERE z.message_id=m.id)"
    };
}

const SAVED_MENTIONS: &str = concat!(
    "WITH candidates AS MATERIALIZED (
        SELECT id FROM messages INDEXED BY messages_conversation_timeline
         WHERE conversation_id=:chat AND id<=:through ORDER BY id DESC LIMIT :scan
    ) ",
    saved_mention_rows!(),
    " ORDER BY m.id DESC LIMIT :take",
);

const SAVED_MENTION_CONTEXT: &str = concat!(
    "WITH older AS (
        SELECT id FROM messages INDEXED BY messages_conversation_timeline
         WHERE conversation_id=:chat AND id<:anchor ORDER BY id DESC LIMIT :radius
    ), newer AS (
        SELECT id FROM messages INDEXED BY messages_conversation_timeline
         WHERE conversation_id=:chat AND id>:anchor AND id<=:through ORDER BY id ASC LIMIT :radius
    ), candidates AS MATERIALIZED (
        SELECT id FROM older UNION ALL SELECT :anchor UNION ALL SELECT id FROM newer
    ) ",
    saved_mention_rows!(),
    " ORDER BY m.id ASC",
);

struct Stored {
    message: MessageId,
    created_ms: i64,
    body: String,
    event: String,
    author: Scope,
    identity: Scope,
}

impl Stored {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            message: row.get(0)?,
            created_ms: row.get(1)?,
            body: row.get(2)?,
            event: row.get(3)?,
            author: row.get(4)?,
            identity: row.get(5)?,
        })
    }

    fn project(self, profile: [u8; 16], route: Route, through: MessageId) -> Result<SavedMention> {
        let event = opaque_event(&self.event).ok_or(Error::InboundLedger)?;
        if !(1..=through).contains(&self.message)
            || !(1..UTC_LIMIT_MS).contains(&self.created_ms)
            || self.body.trim().is_empty()
            || self.body.len() > crate::MAX_MESSAGE_TEXT_BYTES
            || self.body.contains('\0')
        {
            return Err(Error::InboundLedger);
        }
        Ok(SavedMention {
            choice: Choice {
                profile,
                route,
                message: self.message,
                through,
                created_ms: self.created_ms,
                event,
                author: self.author,
                identity: self.identity,
                body_digest: Sha256::digest(self.body.as_bytes()).into(),
            },
            body: self.body,
            created_ms: self.created_ms,
        })
    }
}

impl Store {
    pub(crate) fn whatsapp_saved_group_mentions(&self, route: Route) -> Result<Vec<SavedMention>> {
        validate_saved(route)?;
        let tx = self.conn.unchecked_transaction()?;
        attest_saved(&tx, route)?;
        let through = tx
            .query_row(
                "SELECT id FROM messages INDEXED BY messages_conversation_timeline
             WHERE conversation_id=?1 ORDER BY id DESC LIMIT 1",
                [route.conversation],
                |row| row.get::<_, MessageId>(0),
            )
            .optional()?;
        let rows = if let Some(through) = through.filter(|id| *id > 0) {
            let mut statement = tx.prepare_cached(SAVED_MENTIONS)?;
            let saved = statement.query_map(
                named_params! {
                    ":chat": route.conversation,
                    ":stream": stream_key(route),
                    ":through": through,
                    ":scan": RECENT_SCAN,
                    ":take": SAVED_LIMIT,
                    ":utc_limit": UTC_LIMIT_MS,
                },
                Stored::read,
            )?;
            saved
                .map(|row| row?.project(self.profile, route, through))
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        tx.commit()?;
        Ok(rows)
    }

    pub(crate) fn whatsapp_saved_group_mention_context(
        &self,
        route: Route,
        choice: Choice,
    ) -> Result<Vec<ContextRow>> {
        validate_context(route, choice)?;
        if choice.profile != self.profile {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        attest_saved(&tx, route)?;
        let mut selected = false;
        let rows = {
            let mut statement = tx.prepare_cached(SAVED_MENTION_CONTEXT)?;
            let nearby = statement.query_map(
                named_params! {
                    ":chat": route.conversation,
                    ":stream": stream_key(route),
                    ":anchor": choice.message,
                    ":through": choice.through,
                    ":radius": CONTEXT_RADIUS,
                    ":utc_limit": UTC_LIMIT_MS,
                },
                Stored::read,
            )?;
            let mut rows = Vec::new();
            for row in nearby {
                let mention = row?.project(self.profile, route, choice.through)?;
                let is_selected = mention.choice.message == choice.message;
                if is_selected && (selected || mention.choice != choice) {
                    return Err(Error::MissingReference);
                }
                selected |= is_selected;
                rows.push(ContextRow {
                    body: mention.body,
                    created_ms: mention.created_ms,
                    selected: is_selected,
                });
            }
            rows
        };
        if !selected {
            return Err(Error::MissingReference);
        }
        tx.commit()?;
        Ok(rows)
    }
}
