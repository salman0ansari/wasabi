//! Local read-only history from a live own-device group text. This separate
//! exact identity never becomes a Studio send, receipt, author, or route.
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::{ConversationId, MessageId, Result};

use super::{LinkedChat, LinkedText, Scope, groups, lifecycle, lower_hex};

pub(super) fn valid(account: &Scope, row: &LinkedText, target: Scope) -> bool {
    row.peer != *account
        && target != [0; 32]
        && target != row.event
        && row.route.is_empty()
        && row.label.is_empty()
        && row.group_author.is_none()
        && row.attachment.is_none()
        && row.poll.is_none()
        && row.location.is_none()
        && row.link_preview.is_none()
        && row.reference.is_none()
}

fn marker(key: &Scope) -> String {
    format!("/whatsapp-group-device-out/v1/{}", lower_hex(key))
}

pub(super) fn has_stanza(
    conn: &Connection,
    scope: &Scope,
    peer: &Scope,
    key: &Scope,
) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM whatsapp_group_device_echoes
              WHERE account_scope=?1 AND peer=?2 AND message_key=?3)",
        params![scope, peer, key],
        |r| r.get(0),
    )?)
}

pub(super) fn known_group(conn: &Connection, scope: &Scope, peer: &Scope) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM whatsapp_text_routes WHERE account_scope=?1 AND peer=?2 AND kind=1)",
        params![scope, peer],
        |r| r.get(0),
    )?)
}

pub(super) struct Original {
    pub(super) conversation: ConversationId,
    pub(super) message: MessageId,
    pub(super) created_ms: i64,
    pub(super) body: String,
}

pub(super) fn original(
    tx: &Transaction<'_>,
    scope: &Scope,
    peer: &Scope,
    stanza: &Scope,
    authored: &Scope,
) -> Result<Option<Original>> {
    Ok(tx
        .query_row(
            "SELECT m.conversation_id,m.id,m.created_ms,m.body
           FROM whatsapp_group_device_echoes e
           JOIN whatsapp_text_routes r ON r.conversation_id=e.conversation_id
             AND r.account_scope=e.account_scope AND r.peer=e.peer AND r.kind=1
           JOIN messages m ON m.id=e.message_id AND m.conversation_id=e.conversation_id
           WHERE e.account_scope=?1 AND e.peer=?2 AND e.message_key=?3 AND e.authored_key=?4
             AND m.request_key=?5 AND m.reply_message_id IS NULL
             AND NOT EXISTS(SELECT 1 FROM whatsapp_text_attempts s WHERE s.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)",
            params![scope, peer, stanza, authored, marker(stanza)],
            |r| {
                Ok(Original {
                    conversation: r.get(0)?,
                    message: r.get(1)?,
                    created_ms: r.get(2)?,
                    body: r.get(3)?,
                })
            },
        )
        .optional()?)
}

pub(super) fn record(
    tx: &Transaction<'_>,
    scope: &Scope,
    row: LinkedText,
    authored_key: Scope,
) -> Result<Option<(LinkedChat, Option<lifecycle::Delta>)>> {
    let known = tx
        .prepare_cached(
            "SELECT r.conversation_id,c.label
           FROM whatsapp_text_routes r JOIN conversations c ON c.id=r.conversation_id
           LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
           WHERE r.account_scope=?1 AND r.peer=?2 AND r.kind=1 AND coalesce(p.archived,0)=0",
        )?
        .query_row(params![scope, row.peer], |r| {
            Ok((r.get::<_, ConversationId>(0)?, r.get::<_, String>(1)?))
        })
        .optional()?;
    let Some((conversation, label)) = known else {
        return Ok(None);
    };
    let facts = groups::facts(tx, scope, &row.peer)?;
    if facts.admin_posting == Some(true)
        || facts.disappearing_secs.is_some_and(|secs| secs > 0)
        || tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM whatsapp_receipt_bindings
                      WHERE account_scope=?1 AND peer=?2 AND message_key=?3)
                 OR EXISTS(SELECT 1 FROM whatsapp_group_device_echoes
                      WHERE account_scope=?1 AND peer=?2 AND message_key=?3)
                 OR EXISTS(SELECT 1 FROM whatsapp_group_device_echoes
                      WHERE account_scope=?1 AND peer=?2 AND authored_key=?4)
                 OR EXISTS(SELECT 1 FROM messages WHERE request_key=?5)",
            params![scope, row.peer, row.event, authored_key, marker(&row.event)],
            |r| r.get::<_, bool>(0),
        )?
    {
        // A Studio reservation always owns its own exact ID. Any collision,
        // replay or differing body is a no-op; never reconcile by matching text.
        return Ok(None);
    }
    tx.execute(
        "INSERT INTO messages(conversation_id,request_key,body,created_ms) VALUES(?1,?2,?3,?4)",
        params![conversation, marker(&row.event), row.body, row.at_ms],
    )?;
    let message = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO whatsapp_group_device_echoes
         (message_id,conversation_id,account_scope,peer,message_key,authored_key)
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            message,
            conversation,
            scope,
            row.peer,
            row.event,
            authored_key
        ],
    )?;
    crate::search::index_text(tx, message, conversation, &row.body)?;
    let delta = lifecycle::on_group_device_echo(
        tx,
        scope,
        &row.peer,
        lifecycle::Arrival {
            chat: conversation,
            message,
            target: authored_key,
            created_ms: row.at_ms,
            body: &row.body,
            media: None,
        },
    )?;
    Ok(Some((
        LinkedChat {
            conversation,
            scope: *scope,
            peer: row.peer,
            label,
            group: Some(facts),
        },
        delta,
    )))
}
