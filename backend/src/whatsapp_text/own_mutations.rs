//! Authority for explicit mutations of exact, server-observed, app-authored
//! direct text. This Store never receives an SDK address or readable ID.
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{Attempt, Scope, message_marker};
use crate::{ConversationId, Error, MessageId, Result, Store};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Edit,
    DeleteForEveryone,
}

impl Kind {
    // Deliberately narrower than the pin's 20-minute default receive edit
    // window and 2.5-day sender-revoke base. Never spend receiver grace.
    const fn max_age_ms(self) -> i64 {
        match self {
            Self::Edit => 15 * 60 * 1000,
            Self::DeleteForEveryone => 48 * 60 * 60 * 1000,
        }
    }

    pub fn permits(self, created: i64, now: i64) -> bool {
        created > 0 && (0..self.max_age_ms()).contains(&now.saturating_sub(created))
    }
}

pub enum Action {
    Edit(String),
    DeleteForEveryone,
}

impl Action {
    fn kind(&self) -> Kind {
        match self {
            Self::Edit(_) => Kind::Edit,
            Self::DeleteForEveryone => Kind::DeleteForEveryone,
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if let Self::Edit(text) = self {
            crate::validate_message_text(text)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    account: Scope,
    chat: ConversationId,
    message: MessageId,
    attempt: Attempt,
    peer: Scope,
    key: Scope,
    revision: (i64, i64),
    kind: Kind,
}

impl Choice {
    pub fn target(self) -> Scope {
        self.key
    }
}

pub struct Review {
    pub choice: Choice,
    pub message: MessageId,
    pub body: String,
}

pub struct Authorized {
    pub peer: Scope,
    pub route: Vec<u8>,
    pub key: Scope,
    pub capsule: Vec<u8>,
    pub created_ms: i64,
    pub action: Action,
}

struct Found {
    choice: Choice,
    body: String,
    route: Vec<u8>,
    capsule: Vec<u8>,
    created_ms: i64,
}

fn clock() -> Result<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_millis()).ok())
        .ok_or(Error::Invalid("local clock"))
}

fn read(
    conn: &Connection,
    account: Scope,
    chat: ConversationId,
    message: MessageId,
    kind: Kind,
) -> Result<Found> {
    if account == [0; 32] || chat <= 0 || message <= 0 {
        return Err(Error::MissingReference);
    }
    let now = clock()?;
    let found = conn.query_row(
        "SELECT s.attempt,r.peer,r.route,b.message_key,t.capsule,
                m.created_ms,m.body,m.request_key,b.evidence,m.reply_message_id IS NOT NULL,
                l.kind,l.body,l.target,l.server_ms,l.authored_ms,t.held_server_ms,t.held_authored_ms
         FROM whatsapp_text_attempts s
         JOIN whatsapp_receipt_bindings b ON b.attempt=s.attempt
         JOIN whatsapp_own_targets t ON t.attempt=b.attempt
         JOIN whatsapp_text_routes r ON r.conversation_id=s.conversation_id
              AND r.account_scope=b.account_scope AND r.peer=b.peer AND r.kind=0
         JOIN messages m ON m.conversation_id=s.conversation_id AND m.id=s.message_id
         LEFT JOIN conversation_preferences p ON p.conversation_id=m.conversation_id
         LEFT JOIN whatsapp_message_lifecycle l ON l.conversation_id=m.conversation_id AND l.message_id=m.id
         WHERE r.account_scope=?1 AND m.conversation_id=?2 AND m.id=?3
            AND s.state IN (0,1) AND b.evidence BETWEEN 1 AND 3 AND coalesce(p.archived,0)=0
            AND NOT EXISTS (SELECT 1 FROM outbox o WHERE o.message_id=m.id)
            AND NOT EXISTS (SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)",
         params![account,chat,message], |row| {
            let attempt=row.get::<_,Attempt>(0)?;
            let peer=row.get::<_,Scope>(1)?;
            let route=row.get::<_,Vec<u8>>(2)?;
            let key=row.get::<_,Scope>(3)?;
            let capsule=row.get::<_,Vec<u8>>(4)?;
            let created_ms=row.get::<_,i64>(5)?;
            let original=row.get::<_,String>(6)?;
            let marker=row.get::<_,String>(7)?;
            let evidence=row.get::<_,i64>(8)?;
            let quoted=row.get::<_,bool>(9)?;
            let prior=row.get::<_,Option<i64>>(10)?;
            let body=row.get::<_,Option<String>>(11)?;
            let target=row.get::<_,Option<Scope>>(12)?;
            let server=row.get::<_,Option<i64>>(13)?;
            let authored=row.get::<_,Option<i64>>(14)?;
            let held=(row.get::<_,i64>(15)?,row.get::<_,i64>(16)?);
            Ok((attempt,peer,route,key,capsule,created_ms,original,marker,evidence,quoted,prior,body,target,server,authored,held))
        },
    ).optional()?.ok_or(Error::MissingReference)?;
    let (
        attempt,
        peer,
        route,
        key,
        capsule,
        created_ms,
        original,
        marker,
        evidence,
        quoted,
        prior,
        replacement,
        target,
        server,
        authored,
        held,
    ) = found;
    if !kind.permits(created_ms, now)
        || attempt == [0; 16]
        || peer == [0; 32]
        || key == [0; 32]
        || !(29..=96).contains(&route.len())
        || !(29..=156).contains(&capsule.len())
        || marker != message_marker(&attempt, evidence + 2)
        || (quoted && kind == Kind::Edit)
    {
        return Err(Error::MissingReference);
    }
    let (revision, body) = match (prior, replacement, target, server, authored) {
        (None, None, None, None, None) => ((0, 0), original),
        (Some(1), Some(body), Some(target), Some(server), Some(authored))
            if target == key && server > 0 && authored > 0 =>
        {
            ((server, authored), body)
        }
        _ => return Err(Error::MissingReference),
    };
    // A failed/missing handoff response doesn't grant the same unchanged
    // revision again, including after closing this Workspace and reopening.
    // The received time can fall on out-of-order authenticated envelopes,
    // so use the existing overlay's author-first monotonic order.
    if (held.1, held.0) >= (revision.1, revision.0) {
        return Err(Error::Conflict);
    }
    crate::validate_message_text(&body)?;
    Ok(Found {
        choice: Choice {
            account,
            chat,
            message,
            attempt,
            peer,
            key,
            revision,
            kind,
        },
        body,
        route,
        capsule,
        created_ms,
    })
}

impl Store {
    pub(crate) fn review_whatsapp_own(
        &self,
        account: Scope,
        chat: ConversationId,
        message: MessageId,
        kind: Kind,
    ) -> Result<Review> {
        let row = read(&self.conn, account, chat, message, kind)?;
        Ok(Review {
            choice: row.choice,
            message,
            body: row.body,
        })
    }

    pub(crate) fn authorize_whatsapp_own(
        &mut self,
        account: Scope,
        chat: ConversationId,
        reviewed: Choice,
        action: Action,
    ) -> Result<Authorized> {
        action.validate()?;
        if account != reviewed.account || chat != reviewed.chat || action.kind() != reviewed.kind {
            return Err(Error::MissingReference);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = read(&tx, account, chat, reviewed.message, reviewed.kind)?;
        if row.choice != reviewed || matches!(&action, Action::Edit(body) if body == &row.body) {
            return Err(Error::Conflict);
        }
        if tx.execute(
            "UPDATE whatsapp_own_targets SET held_server_ms=?2,held_authored_ms=?3
             WHERE attempt=?1 AND (held_authored_ms,held_server_ms) < (?3,?2)",
            params![reviewed.attempt, reviewed.revision.0, reviewed.revision.1],
        )? != 1
        {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        Ok(Authorized {
            peer: reviewed.peer,
            route: row.route,
            key: reviewed.key,
            capsule: row.capsule,
            created_ms: row.created_ms,
            action,
        })
    }
}
