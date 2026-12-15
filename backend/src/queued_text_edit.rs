//! Local, pre-lease correction of one already queued SQLite text row.
//! The original enqueue is deliberately retained for request replay. No
//! operation in this module acknowledges, sends, cancels, or retries work.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::{
    ConversationId, Error, MAX_MESSAGE_TEXT_BYTES, MessageId, Result, Store, search,
    validate_message_text, validate_time,
};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0017-queued-text-edits.sql");

// Reuse the exact body, marker and single PK lookup in every Message
// projection. Parent queries retain their own IDs, delivery/attachment
// columns, ordering and scope; this never joins a whole-history view.
macro_rules! project_message_sql {
    ($prefix:literal, $additional_columns:literal, $tables:literal, $suffix:literal $(,)?) => {
        concat!(
            $prefix,
            "\nSELECT m.id, m.conversation_id, COALESCE(e.body,m.body), m.reply_message_id, m.created_ms, ",
            $additional_columns,
            ", e.message_id IS NOT NULL\n",
            $tables,
            "\nLEFT JOIN message_text_edits e ON e.message_id=m.id AND e.conversation_id=m.conversation_id\n",
            $suffix,
        )
    };
}
pub(crate) use project_message_sql;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct QueuedTextVersion {
    profile: [u8; 16],
    conversation: ConversationId,
    message: MessageId,
    revision: i64,
}

impl fmt::Debug for QueuedTextVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueuedTextVersion").finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct EditableQueuedText {
    pub version: QueuedTextVersion,
    pub text: String,
}

impl fmt::Debug for EditableQueuedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditableQueuedText").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy)]
pub struct EditQueuedText<'a> {
    pub expected: QueuedTextVersion,
    pub text: &'a str,
    pub now_ms: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum EditQueuedTextOutcome {
    Applied(QueuedTextVersion),
    Unchanged,
    /// Read current local content only for this still-editable exact row.
    /// There has been no write; the caller must explicitly review again.
    Stale {
        current: EditableQueuedText,
    },
    /// Missing, out of scope, unsupported kind, or first lease already won.
    /// No row data is returned.
    Unavailable,
}

pub(crate) fn validate_scope(chat: ConversationId, message: MessageId) -> Result<()> {
    if chat <= 0 || message <= 0 {
        return Err(Error::Invalid("queued text scope"));
    }
    Ok(())
}

impl EditQueuedText<'_> {
    // Called by the actor before making the bounded owned copy as well as
    // by Store, whose synchronous callers need the same authoritative rules.
    pub(crate) fn validate(self) -> Result<()> {
        validate_scope(self.expected.conversation, self.expected.message)?;
        if self.expected.revision < 0 {
            return Err(Error::Invalid("queued text revision"));
        }
        validate_message_text(self.text)?;
        validate_time(self.now_ms)
    }
}

fn read_editable(
    conn: &Connection,
    profile: [u8; 16],
    chat: ConversationId,
    message: MessageId,
) -> Result<Option<EditableQueuedText>> {
    let current = conn
        .query_row(
            "SELECT CASE WHEN length(CAST(COALESCE(e.body,m.body) AS BLOB)) BETWEEN 1 AND ?3
                         THEN COALESCE(e.body,m.body) END,
                    COALESCE(e.revision,0)
             FROM messages m JOIN outbox o ON o.message_id=m.id
             LEFT JOIN message_text_edits e ON e.message_id=m.id AND e.conversation_id=m.conversation_id
             WHERE m.conversation_id=?1 AND m.id=?2
               AND o.phase=0 AND o.attempt=0 AND o.leased_ms IS NULL AND o.deadline_ms IS NULL
               AND o.canceled_local_ms IS NULL
               AND NOT EXISTS (SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
               AND NOT EXISTS (SELECT 1 FROM message_images a WHERE a.message_id=m.id)
               AND NOT EXISTS (SELECT 1 FROM forward_text_enqueues f WHERE f.message_id=m.id)",
            params![chat, message, MAX_MESSAGE_TEXT_BYTES as i64],
            |row| {
                Ok(EditableQueuedText {
                    version: QueuedTextVersion {
                        profile,
                        conversation: chat,
                        message,
                        revision: row.get(1)?,
                    },
                    text: row.get(0)?,
                })
            },
        )
        .optional()?;
    if let Some(current) = &current {
        validate_message_text(&current.text)?;
    }
    Ok(current)
}

impl Store {
    /// One snapshot for exact scope, eligibility, revision and effective text.
    /// `None` never returns hidden bodies or revision state.
    pub fn editable_queued_text(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<Option<EditableQueuedText>> {
        validate_scope(chat, message)?;
        read_editable(&self.conn, self.profile, chat, message)
    }

    /// Serialize on the same transaction boundary as `claim_next`. Once the
    /// first claim wins, all future outbox phases (including a reconciled
    /// return to Queued) refuse edits, regardless of the visible phase label.
    pub fn edit_queued_text(&mut self, cmd: EditQueuedText<'_>) -> Result<EditQueuedTextOutcome> {
        cmd.validate()?;
        let expected = cmd.expected;
        if expected.profile != self.profile {
            return Ok(EditQueuedTextOutcome::Unavailable);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(current) =
            read_editable(&tx, self.profile, expected.conversation, expected.message)?
        else {
            return Ok(EditQueuedTextOutcome::Unavailable);
        };
        if current.version != expected {
            return Ok(EditQueuedTextOutcome::Stale { current });
        }
        if current.text == cmd.text {
            return Ok(EditQueuedTextOutcome::Unchanged);
        }
        let revision = expected
            .revision
            .checked_add(1)
            .ok_or(Error::Invalid("queued text revision"))?;
        replace_indexed_text(
            &tx,
            expected.message,
            expected.conversation,
            &current.text,
            cmd.text,
        )?;
        let changed =
            if expected.revision == 0 {
                tx.execute(
                "INSERT INTO message_text_edits(message_id,conversation_id,revision,body,edited_ms)
                 VALUES(?1,?2,?3,?4,?5)",
                params![expected.message, expected.conversation, revision, cmd.text, cmd.now_ms],
            )?
            } else {
                tx.execute(
                    "UPDATE message_text_edits SET revision=?3,body=?4,edited_ms=?5
                 WHERE message_id=?1 AND conversation_id=?2 AND revision=?6",
                    params![
                        expected.message,
                        expected.conversation,
                        revision,
                        cmd.text,
                        cmd.now_ms,
                        expected.revision
                    ],
                )?
            };
        if changed != 1 {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        Ok(EditQueuedTextOutcome::Applied(QueuedTextVersion {
            revision,
            ..expected
        }))
    }
}

fn replace_indexed_text(
    tx: &Transaction<'_>,
    message: MessageId,
    chat: ConversationId,
    old: &str,
    new: &str,
) -> Result<()> {
    // FTS5 is contentless. Both the indexed prior text and the exact scope
    // are needed to remove all old terms without creating another rowid.
    tx.execute(
        "INSERT INTO message_fts(message_fts,rowid,body,chat_scope)
         VALUES('delete',?1,?2,?3)",
        params![message, old, format!("c{chat}")],
    )?;
    search::index_text(tx, message, chat, new)
}

/// Private Forward source fingerprint, not a change to receipt encoding.
/// Unedited rows keep their original raw SHA-256. An edited row carries its
/// revision to prevent a previously captured A→B→A request from becoming
/// valid again, though exact already-stored receipts still replay as before.
pub(crate) fn forward_source_fingerprint(body: &str, revision: i64) -> [u8; 32] {
    if revision == 0 {
        return Sha256::digest(body.as_bytes()).into();
    }
    let mut hash = Sha256::new();
    hash.update(b"wasabi/forward-text/source-edit/v1\0");
    hash.update(revision.to_be_bytes());
    hash.update(body.as_bytes());
    hash.finalize().into()
}

#[cfg(test)]
mod tests;
