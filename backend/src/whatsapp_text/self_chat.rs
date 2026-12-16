//! Stored account-owned text, not a received peer message or an outbox
//! delivery. The existing route and send-id ledgers are authoritative.
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use super::{
    Attempt, LinkedChat, LinkedText, Scope, lifecycle, lower_hex, message_marker, persist_route,
};
use crate::{ConversationId, Error, MessageId, Result, Store};

pub(super) const TITLE: &str = "Message yourself";

pub(crate) fn valid_route(scope: Scope, capsule: &[u8]) -> bool {
    scope != [0; 32] && (29..=96).contains(&capsule.len())
}

pub(super) fn marker(key: &Scope) -> String {
    format!("/whatsapp-self/v1/{}", lower_hex(key))
}

pub(super) struct Echo {
    pub(super) chat: ConversationId,
    pub(super) message: MessageId,
    pub(super) created_ms: i64,
    pub(super) body: String,
}

pub(super) fn lookup(tx: &Transaction<'_>, account: &Scope, key: &Scope) -> Result<Option<Echo>> {
    let found = tx
        .query_row(
            "SELECT m.conversation_id,m.id,m.created_ms,
                CASE WHEN length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384 THEN m.body END,
                r.account_scope=?1 AND r.peer=?1 AND r.kind=0 AND c.label=?3
                  AND m.reply_message_id IS NULL
                  AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
                  AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
         FROM messages m LEFT JOIN whatsapp_text_routes r ON r.conversation_id=m.conversation_id
         LEFT JOIN conversations c ON c.id=m.conversation_id
         WHERE m.request_key=?2",
            params![account, marker(key), TITLE],
            |row| {
                Ok((
                    row.get::<_, ConversationId>(0)?,
                    row.get::<_, MessageId>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<bool>>(4)?,
                ))
            },
        )
        .optional()?;
    match found {
        Some((chat, message, created_ms, Some(body), Some(true)))
            if chat > 0 && message > 0 && created_ms > 0 =>
        {
            Ok(Some(Echo {
                chat,
                message,
                created_ms,
                body,
            }))
        }
        Some(_) => Err(Error::InboundLedger),
        None => Ok(None),
    }
}

// The globally unique request_key contains only an opaque account/route/stanza
// digest. Studio's own send reserves that same digest in its existing
// binding before the worker may submit. Adopt the existing row in that case;
// no body/timestamp matching can identify (or merge) two distinct stanzas.
pub(super) fn record(
    tx: &Transaction<'_>,
    account: &Scope,
    row: LinkedText,
) -> Result<Option<(LinkedChat, Option<lifecycle::Delta>)>> {
    if let Some(prior) = lookup(tx, account, &row.event)? {
        if prior.body != row.body {
            return Err(Error::Conflict);
        }
        return Ok(None);
    }
    let chat = persist_route(tx, account, account, TITLE, &row.route, false)?;
    let binding = tx
        .query_row(
            "SELECT m.id,s.attempt,s.state,b.evidence,
                CASE WHEN length(m.request_key)<=82 THEN m.request_key END,
                CASE WHEN length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384 THEN m.body END,
                s.conversation_id=?3 AND m.conversation_id=?3 AND m.reply_message_id IS NULL
                  AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
                  AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
         FROM whatsapp_receipt_bindings b
         LEFT JOIN whatsapp_text_attempts s ON s.attempt=b.attempt
         LEFT JOIN messages m ON m.id=s.message_id AND m.conversation_id=s.conversation_id
         WHERE b.account_scope=?1 AND b.peer=?1 AND b.message_key=?2",
            params![account, row.event, chat.conversation],
            |r| {
                Ok((
                    r.get::<_, MessageId>(0)?,
                    r.get::<_, Attempt>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, bool>(6)?,
                ))
            },
        )
        .optional()?;
    let saved = marker(&row.event);
    let message = if let Some((id, attempt, state, evidence, old, body, exact)) = binding {
        if id <= 0
            || attempt == [0; 16]
            || !exact
            || !matches!(state, 0 | 1)
            || evidence != 0
            || body.as_deref() != Some(row.body.as_str())
            || old.as_deref() != Some(message_marker(&attempt, state).as_str())
        {
            return Err(Error::Conflict);
        }
        if tx.execute(
            "UPDATE messages SET request_key=?3 WHERE conversation_id=?1 AND id=?2 AND request_key=?4",
            params![chat.conversation, id, saved, old],
        )? != 1 {
            return Err(Error::Conflict);
        }
        id
    } else {
        tx.execute(
            "INSERT INTO messages(conversation_id,request_key,body,created_ms) VALUES(?1,?2,?3,?4)",
            params![chat.conversation, saved, row.body, row.at_ms],
        )?;
        let id = tx.last_insert_rowid();
        crate::search::index_text(tx, id, chat.conversation, &row.body)?;
        id
    };
    let delta = lifecycle::on_self_arrival(tx, account, &row.event, chat.conversation, message)?;
    Ok(Some((chat, delta)))
}

impl Store {
    pub(crate) fn open_whatsapp_self_chat(
        &mut self,
        account: Scope,
        capsule: Vec<u8>,
    ) -> Result<LinkedChat> {
        if !valid_route(account, &capsule) {
            return Err(Error::MissingReference);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let chat = persist_route(&tx, &account, &account, TITLE, &capsule, false)?;
        let archived: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_preferences WHERE conversation_id=?1 AND archived=1)",
            [chat.conversation], |r| r.get(0)
        )?;
        if archived {
            return Err(Error::MissingReference);
        }
        tx.commit()?;
        Ok(chat)
    }
}
