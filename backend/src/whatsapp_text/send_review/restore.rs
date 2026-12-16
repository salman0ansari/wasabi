//! Restore ordinary text only after an exact durable never-dispatched result.
//! The original attempt remains immutable and can never be sent again.
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use super::super::{
    Attempt, Scope,
    compose_drafts::{self, Route, Version},
    device_echo, group_device_echo, groups, label_valid, message_marker,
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
        if self.route.peer == self.route.account || self.message <= 0 || self.attempt == [0; 16] {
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
    group: Option<Scope>,
}

impl Reviewed {
    pub fn route(self) -> Route {
        self.source.route
    }

    pub(crate) fn validate(self) -> Result<()> {
        self.source.validate()?;
        self.draft.validate()?;
        if self.draft.route() != self.source.route
            || self.saved_ms <= 0
            || self.group.is_some() != self.source.route.group
        {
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

// A stricter admission rule for a local group draft, not authority to send.
// Unknown or restrictive saved settings never license recovery. The exact
// saved group identity/label and these observation versions must survive
// both the review and the writer transaction (including change-away/back).
fn group_basis(tx: &Transaction<'_>, route: Route) -> Result<Option<Scope>> {
    if !route.group || route.peer == route.account {
        return Ok(None);
    }
    let facts = tx
        .query_row(
            "SELECT g.subject,g.subject_ms,g.posting_ms,g.expiration_ms,c.label
         FROM whatsapp_text_routes r
         JOIN conversations c ON c.id=r.conversation_id
         JOIN whatsapp_group_observations g ON g.account_scope=r.account_scope AND g.peer=r.peer
         LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
         WHERE r.conversation_id=?1 AND r.account_scope=?2 AND r.peer=?3 AND r.kind=1
           AND length(r.route) BETWEEN 29 AND 96 AND coalesce(p.archived,0)=0
           AND length(CAST(g.subject AS BLOB)) BETWEEN 1 AND 120
           AND g.posting=0 AND g.expiration=0
           AND g.subject_ms>0 AND g.posting_ms>0 AND g.expiration_ms>0
           AND length(CAST(c.label AS BLOB)) BETWEEN 1 AND 256",
            params![route.conversation, route.account, route.peer],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    [r.get::<_, i64>(1)?, r.get(2)?, r.get(3)?],
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((subject, times, label)) = facts else {
        return Ok(None);
    };
    if !label_valid(&subject)
        || label
            != groups::group_title(
                &groups::GroupFacts {
                    subject: Some(subject),
                    ..Default::default()
                },
                route.conversation,
            )
    {
        return Ok(None);
    }
    let mut digest = Sha256::new();
    for version in times {
        digest.update(version.to_be_bytes());
    }
    digest.update(label.as_bytes());
    Ok(Some(digest.finalize().into()))
}

pub(super) fn eligible_group(tx: &Transaction<'_>, route: Route) -> bool {
    group_basis(tx, route).is_ok_and(|basis| basis.is_some())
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
           AND r.account_scope=?4 AND r.peer=?5 AND r.kind=?7 AND r.peer<>r.account_scope
           AND m.request_key=?6 AND m.created_ms>0 AND m.reply_message_id IS NULL
           AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
           AND (b.attempt IS NULL OR (b.evidence=0 AND b.account_scope=r.account_scope AND b.peer=r.peer
                 AND length(b.message_key)=32 AND b.message_key<>zeroblob(32)))
           AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_direct_device_echoes x WHERE x.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_group_device_echoes x WHERE x.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls p WHERE p.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations g WHERE g.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_link_previews p WHERE p.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l WHERE l.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me d WHERE d.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_lifecycle_events e WHERE e.account_scope=r.account_scope
                AND e.peer=r.peer AND e.target=b.message_key AND e.group_chat=r.kind)",
        params![
            source.attempt, source.message, route.conversation, route.account, route.peer,
            message_marker(&source.attempt, 2), route.group,
        ],
        |row| Ok((Original { body: row.get(0)?, saved_ms: row.get(1)? }, row.get::<_,Option<Scope>>(2)?)),
    ).optional()?.ok_or(Error::MissingReference)?;
    // A matching external observation is never ignored when deciding if the
    // local evidence still licenses restoring this exact source.
    if let Some(key) = key {
        let observed = if route.group {
            group_device_echo::has_stanza(tx, &route.account, &route.peer, &key)?
        } else {
            device_echo::lookup(tx, &route.account, &(route.peer, key))?.is_some()
        };
        if observed {
            return Err(Error::Conflict);
        }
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
        let group = group_basis(&tx, source.route)?;
        if source.route.group && group.is_none() {
            return Err(Error::MissingReference);
        }
        let review = match compose_drafts::empty_version(&tx, self.profile, source.route)? {
            Some(draft) => {
                let saved = original(&tx, source)?;
                Review::Ready(Box::new(Preview {
                    reviewed: Reviewed {
                        source,
                        draft,
                        saved_ms: saved.saved_ms,
                        text: text_key(&saved.body),
                        group,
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
        if source.route.group && group_basis(&tx, source.route)? != reviewed.group {
            return Err(Error::Conflict);
        }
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
