//! Profile-local, one-source/one-destination text forwarding. The receipt
//! remembers the exact immutable request, never copies source provenance to
//! the destination. No network or account APIs are involved.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::queued_text_edit::forward_source_fingerprint;
use crate::{
    ConversationId, Error, MAX_MESSAGE_TEXT_BYTES, MessageId, Result, SendText, Store,
    insert_text_outbox, validate_request_key, validate_time,
};

pub mod batch;

pub(crate) const MIGRATION: &str = include_str!("../migrations/0016-forward-text.sql");

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ForwardSource {
    profile: [u8; 16],
    conversation: ConversationId,
    message: MessageId,
    body_digest: [u8; 32],
}

impl fmt::Debug for ForwardSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForwardSource").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ForwardDestination {
    profile: [u8; 16],
    conversation: ConversationId,
}

impl fmt::Debug for ForwardDestination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForwardDestination").finish_non_exhaustive()
    }
}

/// Explicit request from an authorized local entry point. Preserve the
/// entire request, including time, for a caller-controlled exact replay.
/// A token is local scope, not user consent or transport authorization.
#[derive(Clone, Copy)]
pub struct ForwardText<'a> {
    pub source: ForwardSource,
    pub destination: ForwardDestination,
    pub request_key: &'a str,
    pub now_ms: i64,
}

/// Only destination identity. No source IDs, sender, receipt digest, quote,
/// or body are available through this return value.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ForwardOutcome {
    QueuedLocally { message: MessageId },
    AlreadyStored { message: MessageId },
}

impl fmt::Debug for ForwardOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let variant = match self {
            Self::QueuedLocally { .. } => "ForwardOutcome::QueuedLocally",
            Self::AlreadyStored { .. } => "ForwardOutcome::AlreadyStored",
        };
        f.debug_struct(variant).finish_non_exhaustive()
    }
}

/// Read-only proof for the exact frozen forward request, not a delivery
/// claim. Incompatible use of the key is a conflict, never "missing".
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ForwardReceipt {
    Missing,
    Stored { message: MessageId },
}

impl fmt::Debug for ForwardReceipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("ForwardReceipt::Missing"),
            Self::Stored { .. } => f
                .debug_struct("ForwardReceipt::Stored")
                .finish_non_exhaustive(),
        }
    }
}

impl ForwardText<'_> {
    pub(crate) fn validate(self) -> Result<()> {
        validate_source(self.source.conversation, self.source.message)?;
        validate_destination(self.destination.conversation)?;
        if self.source.profile != self.destination.profile {
            return Err(Error::Invalid("forward scope"));
        }
        validate_request_key(self.request_key)?;
        validate_time(self.now_ms)
    }

    fn intent(self) -> [u8; 32] {
        // Versioned prefix, followed only by fixed-width inputs. The request
        // key is separately matched by the unique indexed messages key.
        // The profile token scopes identity; it is not a secret MAC key.
        let mut hash = Sha256::new();
        hash.update(b"wasabi/forward-text/receipt/v1\0");
        hash.update(self.source.profile);
        hash.update(self.source.conversation.to_be_bytes());
        hash.update(self.source.message.to_be_bytes());
        hash.update(self.source.body_digest);
        hash.update(self.destination.conversation.to_be_bytes());
        hash.update(self.now_ms.to_be_bytes());
        hash.finalize().into()
    }
}

pub(crate) fn validate_source(chat: ConversationId, message: MessageId) -> Result<()> {
    if chat <= 0 || message <= 0 {
        return Err(Error::Invalid("forward source"));
    }
    Ok(())
}

pub(crate) fn validate_destination(chat: ConversationId) -> Result<()> {
    if chat <= 0 {
        return Err(Error::Invalid("forward destination"));
    }
    Ok(())
}

fn read_source(
    conn: &Connection,
    chat: ConversationId,
    message: MessageId,
) -> Result<(String, i64)> {
    // Only validated timeline text. Images (regardless of cache presence)
    // and detached/corrupt timeline rows are ineligible. Polls have their
    // own table/IDs and are not message rows. Do not fetch a quote or author.
    let (body, revision) = conn
        .query_row(
            "SELECT COALESCE(e.body,m.body), COALESCE(e.revision,0)
             FROM messages m
             LEFT JOIN message_text_edits e ON e.message_id=m.id AND e.conversation_id=m.conversation_id
             WHERE m.conversation_id=?1 AND m.id=?2
               AND length(CAST(COALESCE(e.body,m.body) AS BLOB)) BETWEEN 1 AND ?3
               AND NOT EXISTS (SELECT 1 FROM message_images a WHERE a.message_id=m.id)
               AND NOT EXISTS (SELECT 1 FROM inbound_events linked WHERE linked.message_id=m.id
                   AND (linked.stream_key GLOB '/whatsapp-in/v1/*'
                        OR linked.stream_key GLOB '/whatsapp-group-in/v1/*'))
               AND NOT EXISTS (SELECT 1 FROM outbox canceled WHERE canceled.message_id=m.id
                               AND canceled.canceled_local_ms IS NOT NULL)
               AND ((EXISTS (SELECT 1 FROM inbound_events i WHERE i.message_id=m.id))
                    <> (EXISTS (SELECT 1 FROM outbox o WHERE o.message_id=m.id)))",
            params![chat, message, MAX_MESSAGE_TEXT_BYTES as i64],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    if body.trim().is_empty() || body.contains('\0') {
        return Err(Error::Invalid("forward source text"));
    }
    Ok((body, revision))
}

fn require_destination(conn: &Connection, chat: ConversationId) -> Result<()> {
    let in_inbox = conn.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM conversations c
             LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
             WHERE c.id=?1 AND COALESCE(p.archived,0)=0
         )",
        [chat],
        |row| row.get::<_, bool>(0),
    )?;
    if !in_inbox {
        return Err(Error::MissingReference);
    }
    Ok(())
}

fn validate_profile(profile: [u8; 16], cmd: ForwardText<'_>) -> Result<()> {
    cmd.validate()?;
    if cmd.source.profile != profile {
        return Err(Error::Invalid("forward scope"));
    }
    Ok(())
}

fn lookup_receipt(
    conn: &Connection,
    cmd: ForwardText<'_>,
    intent: [u8; 32],
) -> Result<ForwardReceipt> {
    let previous = conn
        .query_row(
            "SELECT m.id, m.conversation_id, f.intent
             FROM messages m LEFT JOIN forward_text_enqueues f ON f.message_id=m.id
             WHERE m.request_key=?1",
            [cmd.request_key],
            |row| {
                Ok((
                    row.get::<_, MessageId>(0)?,
                    row.get::<_, ConversationId>(1)?,
                    row.get::<_, Option<[u8; 32]>>(2)?,
                ))
            },
        )
        .optional()?;
    match previous {
        None => Ok(ForwardReceipt::Missing),
        Some((message, destination, Some(saved)))
            if saved == intent && destination == cmd.destination.conversation =>
        {
            Ok(ForwardReceipt::Stored { message })
        }
        Some(_) => Err(Error::Conflict),
    }
}

impl Store {
    pub fn forward_source(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<ForwardSource> {
        validate_source(chat, message)?;
        let (body, revision) = read_source(&self.conn, chat, message)?;
        Ok(ForwardSource {
            profile: self.profile,
            conversation: chat,
            message,
            body_digest: forward_source_fingerprint(&body, revision),
        })
    }

    pub fn forward_destination(&self, chat: ConversationId) -> Result<ForwardDestination> {
        validate_destination(chat)?;
        require_destination(&self.conn, chat)?;
        Ok(ForwardDestination {
            profile: self.profile,
            conversation: chat,
        })
    }

    /// Inspect the exact key/intent within this private profile. Do not read
    /// source or destination eligibility; this is proof of existing state,
    /// not permission or an automatic retry.
    pub fn forward_receipt(&self, cmd: ForwardText<'_>) -> Result<ForwardReceipt> {
        validate_profile(self.profile, cmd)?;
        lookup_receipt(&self.conn, cmd, cmd.intent())
    }

    /// Commit the source text as an independent queued local message.
    /// Exact replay does not load the source, require it to still exist, or
    /// alter current archived membership, drafts, receipts or delivery state.
    pub fn enqueue_forward_text(&mut self, cmd: ForwardText<'_>) -> Result<ForwardOutcome> {
        validate_profile(self.profile, cmd)?;
        let intent = cmd.intent();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let ForwardReceipt::Stored { message } = lookup_receipt(&tx, cmd, intent)? {
            return Ok(ForwardOutcome::AlreadyStored { message });
        }

        require_destination(&tx, cmd.destination.conversation)?;
        let (body, revision) = read_source(&tx, cmd.source.conversation, cmd.source.message)?;
        let digest = forward_source_fingerprint(&body, revision);
        if digest != cmd.source.body_digest {
            return Err(Error::Conflict);
        }
        let outgoing = SendText {
            conversation: cmd.destination.conversation,
            request_key: cmd.request_key,
            text: &body,
            reply_to: None,
            now_ms: cmd.now_ms,
        };
        outgoing.validate()?;
        let message = insert_text_outbox(&tx, outgoing)?;
        tx.execute(
            "INSERT INTO forward_text_enqueues(message_id, conversation_id, intent)
             VALUES (?1, ?2, ?3)",
            params![message, outgoing.conversation, intent.as_slice()],
        )?;
        tx.commit()?;
        Ok(ForwardOutcome::QueuedLocally { message })
    }
}

#[cfg(test)]
pub(crate) mod fixtures;
#[cfg(test)]
mod tests;
