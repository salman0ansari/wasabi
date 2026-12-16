use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::{Attempt, Scope, message_marker};
use crate::{ConversationId, Error, Result, Store};

pub const MAX_RECEIPTS: usize = 64;

#[derive(Clone, Copy)]
#[repr(i64)]
pub enum Evidence {
    Sent = 1,
    Delivered = 2,
    Read = 3,
    // The exact original group stanza was acknowledged by the server.
    // Neither participant delivery nor a group-wide read receipt.
    GroupAcknowledged = 4,
}

pub struct Receipt {
    pub peer: Scope,
    pub message_key: Scope,
    pub evidence: Evidence,
}

pub(crate) fn validate(scope: Scope, rows: &[Receipt]) -> Result<()> {
    if scope == [0; 32]
        || !(1..=MAX_RECEIPTS).contains(&rows.len())
        || rows
            .iter()
            .any(|row| row.peer == [0; 32] || row.message_key == [0; 32])
    {
        return Err(Error::Invalid("linked receipt batch"));
    }
    Ok(())
}

impl Store {
    pub(crate) fn bind_whatsapp_receipt(
        &mut self,
        scope: Scope,
        chat: ConversationId,
        attempt: Attempt,
        peer: Scope,
        key: Scope,
        capsule: Vec<u8>,
    ) -> Result<()> {
        if scope == [0; 32]
            || peer == [0; 32]
            || key == [0; 32]
            || attempt == [0; 16]
            || chat <= 0
            || !(29..=156).contains(&capsule.len())
        {
            return Err(Error::Invalid("linked receipt binding"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed=tx.execute(
            "INSERT INTO whatsapp_receipt_bindings(attempt,account_scope,peer,message_key)
             SELECT s.attempt,r.account_scope,r.peer,?5
             FROM whatsapp_text_attempts s JOIN whatsapp_text_routes r ON r.conversation_id=s.conversation_id
             JOIN messages m ON m.id=s.message_id AND m.conversation_id=s.conversation_id
             LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
             WHERE s.attempt=?1 AND s.conversation_id=?2 AND s.state=0
               AND r.account_scope=?3 AND r.peer=?4 AND coalesce(p.archived,0)=0
               AND m.request_key=?6
               AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
                    WHERE l.message_id=m.reply_message_id AND l.conversation_id=m.conversation_id)
             ON CONFLICT DO NOTHING",
            params![attempt,chat,scope,peer,key,message_marker(&attempt,0)],
        )?;
        if changed != 1 {
            return Err(Error::Conflict);
        }
        tx.execute(
            "INSERT INTO whatsapp_own_targets(attempt,capsule) VALUES(?1,?2)",
            params![attempt, capsule],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn apply_whatsapp_receipts(
        &mut self,
        scope: Scope,
        rows: Vec<Receipt>,
    ) -> Result<Vec<ConversationId>> {
        validate(scope, &rows)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut changed = std::collections::BTreeSet::new();
        for row in rows {
            let group = matches!(row.evidence, Evidence::GroupAcknowledged);
            let next = if group { 1 } else { row.evidence as i64 };
            let found = tx
                .query_row(
                    "SELECT s.attempt,s.conversation_id,s.message_id,s.state,b.evidence
                 FROM whatsapp_receipt_bindings b
                 JOIN whatsapp_text_attempts s ON s.attempt=b.attempt
                 JOIN whatsapp_text_routes r ON r.conversation_id=s.conversation_id
                    AND r.account_scope=b.account_scope AND r.peer=b.peer AND r.kind=?4
                 WHERE b.account_scope=?1 AND b.peer=?2 AND b.message_key=?3 AND s.state IN (0,1)
                    AND (r.kind=0 OR EXISTS(SELECT 1 FROM whatsapp_own_targets t WHERE t.attempt=b.attempt))",
                    params![scope, row.peer, row.message_key, group],
                    |r| {
                        Ok((
                            r.get::<_, Attempt>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    },
                )
                .optional()?;
            let Some((attempt, chat, message, state, old)) = found else {
                continue;
            };
            if next <= old {
                continue;
            }
            let prior = if old == 0 { state } else { old + 2 };
            if tx.execute(
                "UPDATE messages SET request_key=?3
                 WHERE id=?1 AND conversation_id=?2 AND request_key=?4",
                params![message,chat,message_marker(&attempt,next+2),message_marker(&attempt,prior)],
            )?!=1 || tx.execute(
                "UPDATE whatsapp_receipt_bindings SET evidence=?2 WHERE attempt=?1 AND evidence=?3",
                params![attempt,next,old],
            )?!=1 {return Err(Error::Conflict);}
            changed.insert(chat);
        }
        tx.commit()?;
        Ok(changed.into_iter().collect())
    }
}
