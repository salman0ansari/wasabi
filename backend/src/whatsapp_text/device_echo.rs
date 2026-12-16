//! Observed own-device direct text. Same SQLite transaction for exact
//! dedup, known route, stored history and any prior sender-revoke proof.
//! No new recipient, receipt, unread, or outbound message authority.
use rusqlite::{OptionalExtension, Transaction, params};

use super::{Attempt, LinkedChat, LinkedText, Scope, lifecycle, lower_hex, message_marker};
use crate::{ConversationId, Error, MessageId, Result};

type Key = (Scope, Scope);

#[derive(Clone, Copy)]
pub struct DirectEcho {
    pub lid: Option<(Scope, Scope)>,
    pub other_device: bool,
}

impl DirectEcho {
    pub(super) fn valid(self, account: &Scope, row: &LinkedText) -> bool {
        row.peer != *account
            && row.route.is_empty()
            && row.label.is_empty()
            && row.group_author.is_none()
            && row.attachment.is_none()
            && row.poll.is_none()
            && row.location.is_none()
            && row.link_preview.is_none()
            && row.reference.is_none()
            && self.lid.is_none_or(|(peer, key)| {
                peer != [0; 32]
                    && &peer != account
                    && peer != row.peer
                    && key != [0; 32]
                    && key != row.event
            })
    }
}

fn marker(key: &Scope) -> String {
    format!("/whatsapp-device-out/v1/{}", lower_hex(key))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Identity {
    pub(super) conversation: ConversationId,
    pub(super) message: MessageId,
    pub(super) pn: Key,
    pub(super) lid: Option<Key>,
}

fn identity(
    tx: &Transaction<'_>,
    scope: &Scope,
    (peer, key): &Key,
    lid: bool,
) -> Result<Option<Identity>> {
    let sql = if lid {
        "SELECT conversation_id,message_id,pn_peer,pn_key,lid_peer,lid_key
         FROM whatsapp_direct_device_echoes
         WHERE account_scope=?1 AND lid_peer=?2 AND lid_key=?3"
    } else {
        "SELECT conversation_id,message_id,pn_peer,pn_key,lid_peer,lid_key
         FROM whatsapp_direct_device_echoes
         WHERE account_scope=?1 AND pn_peer=?2 AND pn_key=?3"
    };
    let found = tx
        .prepare_cached(sql)?
        .query_row(params![scope, peer, key], |r| {
            Ok((
                r.get::<_, ConversationId>(0)?,
                r.get::<_, MessageId>(1)?,
                (r.get::<_, Scope>(2)?, r.get::<_, Scope>(3)?),
                r.get::<_, Option<Scope>>(4)?,
                r.get::<_, Option<Scope>>(5)?,
            ))
        })
        .optional()?;
    let Some((conversation, message, pn, lid_peer, lid_key)) = found else {
        return Ok(None);
    };
    let lid = match (lid_peer, lid_key) {
        (None, None) => None,
        (Some(peer), Some(key)) => Some((peer, key)),
        _ => return Err(Error::InboundLedger),
    };
    Ok(Some(Identity {
        conversation,
        message,
        pn,
        lid,
    }))
}

pub(super) fn lookup(tx: &Transaction<'_>, scope: &Scope, key: &Key) -> Result<Option<Identity>> {
    let a = identity(tx, scope, key, false)?;
    let b = identity(tx, scope, key, true)?;
    if a.is_some() && b.is_some() && a != b {
        return Err(Error::Conflict);
    }
    Ok(a.or(b))
}

struct Bound {
    chat: ConversationId,
    id: MessageId,
    body: String,
    eligible: bool,
}

fn reservation(tx: &Transaction<'_>, scope: &Scope, (peer, key): &Key) -> Result<Option<Bound>> {
    let found = tx
        .query_row(
            "SELECT s.conversation_id,m.id,s.attempt,s.state,b.evidence,m.request_key,
            CASE WHEN length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384 THEN m.body END,
            r.account_scope=b.account_scope AND r.peer=b.peer AND r.kind=0
                AND m.reply_message_id IS NULL
                AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
                AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
         FROM whatsapp_receipt_bindings b
         LEFT JOIN whatsapp_text_attempts s ON s.attempt=b.attempt
         LEFT JOIN whatsapp_text_routes r ON r.conversation_id=s.conversation_id
         LEFT JOIN messages m ON m.id=s.message_id AND m.conversation_id=s.conversation_id
         WHERE b.account_scope=?1 AND b.peer=?2 AND b.message_key=?3",
            params![scope, peer, key],
            |r| {
                Ok((
                    r.get::<_, ConversationId>(0)?,
                    r.get::<_, MessageId>(1)?,
                    r.get::<_, Attempt>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<bool>>(7)?,
                ))
            },
        )
        .optional()?;
    Ok(
        found.map(|(chat, id, attempt, state, evidence, saved, body, exact)| {
            let expected = if evidence > 0 { evidence + 2 } else { state };
            Bound {
                chat,
                id,
                body,
                eligible: exact == Some(true)
                    && chat > 0
                    && id > 0
                    && matches!(state, 0 | 1)
                    && (0..=3).contains(&evidence)
                    && saved == message_marker(&attempt, expected),
            }
        }),
    )
}

fn route(tx: &Transaction<'_>, scope: &Scope, peer: &Scope) -> Result<Option<LinkedChat>> {
    Ok(tx
        .prepare_cached(
            "SELECT r.conversation_id,c.label FROM whatsapp_text_routes r
         JOIN conversations c ON c.id=r.conversation_id
         WHERE r.account_scope=?1 AND r.peer=?2 AND r.kind=0",
        )?
        .query_row(params![scope, peer], |r| {
            Ok(LinkedChat {
                conversation: r.get(0)?,
                scope: *scope,
                peer: *peer,
                label: r.get(1)?,
                group: None,
            })
        })
        .optional()?)
}

pub(super) struct Original {
    pub(super) key: Scope,
    pub(super) body: String,
    pub(super) created_ms: i64,
}

pub(super) fn original(tx: &Transaction<'_>, scope: &Scope, exact: Identity) -> Result<Original> {
    let (peer, body, created_ms, request) = tx.query_row(
        "SELECT r.peer,CASE WHEN length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384 THEN m.body END,
                m.created_ms,m.request_key
         FROM messages m JOIN whatsapp_text_routes r ON r.conversation_id=m.conversation_id
         WHERE m.conversation_id=?1 AND m.id=?2 AND r.account_scope=?3 AND r.kind=0
           AND m.reply_message_id IS NULL
           AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)",
        params![exact.conversation,exact.message,scope],
        |r| Ok((r.get::<_,Scope>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?)),
    ).optional()?.ok_or(Error::InboundLedger)?;
    let route_key = if peer == exact.pn.0 {
        exact.pn
    } else {
        exact
            .lid
            .filter(|(candidate, _)| *candidate == peer)
            .ok_or(Error::InboundLedger)?
    };
    let key = if request == marker(&exact.pn.1) {
        exact.pn.1
    } else {
        let bound = reservation(tx, scope, &route_key)?.ok_or(Error::InboundLedger)?;
        if !bound.eligible || bound.chat != exact.conversation || bound.id != exact.message {
            return Err(Error::InboundLedger);
        }
        // Preserve the preexisting edit/revoke key on a Studio-owned row.
        route_key.1
    };
    Ok(Original {
        key,
        body,
        created_ms,
    })
}

pub(super) fn record(
    tx: &Transaction<'_>,
    scope: &Scope,
    row: LinkedText,
    echo: DirectEcho,
) -> Result<Option<(LinkedChat, Option<lifecycle::Delta>)>> {
    let pn = (row.peer, row.event);
    let prior = identity(tx, scope, &pn, false)?;
    if let Some(key) = echo.lid
        && identity(tx, scope, &key, true)?.is_some_and(|value| Some(value) != prior)
    {
        return Ok(None);
    }
    let lid = if let Some(saved) = prior.and_then(|id| id.lid) {
        if echo.lid.is_some_and(|live| live != saved) {
            return Ok(None);
        }
        Some(saved)
    } else {
        echo.lid
    };
    let b_pn = reservation(tx, scope, &pn)?;
    let b_lid = match lid {
        Some(key) => reservation(tx, scope, &key)?,
        None => None,
    };
    if b_pn.is_some() && b_lid.is_some() {
        return Ok(None); // Two existing attempts aren't permission to merge.
    }
    let reservation = b_pn.or(b_lid);
    if reservation
        .as_ref()
        .is_some_and(|b| !b.eligible || b.body != row.body)
    {
        return Ok(None);
    }
    let by_pn = route(tx, scope, &pn.0)?;
    let by_lid = match lid {
        Some((peer, _)) => route(tx, scope, &peer)?,
        None => None,
    };
    let selected = if let Some(bound) = reservation.as_ref() {
        [by_pn, by_lid]
            .into_iter()
            .flatten()
            .find(|chat| chat.conversation == bound.chat)
    } else if let Some(prior) = prior {
        [by_pn, by_lid]
            .into_iter()
            .flatten()
            .find(|chat| chat.conversation == prior.conversation)
    } else {
        match (by_pn, by_lid) {
            (Some(chat), None) | (None, Some(chat)) if echo.other_device => Some(chat),
            _ => None,
        }
    };
    let Some(chat) = selected else {
        return Ok(None);
    };
    if let Some(prior) = prior {
        if prior.conversation != chat.conversation
            || reservation.as_ref().is_some_and(|b| b.id != prior.message)
            || original(tx, scope, prior)?.body != row.body
        {
            return Ok(None);
        }
        if prior.lid == lid {
            return Ok(None);
        }
        let Some((peer, key)) = lid else {
            return Err(Error::InboundLedger);
        };
        if tx.execute(
            "UPDATE whatsapp_direct_device_echoes SET lid_peer=?4,lid_key=?5
             WHERE account_scope=?1 AND pn_peer=?2 AND pn_key=?3 AND lid_peer IS NULL",
            params![scope, pn.0, pn.1, peer, key],
        )? != 1
        {
            return Err(Error::InboundLedger);
        }
        let exact = Identity { lid, ..prior };
        let delta = lifecycle::on_device_echo(tx, scope, exact)?;
        return Ok(Some((chat, delta)));
    }
    let message = if let Some(bound) = reservation {
        // A different observed recipient/stanza may already own this exact
        // reservation. Decline before writing anything; never rebind it.
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM whatsapp_direct_device_echoes WHERE message_id=?1)",
            [bound.id],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        bound.id // Never rewrite the attempt, delivery markers or receipts.
    } else {
        tx.execute(
            "INSERT INTO messages(conversation_id,request_key,body,created_ms) VALUES(?1,?2,?3,?4)",
            params![chat.conversation, marker(&pn.1), row.body, row.at_ms],
        )?;
        let id = tx.last_insert_rowid();
        crate::search::index_text(tx, id, chat.conversation, &row.body)?;
        id
    };
    let exact = Identity {
        conversation: chat.conversation,
        message,
        pn,
        lid,
    };
    tx.execute(
        "INSERT INTO whatsapp_direct_device_echoes
         (message_id,conversation_id,account_scope,pn_peer,pn_key,lid_peer,lid_key)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            message,
            chat.conversation,
            scope,
            pn.0,
            pn.1,
            lid.map(|k| k.0),
            lid.map(|k| k.1)
        ],
    )?;
    let delta = lifecycle::on_device_echo(tx, scope, exact)?;
    Ok(Some((chat, delta)))
}
