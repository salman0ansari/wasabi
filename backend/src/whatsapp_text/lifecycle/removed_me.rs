//! An exact authenticated account-private removal. Does not touch original
//! message/receipt bytes, read marks, outbox, or anyone else's visibility.
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::{ConversationId, Error, MessageId, Result};

use super::{Arrival, Attempt, Change, Delta, Event, Scope, lower_hex, message_marker};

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
    // An exact already-saved original can be plain text or an ordinary
    // photo. Do not mask group, outgoing, unsupported or unknown rows.
    let stream = format!("/whatsapp-in/v1/{}", lower_hex(&event.peer));
    let mut query=tx.prepare_cached(
        "SELECT m.conversation_id,m.id,m.created_ms,l.kind,
            CASE WHEN l.kind=2 THEN NULL WHEN l.kind=1 THEN l.body
                 WHEN a.has_caption=0 THEN NULL ELSE m.body END,
            a.message_id IS NOT NULL
         FROM whatsapp_text_routes r
         JOIN whatsapp_message_references x ON x.conversation_id=r.conversation_id
         JOIN messages m ON m.conversation_id=x.conversation_id AND m.id=x.message_id
         JOIN inbound_events i ON i.message_id=m.id
         LEFT JOIN whatsapp_received_attachments a ON a.message_id=m.id AND a.conversation_id=m.conversation_id
         LEFT JOIN whatsapp_message_lifecycle l ON l.conversation_id=m.conversation_id AND l.message_id=m.id
         WHERE r.account_scope=?1 AND r.peer=?2 AND r.kind=0 AND x.own_key=?3
            AND i.stream_key=?4
            AND ((a.message_id IS NULL AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence)
                 OR (a.content_kind IN (1,2)
                   AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/attachment'))
            AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
            AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls p WHERE p.message_id=m.id)
         LIMIT 2")?;
    let mut rows = query.query(params![account, event.peer, event.target, stream])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let (chat, id, original_ms, kind, indexed, photo) = (
        row.get::<_, ConversationId>(0)?,
        row.get::<_, MessageId>(1)?,
        row.get::<_, i64>(2)?,
        row.get::<_, Option<i64>>(3)?,
        row.get::<_, Option<String>>(4)?,
        row.get::<_, bool>(5)?,
    );
    if rows.next()?.is_some()
        || original_ms <= 0
        || event.server_ms < original_ms
        || contains(tx, chat, id)?
    {
        return Ok(None);
    }
    if photo
        && (kind == Some(1)
            || crate::whatsapp_text::media::direct_photo_target(
                tx,
                account,
                &event.peer,
                chat,
                id,
            )? != Some(event.target))
    {
        return Ok(None);
    }
    if !matches!(
        (kind, &indexed),
        (Some(2), None) | (Some(1) | None, Some(_))
    ) && !(photo && kind.is_none() && indexed.is_none())
    {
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

/// From-me app state binds the receipt namespace, not inbound references
/// or own-device-only echoes. A local archive or an intervening edit cannot
/// make a positive exact removal keep exposing an otherwise eligible body.
pub(super) fn apply_own(
    tx: &Transaction<'_>,
    account: &Scope,
    event: &Event,
) -> Result<Option<Delta>> {
    let found = tx.query_row(
        "SELECT m.conversation_id,m.id,s.attempt,b.evidence,m.request_key,l.kind,
                l.target,CASE WHEN l.kind=1 THEN l.body ELSE m.body END
         FROM whatsapp_receipt_bindings b
         JOIN whatsapp_text_attempts s ON s.attempt=b.attempt
         JOIN whatsapp_own_targets t ON t.attempt=s.attempt
         JOIN whatsapp_text_routes r ON r.conversation_id=s.conversation_id
              AND r.account_scope=b.account_scope AND r.peer=b.peer
         JOIN messages m ON m.conversation_id=s.conversation_id AND m.id=s.message_id
         LEFT JOIN whatsapp_message_lifecycle l ON l.conversation_id=m.conversation_id AND l.message_id=m.id
         WHERE b.account_scope=?1 AND b.peer=?2 AND b.message_key=?3
           AND r.kind=0 AND r.peer<>r.account_scope AND b.evidence BETWEEN 1 AND 3
           AND s.state IN (0,1) AND m.created_ms>0 AND m.reply_message_id IS NULL
           AND length(t.capsule) BETWEEN 29 AND 156 AND length(m.request_key)<=82
           AND (l.kind IS NULL OR (l.kind=1 AND l.target=b.message_key))
           AND length(CAST(CASE WHEN l.kind=1 THEN l.body ELSE m.body END AS BLOB)) BETWEEN 1 AND 16384
           AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me d WHERE d.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_direct_device_echoes x WHERE x.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_link_previews u WHERE u.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls q WHERE q.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations g WHERE g.message_id=m.id)",
        params![account, event.peer, event.target], |row| Ok((
            row.get::<_,ConversationId>(0)?,row.get::<_,MessageId>(1)?,row.get::<_,Attempt>(2)?,
            row.get::<_,i64>(3)?,row.get::<_,String>(4)?,row.get::<_,Option<i64>>(5)?,
            row.get::<_,Option<Scope>>(6)?,row.get::<_,String>(7)?,
        )),
    ).optional()?;
    let Some((chat, id, attempt, evidence, marker, prior, target, body)) = found else {
        return Ok(None);
    };
    if attempt == [0; 16]
        || marker != message_marker(&attempt, evidence + 2)
        || !matches!(prior, None | Some(1))
        || target != prior.map(|_| event.target)
    {
        return Ok(None);
    }
    // No original-message timestamp is inferred from the local send clock.
    // The exact authenticated typed action supplies its own timestamp.
    retain(tx, chat, id, &event.target, event.server_ms, Some(&body))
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
            (row.media != Some(false)).then_some(row.body),
        );
    }
    Ok(None)
}
