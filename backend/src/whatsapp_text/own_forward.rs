//! Exact local authority over unchanged, app-authored direct text. Received
//! messages, wrappers, attachment/link previews and other-device history
//! cannot become a source merely by painting a similar row.
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::{
    Attempt, Scope, SendTarget,
    compose_drafts::Route,
    eligible_direct_destination,
    group_details::{eligible_group_destination, read_reviewed_group_destination},
    message_marker, read_reviewed_direct_destination,
};
use crate::{ConversationId, Error, MessageId, Result, Store, validate_message_text};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Source {
    profile: [u8; 16],
    route: Route,
    message: MessageId,
    attempt: Attempt,
    key: Scope,
    body: [u8; 32],
}

impl Source {
    pub fn route(self) -> Route {
        self.route
    }

    pub fn message(self) -> MessageId {
        self.message
    }

    pub fn key(self) -> Scope {
        self.key
    }

    pub(crate) fn validate(self) -> Result<()> {
        valid_source(self.route, self.message)
    }
}

pub struct Review {
    pub source: Source,
    pub body: String,
}

pub struct Authorized {
    pub source: Source,
    pub source_route: Vec<u8>,
    pub source_capsule: Vec<u8>,
    pub destination: Scope,
    pub destination_route: Vec<u8>,
    pub destination_group_subject: Option<String>,
    pub body: String,
}

/// A body-free capability for one user-confirmed private removal. It
/// confers no authority to alter a peer's copy or to mask the local row.
pub struct AuthorizedPrivateRemoval {
    pub source: Source,
    pub route: Vec<u8>,
    pub capsule: Vec<u8>,
}

struct Row {
    attempt: Attempt,
    key: Scope,
    route: Vec<u8>,
    capsule: Vec<u8>,
    body: String,
    marker: String,
    evidence: i64,
}

fn valid_source(route: Route, message: MessageId) -> Result<()> {
    route.validate()?;
    if route.group || route.peer == route.account || message <= 0 {
        return Err(Error::MissingReference);
    }
    Ok(())
}

fn read(conn: &Connection, route: Route, message: MessageId) -> Result<Row> {
    valid_source(route, message)?;
    // App-generated direct text is always a bare conversation when it
    // wasn't sent as a reply. Bind that native attempt and its positive
    // evidence; never import received or mirrored own-device content.
    // If the normal composer ever adds protected or disappearing send
    // options, those sends must not get this source authority.
    let row = conn
        .query_row(
            "SELECT s.attempt,b.message_key,r.route,t.capsule,m.body,m.request_key,b.evidence
             FROM messages m
             JOIN whatsapp_text_attempts s ON s.message_id=m.id AND s.conversation_id=m.conversation_id
             JOIN whatsapp_text_routes r ON r.conversation_id=m.conversation_id
             JOIN whatsapp_receipt_bindings b ON b.attempt=s.attempt
                  AND b.account_scope=r.account_scope AND b.peer=r.peer
             JOIN whatsapp_own_targets t ON t.attempt=s.attempt
             LEFT JOIN conversation_preferences p ON p.conversation_id=m.conversation_id
             WHERE m.id=?1 AND m.conversation_id=?2 AND r.account_scope=?3 AND r.peer=?4
               AND r.kind=0 AND r.peer<>r.account_scope AND coalesce(p.archived,0)=0
               AND m.created_ms>0 AND m.reply_message_id IS NULL
               AND length(r.route) BETWEEN 29 AND 96 AND length(t.capsule) BETWEEN 29 AND 156
               AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
               AND length(m.request_key)<=82
               AND b.evidence BETWEEN 1 AND 3 AND s.state IN (0,1)
               AND t.held_server_ms=-1 AND t.held_authored_ms=-1
               AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_direct_device_echoes x WHERE x.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_received_link_previews u WHERE u.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls q WHERE q.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations g WHERE g.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l WHERE l.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me d WHERE d.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_lifecycle_events e
                   WHERE e.account_scope=r.account_scope AND e.peer=r.peer AND e.target=b.message_key
                     AND e.group_chat=0 AND e.pending=1)",
            params![message, route.conversation, route.account, route.peer],
            |r| {
                Ok(Row {
                    attempt: r.get(0)?,
                    key: r.get(1)?,
                    route: r.get(2)?,
                    capsule: r.get(3)?,
                    body: r.get(4)?,
                    marker: r.get(5)?,
                    evidence: r.get(6)?,
                })
            },
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    if row.attempt == [0; 16]
        || row.key == [0; 32]
        || row.marker != message_marker(&row.attempt, row.evidence + 2)
    {
        return Err(Error::MissingReference);
    }
    validate_message_text(&row.body)?;
    Ok(row)
}

fn choice(profile: [u8; 16], route: Route, message: MessageId, row: &Row) -> Source {
    Source {
        profile,
        route,
        message,
        attempt: row.attempt,
        key: row.key,
        body: Sha256::digest(row.body.as_bytes()).into(),
    }
}

pub(crate) fn valid_destination(
    source: Source,
    destination: ConversationId,
    target: &SendTarget,
) -> bool {
    destination != source.route.conversation
        && target.peer != source.route.peer
        && eligible_direct_destination(source.route.account, destination, target)
}

pub(super) fn star_source(
    conn: &Connection,
    profile: [u8; 16],
    route: Route,
    message: MessageId,
) -> Result<(Source, Vec<u8>, String)> {
    let row = read(conn, route, message)?;
    Ok((choice(profile, route, message, &row), row.capsule, row.body))
}

pub(crate) fn valid_group_destination(
    source: Source,
    destination: ConversationId,
    target: &SendTarget,
) -> bool {
    destination != source.route.conversation
        && target.peer != source.route.peer
        && target.peer != source.route.account
        && eligible_group_destination(source.route.account, destination, target)
}

impl Store {
    pub(crate) fn review_own_forward(&self, route: Route, message: MessageId) -> Result<Review> {
        let row = read(&self.conn, route, message)?;
        Ok(Review {
            source: choice(self.profile, route, message, &row),
            body: row.body,
        })
    }

    pub(crate) fn authorize_own_private_removal(
        &self,
        reviewed: Source,
    ) -> Result<AuthorizedPrivateRemoval> {
        if reviewed.profile != self.profile {
            return Err(Error::MissingReference);
        }
        let row = read(&self.conn, reviewed.route, reviewed.message)?;
        if reviewed != choice(self.profile, reviewed.route, reviewed.message, &row) {
            return Err(Error::Conflict);
        }
        Ok(AuthorizedPrivateRemoval {
            source: reviewed,
            route: row.route,
            capsule: row.capsule,
        })
    }

    pub(crate) fn authorize_own_forward(
        &self,
        source: Source,
        destination: ConversationId,
        target: SendTarget,
    ) -> Result<Authorized> {
        if !valid_destination(source, destination, &target) {
            return Err(Error::MissingReference);
        }
        self.authorize_forward(source, destination, target)
    }

    pub(crate) fn authorize_own_group_forward(
        &self,
        source: Source,
        destination: ConversationId,
        target: SendTarget,
    ) -> Result<Authorized> {
        if !valid_group_destination(source, destination, &target) {
            return Err(Error::MissingReference);
        }
        self.authorize_forward(source, destination, target)
    }

    fn authorize_forward(
        &self,
        source: Source,
        destination: ConversationId,
        target: SendTarget,
    ) -> Result<Authorized> {
        if source.profile != self.profile {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let row = read(&tx, source.route, source.message)?;
        if source != choice(self.profile, source.route, source.message, &row) {
            return Err(Error::Conflict);
        }

        // Authorize source and recipient in the same snapshot. An unnamed or
        // ambiguously observed group does not get authority to receive text.
        let account = source.route.account;
        let (destination_route, destination_group_subject) = if target.group {
            let group = read_reviewed_group_destination(&tx, account, destination, &target)?;
            let subject = group.subject.ok_or(Error::MissingReference)?;
            (group.route, Some(subject))
        } else {
            (
                read_reviewed_direct_destination(&tx, account, destination, &target)?,
                None,
            )
        };
        tx.commit()?;
        Ok(Authorized {
            source,
            source_route: row.route,
            source_capsule: row.capsule,
            destination: target.peer,
            destination_route,
            destination_group_subject,
            body: row.body,
        })
    }
}
