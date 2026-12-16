//! An exact authenticated account-private removal. Does not touch original
//! message/receipt bytes, read marks, outbox, or anyone else's visibility.
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::{ConversationId, Error, MessageId, Result};

use super::{Arrival, Change, Delta, Event, Scope, lower_hex};

pub(super) fn contains(conn: &Connection, chat: ConversationId, id: MessageId) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM whatsapp_removed_for_me WHERE conversation_id=?1 AND message_id=?2)",
        params![chat,id], |row|row.get(0))?)
}

fn retain(
    tx: &Transaction<'_>,
    chat: ConversationId,
    id: MessageId,
    key: &Scope,
    version: i64,
    indexed: Option<&str>,
) -> Result<Option<Delta>> {
    let inserted = tx.execute(
        "INSERT INTO whatsapp_removed_for_me(message_id,conversation_id,target,observed_ms)
         VALUES (?1,?2,?3,?4) ON CONFLICT(message_id) DO NOTHING",
        params![id, chat, key, version],
    )?;
    if inserted == 0 {
        return Ok(None);
    }
    if let Some(body) = indexed {
        crate::validate_message_text(body)?;
        tx.execute(
            "INSERT INTO message_fts(message_fts,rowid,body,chat_scope) VALUES('delete',?1,?2,?3)",
            params![id, body, format!("c{chat}")],
        )?;
    }
    Ok(Some(Delta {
        chat,
        message: id,
        change: Change::RemovedForMe,
    }))
}

pub(super) fn apply(tx: &Transaction<'_>, account: &Scope, event: &Event) -> Result<Option<Delta>> {
    // Plain linked intake only: do not let attachments, polls, groups,
    // outbound attempts or ambiguous references borrow this evidence.
    let stream = format!("/whatsapp-in/v1/{}", lower_hex(&event.peer));
    let mut query=tx.prepare_cached(
        "SELECT m.conversation_id,m.id,m.created_ms,l.kind,
            CASE WHEN l.kind=2 THEN NULL WHEN l.kind=1 THEN l.body ELSE m.body END
         FROM whatsapp_text_routes r
         JOIN whatsapp_message_references x ON x.conversation_id=r.conversation_id
         JOIN messages m ON m.conversation_id=x.conversation_id AND m.id=x.message_id
         JOIN inbound_events i ON i.message_id=m.id
         LEFT JOIN whatsapp_message_lifecycle l ON l.conversation_id=m.conversation_id AND l.message_id=m.id
         WHERE r.account_scope=?1 AND r.peer=?2 AND r.kind=0 AND x.own_key=?3
            AND i.stream_key=?4 AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence
            AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls p WHERE p.message_id=m.id)
         LIMIT 2")?;
    let mut rows = query.query(params![account, event.peer, event.target, stream])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let (chat, id, original_ms, kind, indexed) = (
        row.get::<_, ConversationId>(0)?,
        row.get::<_, MessageId>(1)?,
        row.get::<_, i64>(2)?,
        row.get::<_, Option<i64>>(3)?,
        row.get::<_, Option<String>>(4)?,
    );
    if rows.next()?.is_some()
        || original_ms <= 0
        || event.server_ms < original_ms
        || contains(tx, chat, id)?
    {
        return Ok(None);
    }
    if !matches!(
        (kind, &indexed),
        (Some(2), None) | (Some(1) | None, Some(_))
    ) {
        return Err(Error::InboundLedger);
    }
    retain(
        tx,
        chat,
        id,
        &event.target,
        event.server_ms,
        indexed.as_deref(),
    )
}

pub(super) fn on_arrival(
    tx: &Transaction<'_>,
    account: &Scope,
    peer: &Scope,
    row: &Arrival<'_>,
) -> Result<Option<Delta>> {
    let previous=tx.query_row(
        "SELECT h.observed_ms FROM whatsapp_removed_for_me h
         JOIN whatsapp_text_routes r ON r.conversation_id=h.conversation_id
         WHERE h.conversation_id=?1 AND h.target=?2 AND r.account_scope=?3 AND r.peer=?4 AND r.kind=0
         ORDER BY h.message_id LIMIT 1",
        params![row.chat,row.target,account,peer], |q|q.get::<_,i64>(0)).optional()?;
    if let Some(observed) = previous {
        // A replayed envelope that uses the same authenticated original
        // identity cannot restore the body or searchable terms.
        return retain(
            tx,
            row.chat,
            row.message,
            &row.target,
            observed,
            Some(row.body),
        );
    }
    Ok(None)
}
