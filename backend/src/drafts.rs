//! Private SQLite drafts with revision CAS and atomic draft-to-outbox consume.
use std::fmt;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{ConversationId, Error, MessageId, SendText, Store, insert_text_outbox, validate_time};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0009-drafts.sql");

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DraftVersion {
    profile: [u8; 16],
    conversation: ConversationId,
    revision: i64,
}
impl DraftVersion {
    pub fn conversation(self) -> ConversationId {
        self.conversation
    }
    pub fn revision(self) -> i64 {
        self.revision
    }
}
impl fmt::Debug for DraftVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DraftVersion")
            .field("conversation", &self.conversation)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Draft {
    pub version: DraftVersion,
    pub text: String,
    pub reply_to: Option<MessageId>,
}
impl fmt::Debug for Draft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Draft")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// Retry an unknown commit outcome by reusing this full request, including its
/// timestamp. A new draft version is a different operation.
#[derive(Clone, Copy)]
pub struct EnqueueDraft<'a> {
    pub version: DraftVersion,
    pub request_key: &'a str,
    pub now_ms: i64,
}
impl EnqueueDraft<'_> {
    pub(crate) fn validate(self) -> crate::Result<()> {
        validate_time(self.now_ms)?;
        if self.request_key.is_empty()
            || self.request_key.len() > 96
            || !self
                .request_key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-:".contains(&b))
        {
            return Err(Error::Invalid("request key"));
        }
        Ok(())
    }
}
pub(crate) fn validate_draft_text(text: &str, reply_to: Option<MessageId>) -> crate::Result<()> {
    if text.len() > 16_384 || text.contains('\0') || reply_to.is_some_and(|id| id <= 0) {
        return Err(Error::Invalid("draft text or quote"));
    }
    Ok(())
}

#[derive(Debug)]
pub enum DraftError {
    Stale { current: Draft },
    Store(Error),
}
impl fmt::Display for DraftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stale { .. } => {
                f.write_str("The saved draft changed; refresh it before retrying")
            }
            Self::Store(error) => fmt::Display::fmt(error, f),
        }
    }
}
impl std::error::Error for DraftError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Stale { .. } => None,
            Self::Store(error) => Some(error),
        }
    }
}
impl From<Error> for DraftError {
    fn from(value: Error) -> Self {
        Self::Store(value)
    }
}
impl From<rusqlite::Error> for DraftError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Store(value.into())
    }
}

fn read_draft(
    conn: &Connection,
    profile: [u8; 16],
    conversation: ConversationId,
) -> crate::Result<Draft> {
    conn.query_row(
        "SELECT COALESCE(d.revision,0), COALESCE(d.body,''), d.reply_message_id
         FROM conversations c LEFT JOIN conversation_drafts d ON c.id=d.conversation_id
         WHERE c.id=?1",
        [conversation],
        |row| {
            Ok(Draft {
                version: DraftVersion {
                    profile,
                    conversation,
                    revision: row.get(0)?,
                },
                text: row.get(1)?,
                reply_to: row.get(2)?,
            })
        },
    )
    .optional()?
    .ok_or(Error::MissingReference)
}
fn verify_profile(profile: [u8; 16], version: DraftVersion) -> crate::Result<()> {
    if profile != version.profile || version.conversation <= 0 || version.revision < 0 {
        return Err(Error::Invalid("draft version"));
    }
    Ok(())
}
fn next_revision(version: DraftVersion) -> crate::Result<DraftVersion> {
    let revision = version
        .revision
        .checked_add(1)
        .ok_or(Error::Invalid("draft revision"))?;
    Ok(DraftVersion {
        revision,
        ..version
    })
}

impl Store {
    /// Version zero is virtual only for a chat that has never saved a draft.
    pub fn draft(&self, conversation: ConversationId) -> crate::Result<Draft> {
        if conversation <= 0 {
            return Err(Error::Invalid("conversation"));
        }
        read_draft(&self.conn, self.profile, conversation)
    }

    /// CAS save. An empty clear retains its row and increments its revision.
    /// Whitespace and quote-only drafts can be edited, but not enqueued.
    pub fn save_draft(
        &mut self,
        expected: DraftVersion,
        text: &str,
        reply_to: Option<MessageId>,
    ) -> Result<Draft, DraftError> {
        verify_profile(self.profile, expected)?;
        validate_draft_text(text, reply_to)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = read_draft(&tx, self.profile, expected.conversation)?;
        if current.version != expected {
            return Err(DraftError::Stale { current });
        }
        if let Some(id) = reply_to
            && !tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE conversation_id=?1 AND id=?2)",
                params![expected.conversation, id],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(Error::MissingReference.into());
        }
        let version = next_revision(expected)?;
        tx.execute(
            "INSERT INTO conversation_drafts(conversation_id,revision,body,reply_message_id)
             VALUES (?1,?2,?3,?4)
             ON CONFLICT(conversation_id) DO UPDATE
             SET revision=excluded.revision, body=excluded.body, reply_message_id=excluded.reply_message_id",
            params![version.conversation, version.revision, text, reply_to],
        )?;
        tx.commit()?;
        Ok(Draft {
            version,
            text: text.into(),
            reply_to,
        })
    }

    /// Commit indexed text, outbox, exact draft receipt and compare-and-clear
    /// together. An existing plain text or image key never authorizes a clear.
    /// Exact replay returns the old ID without looking at the current draft.
    pub fn enqueue_draft(&mut self, cmd: EnqueueDraft<'_>) -> Result<MessageId, DraftError> {
        let version = cmd.version;
        verify_profile(self.profile, version)?;
        cmd.validate()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous = tx
            .query_row(
                "SELECT m.id,m.conversation_id,m.created_ms,e.draft_revision
             FROM messages m LEFT JOIN draft_enqueues e ON m.id=e.message_id
             WHERE m.request_key=?1",
                [cmd.request_key],
                |row| {
                    Ok((
                        row.get::<_, MessageId>(0)?,
                        row.get::<_, ConversationId>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                    ))
                },
            )
            .optional()?;
        if let Some((id, conversation, timestamp, revision)) = previous {
            if conversation != version.conversation
                || timestamp != cmd.now_ms
                || revision != Some(version.revision)
            {
                return Err(Error::Conflict.into());
            }
            return Ok(id);
        }

        let current = read_draft(&tx, self.profile, version.conversation)?;
        if current.version != version {
            return Err(DraftError::Stale { current });
        }
        let revision = next_revision(version)?.revision;
        let outgoing = SendText {
            conversation: version.conversation,
            request_key: cmd.request_key,
            text: current.text.trim(),
            reply_to: current.reply_to,
            now_ms: cmd.now_ms,
        };
        outgoing.validate()?;
        let id = insert_text_outbox(&tx, outgoing)?;
        tx.execute(
            "INSERT INTO draft_enqueues(message_id,conversation_id,draft_revision) VALUES (?1,?2,?3)",
            params![id, version.conversation, version.revision],
        )?;
        let cleared = tx.execute(
            "UPDATE conversation_drafts SET revision=?3,body='',reply_message_id=NULL
             WHERE conversation_id=?1 AND revision=?2",
            params![version.conversation, version.revision, revision],
        )?;
        if cleared != 1 {
            return Err(Error::Conflict.into());
        }
        tx.commit()?;
        Ok(id)
    }
}

#[cfg(test)]
mod tests;
