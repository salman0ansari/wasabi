//! Local route and already-known contact projection for an explicit group
//! metadata request. The roster and its fresh metadata aren't stored here.
use rusqlite::{Connection, OptionalExtension, params};

use super::{Scope, label_valid};
use crate::{ConversationId, Error, Result, Store};

pub const MAX_ROSTER_ROWS: usize = 64;

pub struct Target {
    pub peer: Scope,
    pub route: Vec<u8>,
}

fn group(conn: &Connection, scope: Scope, chat: ConversationId, peer: Scope) -> Result<Target> {
    if scope == [0; 32] || peer == [0; 32] || chat <= 0 {
        return Err(Error::MissingReference);
    }
    let route: Vec<u8> = conn
        .query_row(
            "SELECT r.route FROM whatsapp_text_routes r
         LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
         WHERE r.account_scope=?1 AND r.conversation_id=?2 AND r.peer=?3
               AND r.kind=1 AND coalesce(p.archived,0)=0",
            params![scope, chat, peer],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    if !(29..=96).contains(&route.len()) {
        return Err(Error::MissingReference);
    }
    Ok(Target { peer, route })
}

impl Store {
    pub(crate) fn whatsapp_group_details_target(
        &self,
        scope: Scope,
        chat: ConversationId,
        peer: Scope,
    ) -> Result<Target> {
        group(&self.conn, scope, chat, peer)
    }

    pub(crate) fn whatsapp_group_details_names(
        &self,
        scope: Scope,
        chat: ConversationId,
        peer: Scope,
        rows: Vec<Option<Scope>>,
    ) -> Result<Vec<Option<String>>> {
        if !(1..=MAX_ROSTER_ROWS).contains(&rows.len())
            || rows.iter().flatten().any(|key| *key == [0; 32])
        {
            return Err(Error::Invalid("linked roster names bound"));
        }
        let tx = self.conn.unchecked_transaction()?;
        group(&tx, scope, chat, peer)?;
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM whatsapp_contact_catalog_gaps WHERE account_scope=?1)",
            [scope],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(vec![None; rows.len()]);
        }
        let mut stmt = tx.prepare_cached(
            "SELECT label FROM whatsapp_contact_directory WHERE account_scope=?1 AND peer=?2
             AND label IS NOT NULL AND typeof(label)='text' AND length(CAST(label AS BLOB)) BETWEEN 1 AND 120",
        )?;
        let mut names = Vec::with_capacity(rows.len());
        for key in rows {
            let known = if let Some(key) = key {
                stmt.query_row(params![scope, key], |r| r.get::<_, String>(0))
                    .optional()?
                    .filter(|label| !label.is_empty() && label_valid(label))
            } else {
                None
            };
            names.push(known);
        }
        drop(stmt);
        tx.commit()?;
        Ok(names)
    }
}
