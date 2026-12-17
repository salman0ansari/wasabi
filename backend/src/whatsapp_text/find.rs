//! In-chat search of this Workspace's exact saved linked history. No SDK,
//! history fetch, local read marker, or read receipt.
use rusqlite::{Connection, OptionalExtension, named_params, params};

use crate::{
    Delivery, Error, Message, MessageContext, MessageId, Result, SearchText, SearchVisibility,
    Store, VisibleSearchCursor, VisibleSearchText,
};

use super::{
    compose_drafts::{self, Route},
    lifecycle, lower_hex,
    relations::{self, Target, TargetKind},
};

pub const PAGE_SIZE: usize = 12;
const CONTEXT_RADIUS: usize = 8;
const DAY_MS: i64 = 86_400_000;
// First millisecond after the four-digit UTC calendar used by Studio.
const UTC_LIMIT_MS: i64 = 253_402_300_800_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct UtcDay(i64);

impl UtcDay {
    pub fn from_midnight_ms(utc_ms: i64) -> Option<Self> {
        ((0..UTC_LIMIT_MS).contains(&utc_ms) && utc_ms % DAY_MS == 0).then_some(Self(utc_ms))
    }

    pub fn contains(self, utc_ms: i64) -> bool {
        (self.0..self.0 + DAY_MS).contains(&utc_ms)
    }
}

#[derive(Clone, Copy)]
pub struct Cursor {
    route: Route,
    kind: CursorKind,
}

#[derive(Clone, Copy)]
enum CursorKind {
    Words(VisibleSearchCursor),
    GroupSender {
        profile: [u8; 16],
        source: MessageId,
        proof: GroupSenderProof,
        through: MessageId,
    },
}

pub struct Page {
    pub rows: Vec<Message>,
    pub next: Option<Cursor>,
}

pub(crate) fn validate(route: Route, query: &str, cursor: Option<Cursor>) -> Result<()> {
    route.validate()?;
    SearchText {
        query,
        conversation: Some(route.conversation),
        before: None,
        limit: PAGE_SIZE,
    }
    .validate()?;
    if cursor
        .is_some_and(|cursor| cursor.route != route || !matches!(cursor.kind, CursorKind::Words(_)))
    {
        return Err(Error::Invalid("linked Find cursor scope"));
    }
    Ok(())
}

fn visibility(route: Route) -> SearchVisibility {
    if route.group {
        SearchVisibility::WhatsAppGroups
    } else {
        SearchVisibility::WhatsAppDirect
    }
}

pub(super) fn stream_key(route: Route) -> String {
    format!(
        "{}/{}",
        if route.group {
            "/whatsapp-group-in/v1"
        } else {
            "/whatsapp-in/v1"
        },
        lower_hex(&route.peer)
    )
}

// Keep the date seek and row/context reads on the same provenance
// predicate. Existing text/quote views keep their previous kind mask;
// date navigation can anchor a saved ordinary location too, without its
// coordinates. Nothing on these paths turns a local outbox row into a link.
macro_rules! linked_saved_row {
    () => {
        "NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
          AND (
            (i.stream_key=:stream AND length(i.event_key)=64
              AND i.event_key NOT GLOB '*[^0-9a-f]*' AND i.event_key GLOB '*[1-9a-f]*'
              AND (m.request_key IN ('/inbound/' || i.stream_key || '/' || i.sequence,
                   '/inbound/' || i.stream_key || '/' || i.sequence || '/attachment',
                   '/inbound/' || i.stream_key || '/' || i.sequence || '/poll')
                   OR (:locations AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/location')))
            OR (i.message_id IS NULL AND :own
                AND m.request_key GLOB '/whatsapp-self/v1/*' AND length(m.request_key)=82
                AND substr(m.request_key,19) NOT GLOB '*[^0-9a-f]*'
                AND substr(m.request_key,19) GLOB '*[1-9a-f]*')
            OR (i.message_id IS NULL AND :device_echo AND EXISTS(
                SELECT 1 FROM whatsapp_direct_device_echoes e
                WHERE e.message_id=m.id AND e.conversation_id=:chat AND e.account_scope=:account
                  AND :peer IN (e.pn_peer,e.lid_peer)
                  AND m.request_key=('/whatsapp-device-out/v1/' || lower(hex(e.pn_key)))))
            OR (i.message_id IS NULL AND :group_echo AND EXISTS(
                SELECT 1 FROM whatsapp_group_device_echoes e
                WHERE e.message_id=m.id AND e.conversation_id=:chat AND e.account_scope=:account
                  AND e.peer=:peer AND m.request_key=('/whatsapp-group-device-out/v1/' || lower(hex(e.message_key)))))
            OR (i.message_id IS NULL AND EXISTS(
                SELECT 1 FROM whatsapp_text_attempts s
                WHERE s.conversation_id=:chat AND s.message_id=m.id
                  AND m.request_key GLOB ('/whatsapp-out/v1/' || lower(hex(s.attempt)) || '/[0-5]')
            ))
          )"
    };
}

// The chat route is re-attested on the same SQLite read snapshot before
// handing out a selected target or adjacent history row.
pub(super) fn linked_row(
    conn: &Connection,
    route: Route,
    stream: &str,
    message: MessageId,
) -> Result<bool> {
    linked_row_with_locations(conn, route, stream, message, false)
}

fn linked_row_with_locations(
    conn: &Connection,
    route: Route,
    stream: &str,
    message: MessageId,
    locations: bool,
) -> Result<bool> {
    let mut statement = conn.prepare_cached(concat!(
        "SELECT EXISTS(
            SELECT 1 FROM messages m
            LEFT JOIN inbound_events i ON i.message_id=m.id
            WHERE m.conversation_id=:chat AND m.id=:message AND ",
        linked_saved_row!(),
        ")"
    ))?;
    Ok(statement.query_row(
        named_params! {
            ":chat": route.conversation,
            ":message": message,
            ":stream": stream,
            ":locations": locations,
            ":own": !route.group && route.peer == route.account,
            ":device_echo": !route.group && route.peer != route.account,
            ":group_echo": route.group && route.peer != route.account,
            ":account": route.account,
            ":peer": route.peer,
        },
        |row| row.get(0),
    )?)
}

const SENDER_SCAN: usize = 192;

#[derive(Clone, Copy, PartialEq, Eq)]
struct GroupSenderProof {
    author: super::Scope,
    event: super::Scope,
    created_ms: i64,
}

/// Separate from words: a cursor cannot change its source message, author,
/// owning database or chat, or reinterpret one kind of Find as the other.
pub(crate) fn validate_group_sender(
    route: Route,
    source: MessageId,
    cursor: Option<Cursor>,
) -> Result<()> {
    route.validate()?;
    if !route.group
        || source <= 0
        || cursor.is_some_and(|cursor| {
            cursor.route != route
                || !matches!(cursor.kind, CursorKind::GroupSender {
                    source: original, through, ..
                } if original == source && through > 0)
        })
    {
        return Err(Error::MissingReference);
    }
    Ok(())
}

// Only an original ordinary text and its recorded group author can grant
// this view. Never match display names or equate two addressing modes.
macro_rules! exact_sender_row {
    () => {
        "i.stream_key=:stream AND length(i.event_key)=64
          AND i.event_key NOT GLOB '*[^0-9a-f]*' AND i.event_key GLOB '*[1-9a-f]*'
          AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence
          AND m.created_ms>0 AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
          AND length(a.actor)=32 AND a.actor<>zeroblob(32)
          AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
          AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
             WHERE l.message_id=m.id)
          AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me h WHERE h.message_id=m.id)
          AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments v WHERE v.message_id=m.id)
          AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls p WHERE p.message_id=m.id)
          AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations s WHERE s.message_id=m.id)"
    };
}

fn group_sender_proof(
    conn: &Connection,
    route: Route,
    stream: &str,
    message: MessageId,
) -> Result<Option<GroupSenderProof>> {
    let row = conn.query_row(
        concat!(
            "SELECT a.actor,i.event_key,m.created_ms
             FROM messages m
             JOIN whatsapp_group_authors a ON a.message_id=m.id AND a.conversation_id=m.conversation_id
             JOIN inbound_events i ON i.message_id=m.id
             WHERE m.conversation_id=:chat AND m.id=:message AND ",
            exact_sender_row!(),
        ),
        named_params! {":chat":route.conversation, ":message":message, ":stream":stream},
        |row| Ok((row.get::<_,super::Scope>(0)?, row.get::<_,String>(1)?, row.get(2)?)),
    ).optional()?;
    row.map(|(author, event, created_ms)| {
        let event = super::media::opaque_event(&event).ok_or(Error::InboundLedger)?;
        Ok(GroupSenderProof {
            author,
            event,
            created_ms,
        })
    })
    .transpose()
}

const GROUP_SENDER_SCAN_EDGE: &str =
    "SELECT id FROM messages INDEXED BY messages_conversation_timeline
     WHERE conversation_id=?1 AND id<=?2 ORDER BY id DESC LIMIT 1 OFFSET ?3";

// Materialize only the bounded exact-chat ID range before joining the
// author and inbound ledger. Sparse senders cannot cause an unbounded scan.
const GROUP_SENDER_PAGE: &str = concat!(
    "WITH candidates AS MATERIALIZED(
        SELECT id FROM messages INDEXED BY messages_conversation_timeline
        WHERE conversation_id=:chat AND id<=:through AND id>:floor
        ORDER BY id DESC
     )
     SELECT m.id FROM candidates c
     CROSS JOIN messages m
     CROSS JOIN whatsapp_group_authors a
     CROSS JOIN inbound_events i
     WHERE m.id=c.id AND a.message_id=m.id AND a.conversation_id=m.conversation_id
       AND i.message_id=m.id AND a.actor=:author AND ",
    exact_sender_row!(),
    " ORDER BY m.id DESC LIMIT :limit",
);

pub(crate) fn validate_quote_jump(
    route: Route,
    source: MessageId,
    target: MessageId,
) -> Result<()> {
    route.validate()?;
    if source <= 0 || target <= 0 || source == target {
        return Err(Error::MissingReference);
    }
    Ok(())
}

impl Store {
    /// Only the source's exact stored quote in this route grants an anchored
    /// view. Re-attest root, row ownership and reference in a single SQLite
    /// snapshot; neither selected text nor an embedded body is evidence.
    pub(crate) fn whatsapp_quote_context(
        &self,
        route: Route,
        source: MessageId,
        target: MessageId,
    ) -> Result<MessageContext> {
        validate_quote_jump(route, source, target)?;
        let tx = self.conn.unchecked_transaction()?;
        compose_drafts::current_route(&tx, route)?;
        let chat = route.conversation;
        let stream = stream_key(route);
        if !linked_row(&tx, route, &stream, source)?
            || !linked_row(&tx, route, &stream, target)?
            || lifecycle::revoked(&tx, chat, source)?
            || lifecycle::revoked(&tx, chat, target)?
        {
            return Err(Error::MissingReference);
        }
        let (incoming, local_anchor, kind, key) = tx.query_row(
            "SELECT i.message_id IS NOT NULL,m.reply_message_id,x.quote_kind,x.quote_key
               FROM messages m
               LEFT JOIN inbound_events i ON i.message_id=m.id
               LEFT JOIN whatsapp_message_references x ON x.conversation_id=m.conversation_id
                    AND x.message_id=m.id
               WHERE m.conversation_id=?1 AND m.id=?2",
            params![chat, source],
            |r| {
                Ok((
                    r.get::<_, bool>(0)?,
                    r.get::<_, Option<MessageId>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<super::Scope>>(3)?,
                ))
            },
        )?;
        let resolved = match (incoming, local_anchor, kind, key) {
            (true, None, Some(kind @ (1 | 2)), Some(key)) if key != [0; 32] => {
                let kind = if kind == 1 {
                    TargetKind::Incoming
                } else {
                    TargetKind::Outgoing
                };
                relations::resolve(&tx, chat, &route.account, Target { kind, key })?
            }
            // For an app-authored reply this reference was saved with its
            // exact one-shot attempt, before any handoff to the SDK.
            (false, Some(saved), None, None) => Some(saved),
            _ => None,
        };
        if resolved != Some(target) {
            return Err(Error::MissingReference);
        }
        let window = self.scoped_linked_context(&tx, route, &stream, target, false)?;
        tx.commit()?;
        Ok(window)
    }

    /// Find the first intact saved linked row on an exact UTC day. No
    /// adjacent-day fallback; query at most one chat's indexed UTC range.
    /// The anchor and bounded context come from the same read transaction.
    pub(crate) fn whatsapp_date_context(
        &self,
        route: Route,
        day: UtcDay,
    ) -> Result<Option<MessageContext>> {
        route.validate()?;
        let tx = self.conn.unchecked_transaction()?;
        compose_drafts::current_route(&tx, route)?;
        let stream = stream_key(route);
        let target = tx
            .query_row(
                concat!(
                    "SELECT m.id FROM messages m INDEXED BY messages_conversation_created
                 LEFT JOIN inbound_events i ON i.message_id=m.id
                 WHERE m.conversation_id=:chat AND m.created_ms>=:start AND m.created_ms<:end
                   AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
                     WHERE l.conversation_id=m.conversation_id AND l.message_id=m.id AND l.kind=2)
                   AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me h
                     WHERE h.conversation_id=m.conversation_id AND h.message_id=m.id)
                   AND ",
                    linked_saved_row!(),
                    " ORDER BY m.created_ms, m.id LIMIT 1",
                ),
                named_params! {
                    ":chat": route.conversation,
                    ":start": day.0,
                    ":end": day.0 + DAY_MS,
                    ":stream": stream,
                    ":locations": true,
                    ":own": !route.group && route.peer == route.account,
                    ":device_echo": !route.group && route.peer != route.account,
                    ":group_echo": route.group && route.peer != route.account,
                    ":account": route.account,
                    ":peer": route.peer,
                },
                |row| row.get(0),
            )
            .optional()?;
        let context = if let Some(target) = target {
            let result = self.scoped_linked_context(&tx, route, &stream, target, true)?;
            if !result
                .rows
                .iter()
                .any(|row| row.id == target && day.contains(row.created_ms))
            {
                return Err(Error::InboundLedger);
            }
            Some(result)
        } else {
            None
        };
        tx.commit()?;
        Ok(context)
    }

    pub(crate) fn whatsapp_group_sender_page(
        &self,
        route: Route,
        source: MessageId,
        cursor: Option<Cursor>,
    ) -> Result<Page> {
        validate_group_sender(route, source, cursor)?;
        let tx = self.conn.unchecked_transaction()?;
        compose_drafts::current_route(&tx, route)?;
        let stream = stream_key(route);
        let proof =
            group_sender_proof(&tx, route, &stream, source)?.ok_or(Error::MissingReference)?;
        let through = match cursor.map(|cursor| cursor.kind) {
            None => i64::MAX,
            Some(CursorKind::GroupSender {
                profile,
                proof: expected,
                through,
                ..
            }) if profile == self.profile && expected == proof => through,
            Some(_) => return Err(Error::MissingReference),
        };
        let mut next = tx
            .query_row(
                GROUP_SENDER_SCAN_EDGE,
                params![route.conversation, through, SENDER_SCAN],
                |row| row.get::<_, MessageId>(0),
            )
            .optional()?;
        if next.is_some_and(|id| id <= 0 || id > through) {
            return Err(Error::InboundLedger);
        }
        let floor = next.unwrap_or(0);
        let ids = {
            let mut statement = tx.prepare_cached(GROUP_SENDER_PAGE)?;
            let found = statement.query_map(
                named_params! {
                    ":chat": route.conversation,
                    ":through": through,
                    ":floor": floor,
                    ":stream": &stream,
                    ":author": proof.author,
                    ":limit": PAGE_SIZE + 1,
                },
                |row| row.get::<_, MessageId>(0),
            )?;
            found.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut rows = Vec::with_capacity(ids.len().min(PAGE_SIZE));
        for id in ids {
            if id <= floor || id > through {
                return Err(Error::InboundLedger);
            }
            if rows.len() == PAGE_SIZE {
                next = Some(id); // First unchecked match; the cursor is inclusive.
                break;
            }
            let mut one = self.context_around(route.conversation, id, 0)?;
            let row = one
                .rows
                .pop()
                .filter(|row| {
                    row.id == id
                        && row.conversation == route.conversation
                        && !row.revoked_on_whatsapp
                        && row.delivery == Delivery::WhatsAppGroupReceived
                        && row
                            .group_author
                            .as_ref()
                            .is_some_and(|author| author.actor == proof.author)
                })
                .ok_or(Error::InboundLedger)?;
            rows.push(row);
        }
        tx.commit()?;
        Ok(Page {
            rows,
            next: next.map(|through| Cursor {
                route,
                kind: CursorKind::GroupSender {
                    profile: self.profile,
                    source,
                    proof,
                    through,
                },
            }),
        })
    }

    pub(crate) fn whatsapp_group_sender_context(
        &self,
        route: Route,
        source: MessageId,
        target: MessageId,
    ) -> Result<MessageContext> {
        validate_group_sender(route, source, None)?;
        if target <= 0 {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        compose_drafts::current_route(&tx, route)?;
        let stream = stream_key(route);
        let source =
            group_sender_proof(&tx, route, &stream, source)?.ok_or(Error::MissingReference)?;
        let selected = group_sender_proof(&tx, route, &stream, target)?
            .filter(|proof| proof.author == source.author)
            .ok_or(Error::MissingReference)?;
        let mut window = self.scoped_linked_context(&tx, route, &stream, target, false)?;
        let mut rows = Vec::with_capacity(window.rows.len());
        for row in window.rows {
            if row.delivery == Delivery::WhatsAppGroupReceived
                && !row.revoked_on_whatsapp
                && group_sender_proof(&tx, route, &stream, row.id)?.is_some()
            {
                rows.push(row);
            }
        }
        if !rows
            .iter()
            .any(|row| row.id == target && row.created_ms == selected.created_ms)
        {
            return Err(Error::MissingReference);
        }
        window.rows = rows;
        tx.commit()?;
        Ok(window)
    }

    pub(crate) fn whatsapp_find_page(
        &self,
        route: Route,
        query: &str,
        cursor: Option<Cursor>,
    ) -> Result<Page> {
        validate(route, query, cursor)?;
        let tx = self.conn.unchecked_transaction()?;
        compose_drafts::current_route(&tx, route)?;
        let page = self.search_visible_messages(VisibleSearchText {
            query,
            visibility: visibility(route),
            conversation: Some(route.conversation),
            before: cursor.and_then(|cursor| match cursor.kind {
                CursorKind::Words(search) => Some(search),
                CursorKind::GroupSender { .. } => None,
            }),
            limit: PAGE_SIZE,
        })?;
        let stream = stream_key(route);
        let mut rows = Vec::with_capacity(page.rows.len());
        for row in page.rows {
            if row.conversation != route.conversation || row.id <= 0 {
                return Err(Error::InboundLedger);
            }
            if linked_row(&tx, route, &stream, row.id)? {
                rows.push(row);
            }
        }
        tx.commit()?;
        Ok(Page {
            rows,
            next: page.next.map(|search| Cursor {
                route,
                kind: CursorKind::Words(search),
            }),
        })
    }

    pub(crate) fn whatsapp_find_context(
        &self,
        route: Route,
        query: &str,
        target: MessageId,
    ) -> Result<MessageContext> {
        validate(route, query, None)?;
        if target <= 0 {
            return Err(Error::Invalid("linked Find target"));
        }
        let terms = crate::search::expression(query, Some(route.conversation))
            .ok_or(Error::MissingReference)?;
        let tx = self.conn.unchecked_transaction()?;
        compose_drafts::current_route(&tx, route)?;
        let stream = stream_key(route);
        let still_matches: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM message_fts WHERE message_fts MATCH ?1 AND rowid=?2)
                    AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle
                        WHERE conversation_id=?3 AND message_id=?2 AND kind=2)",
            params![terms, target, route.conversation],
            |row| row.get(0),
        )?;
        if !still_matches || !linked_row(&tx, route, &stream, target)? {
            return Err(Error::MissingReference);
        }
        let window = self.scoped_linked_context(&tx, route, &stream, target, false)?;
        tx.commit()?;
        Ok(window)
    }

    fn scoped_linked_context(
        &self,
        conn: &Connection,
        route: Route,
        stream: &str,
        target: MessageId,
        locations: bool,
    ) -> Result<MessageContext> {
        let context = self.context_around(route.conversation, target, CONTEXT_RADIUS)?;
        let mut rows = Vec::with_capacity(context.rows.len());
        for row in context.rows {
            if row.conversation != route.conversation || row.id <= 0 {
                return Err(Error::InboundLedger);
            }
            if linked_row_with_locations(conn, route, stream, row.id, locations)? {
                rows.push(row);
            }
        }
        if context.anchor != target
            || !rows
                .iter()
                .any(|row| row.id == target && !row.revoked_on_whatsapp)
        {
            return Err(Error::MissingReference);
        }
        Ok(MessageContext {
            anchor: target,
            rows,
        })
    }
}
