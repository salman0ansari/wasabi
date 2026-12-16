//! Restore an ordinary direct text only after an exact durable never-dispatched
//! result. The original attempt remains immutable and can never be sent again.
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use super::super::{
    Attempt, Scope,
    compose_drafts::{self, Route, Version},
    device_echo, message_marker,
};
use crate::{Error, MessageId, Result, Store};

#[derive(Clone, Copy)]
pub struct Candidate {
    profile: [u8; 16],
    route: Route,
    message: MessageId,
    attempt: Attempt,
}

impl Candidate {
    pub(super) fn new(
        profile: [u8; 16],
        route: Route,
        message: MessageId,
        attempt: Attempt,
    ) -> Self {
        Self {
            profile,
            route,
            message,
            attempt,
        }
    }

    pub fn route(self) -> Route {
        self.route
    }

    pub fn message(self) -> MessageId {
        self.message
    }

    pub(crate) fn validate(self) -> Result<()> {
        self.route.validate()?;
        if self.route.group
            || self.route.peer == self.route.account
            || self.message <= 0
            || self.attempt == [0; 16]
        {
            return Err(Error::MissingReference);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct Reviewed {
    source: Candidate,
    draft: Version,
    saved_ms: i64,
    text: [u8; 32],
}

impl Reviewed {
    pub fn route(self) -> Route {
        self.source.route
    }

    pub(crate) fn validate(self) -> Result<()> {
        self.source.validate()?;
        self.draft.validate()?;
        if self.draft.route() != self.source.route || self.saved_ms <= 0 {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

pub struct Preview {
    pub reviewed: Reviewed,
    pub body: String,
    pub saved_ms: i64,
}

pub enum Review {
    Ready(Box<Preview>),
    DraftExists,
}

pub enum Outcome {
    Restored,
    DraftChanged,
}

struct Original {
    body: String,
    saved_ms: i64,
}

fn original(tx: &Transaction<'_>, source: Candidate) -> Result<Original> {
    source.validate()?;
    let route = source.route;
    // State 2 is admitted only for a Dispatch that never entered the writer
    // queue, or a matching worker refusal before invoking the SDK send.
    // State 0/1, transport errors and receipt absence alone are not proof.
    // A zero-evidence binding may have been allocated during preparation.
    let (item, key) = tx.query_row(
        "SELECT m.body,m.created_ms,b.message_key FROM whatsapp_text_attempts s
         JOIN whatsapp_text_routes r ON r.conversation_id=s.conversation_id
         JOIN messages m ON m.conversation_id=s.conversation_id AND m.id=s.message_id
         LEFT JOIN whatsapp_receipt_bindings b ON b.attempt=s.attempt
         WHERE s.attempt=?1 AND m.id=?2 AND s.conversation_id=?3 AND s.state=2
           AND r.account_scope=?4 AND r.peer=?5 AND r.kind=0 AND r.peer<>r.account_scope
           AND m.request_key=?6 AND m.created_ms>0 AND m.reply_message_id IS NULL
           AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
           AND (b.attempt IS NULL OR (b.evidence=0 AND b.account_scope=r.account_scope AND b.peer=r.peer
                 AND length(b.message_key)=32 AND b.message_key<>zeroblob(32)))
           AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_direct_device_echoes x WHERE x.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls p WHERE p.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations g WHERE g.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_link_previews p WHERE p.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l WHERE l.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me d WHERE d.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_lifecycle_events e WHERE e.account_scope=r.account_scope
                AND e.peer=r.peer AND e.target=b.message_key AND e.group_chat=0)",
        params![
            source.attempt, source.message, route.conversation, route.account, route.peer,
            message_marker(&source.attempt, 2),
        ],
        |row| Ok((Original { body: row.get(0)?, saved_ms: row.get(1)? }, row.get::<_,Option<Scope>>(2)?)),
    ).optional()?.ok_or(Error::MissingReference)?;
    // A matching external observation is never ignored when deciding if the
    // local evidence still licenses restoring this exact source.
    if let Some(key) = key
        && device_echo::lookup(tx, &route.account, &(route.peer, key))?.is_some()
    {
        return Err(Error::Conflict);
    }
    crate::validate_message_text(&item.body)?;
    Ok(item)
}

fn text_key(body: &str) -> [u8; 32] {
    Sha256::digest(body.as_bytes()).into()
}

impl Store {
    pub(crate) fn review_never_dispatched(&self, source: Candidate) -> Result<Review> {
        source.validate()?;
        if source.profile != self.profile {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let review = match compose_drafts::empty_version(&tx, self.profile, source.route)? {
            Some(draft) => {
                let saved = original(&tx, source)?;
                Review::Ready(Box::new(Preview {
                    reviewed: Reviewed {
                        source,
                        draft,
                        saved_ms: saved.saved_ms,
                        text: text_key(&saved.body),
                    },
                    body: saved.body,
                    saved_ms: saved.saved_ms,
                }))
            }
            None => Review::DraftExists,
        };
        tx.commit()?;
        Ok(review)
    }

    pub(crate) fn restore_never_dispatched(&mut self, reviewed: Reviewed) -> Result<Outcome> {
        reviewed.validate()?;
        let source = reviewed.source;
        let profile = self.profile;
        if source.profile != profile {
            return Err(Error::MissingReference);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Re-check source and exact still-empty draft generation together.
        // The only write is the ordinary linked local draft; no attempt,
        // receipt, FTS, history, or local outbox is touched.
        let saved = original(&tx, source)?;
        if saved.saved_ms != reviewed.saved_ms || text_key(&saved.body) != reviewed.text {
            return Err(Error::Conflict);
        }
        if !compose_drafts::write_restored_body(&tx, profile, reviewed.draft, &saved.body)? {
            return Ok(Outcome::DraftChanged);
        }
        tx.commit()?;
        Ok(Outcome::Restored)
    }
}
