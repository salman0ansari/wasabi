//! In-chat search of this Workspace's exact saved linked history. No SDK,
//! history fetch, local read marker, or read receipt.
use rusqlite::{Connection, params};

use crate::{
    Error, Message, MessageContext, MessageId, Result, SearchText, SearchVisibility, Store,
    VisibleSearchCursor, VisibleSearchText,
};

use super::{
    compose_drafts::{self, Route},
    lower_hex,
};

pub const PAGE_SIZE: usize = 12;
const CONTEXT_RADIUS: usize = 8;

#[derive(Clone, Copy)]
pub struct Cursor {
    route: Route,
    search: VisibleSearchCursor,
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
    if cursor.is_some_and(|cursor| cursor.route != route) {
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

fn stream_key(route: Route) -> String {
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

// Used before handing out any selected target or adjacent row. The chat
// route above this check is re-attested on the same SQLite read snapshot.
fn linked_row(conn: &Connection, route: Route, stream: &str, message: MessageId) -> Result<bool> {
    let mut statement = conn.prepare_cached(
        "SELECT EXISTS(
            SELECT 1 FROM messages m
            LEFT JOIN inbound_events i ON i.message_id=m.id
            WHERE m.conversation_id=?1 AND m.id=?2
              AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
              AND (
                (i.stream_key=?3 AND length(i.event_key)=64
                  AND i.event_key NOT GLOB '*[^0-9a-f]*' AND i.event_key GLOB '*[1-9a-f]*'
                  AND m.request_key IN ('/inbound/' || i.stream_key || '/' || i.sequence,
                     '/inbound/' || i.stream_key || '/' || i.sequence || '/attachment',
                     '/inbound/' || i.stream_key || '/' || i.sequence || '/poll'))
                OR (i.message_id IS NULL AND EXISTS(
                    SELECT 1 FROM whatsapp_text_attempts s
                    WHERE s.conversation_id=?1 AND s.message_id=m.id
                      AND m.request_key GLOB ('/whatsapp-out/v1/' || lower(hex(s.attempt)) || '/[0-5]')
                ))
              )
         )",
    )?;
    Ok(
        statement.query_row(params![route.conversation, message, stream], |row| {
            row.get(0)
        })?,
    )
}

impl Store {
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
            before: cursor.map(|cursor| cursor.search),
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
            next: page.next.map(|search| Cursor { route, search }),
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
        let context = self.context_around(route.conversation, target, CONTEXT_RADIUS)?;
        let mut rows = Vec::with_capacity(context.rows.len());
        for row in context.rows {
            if row.conversation != route.conversation || row.id <= 0 {
                return Err(Error::InboundLedger);
            }
            if linked_row(&tx, route, &stream, row.id)? {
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
        tx.commit()?;
        Ok(MessageContext {
            anchor: target,
            rows,
        })
    }
}
