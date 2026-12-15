//! Exact profile-local rename of explicitly created Workspace chats.
//! The creation label stays immutable. No account/contact/remote identity.

use std::{cmp::Ordering, fmt};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::{
    ConversationId, Error, Result, Store,
    conversation_identity::FIRST_ALLOCATED_CONVERSATION,
    local_chats::{LocalChat, canonical_label},
};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0019-local-chat-names.sql");

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LocalChatNameVersion {
    profile: [u8; 16],
    chat: ConversationId,
    revision: i64,
}

impl fmt::Debug for LocalChatNameVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalChatNameVersion")
            .finish_non_exhaustive()
    }
}

impl LocalChatNameVersion {
    #[cfg(target_os = "linux")]
    pub(crate) fn revision_for_documents(self) -> i64 {
        self.revision
    }

    /// Compare title snapshots without exposing a numeric revision or
    /// accepting an ordering across unrelated profiles/conversations.
    pub fn compare(self, other: Self) -> Option<Ordering> {
        (self.profile == other.profile && self.chat == other.chat)
            .then_some(self.revision.cmp(&other.revision))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct LocalChatName {
    pub chat: LocalChat,
    pub version: LocalChatNameVersion,
}

impl fmt::Debug for LocalChatName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalChatName").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy)]
pub struct RenameLocalChat<'a> {
    pub expected: LocalChatNameVersion,
    pub label: &'a str,
}

impl<'a> RenameLocalChat<'a> {
    pub(crate) fn validated_label(&self) -> Result<&'a str> {
        validate_name_scope(self.expected.chat)?;
        if self.expected.revision < 0 {
            return Err(Error::Invalid("local chat name revision"));
        }
        canonical_label(self.label).ok_or(Error::Invalid("local chat label"))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum LocalChatRenameOutcome {
    Renamed(LocalChatName),
    Unchanged(LocalChatName),
    Stale { current: LocalChatName },
    Unavailable,
}

pub(crate) fn validate_name_scope(chat: ConversationId) -> Result<()> {
    if chat <= 0 {
        return Err(Error::Invalid("local chat name scope"));
    }
    Ok(())
}

/// Ordered v18 predecessor gate; call before applying the additive DDL,
/// in the same migration transaction. Iterate with one bounded label at a time.
pub(crate) fn validate_v18_creation_names(tx: &Transaction<'_>) -> Result<()> {
    let mut statement = tx.prepare(
        "SELECT l.conversation_id,
                CASE WHEN length(CAST(c.label AS BLOB)) BETWEEN 1 AND 160 THEN c.label END,
                g.conversation_id IS NOT NULL,
                typeof(l.request_key)='blob' AND length(l.request_key)=16
                    AND l.request_key<>X'00000000000000000000000000000000'
         FROM local_chat_creations l LEFT JOIN conversations c ON c.id=l.conversation_id
         LEFT JOIN fixture_groups g ON g.conversation_id=c.id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let chat: ConversationId = row.get(0)?;
        let label: Option<String> = row.get(1)?;
        if chat < FIRST_ALLOCATED_CONVERSATION
            || row.get::<_, bool>(2)?
            || !row.get::<_, bool>(3)?
            || !label
                .as_deref()
                .is_some_and(|label| canonical_label(label) == Some(label))
        {
            return Err(Error::Invalid("stored local chat creation name"));
        }
    }
    Ok(())
}

/// Use only after inserting the explicit creation receipt in the same tx.
pub(crate) fn record_origin(
    tx: &Transaction<'_>,
    id: ConversationId,
    canonical: &str,
) -> Result<()> {
    if canonical_label(canonical) != Some(canonical) {
        return Err(Error::Invalid("local chat creation name"));
    }
    tx.execute(
        "INSERT INTO local_chat_names(conversation_id,creation_label) VALUES(?1,?2)",
        params![id, canonical],
    )?;
    Ok(())
}

/// Missing metadata is corruption once the caller matches a creation ledger
/// row. Revision zero must still display the original. Later revisions do
/// not attest against out-of-band database edits.
pub(crate) fn stored_name(
    label: &str,
    original: Option<String>,
    revision: Option<i64>,
) -> Option<(String, i64)> {
    let original = original?;
    let revision = revision?;
    (revision >= 0
        && canonical_label(&original) == Some(original.as_str())
        && canonical_label(label) == Some(label)
        && (revision != 0 || label == original))
        .then_some((original, revision))
}

pub(crate) fn read_name(
    conn: &Connection,
    profile: [u8; 16],
    chat: ConversationId,
) -> Result<Option<LocalChatName>> {
    let match_row = conn
        .query_row(
            "SELECT CASE WHEN length(CAST(c.label AS BLOB)) BETWEEN 1 AND 160 THEN c.label END,
                CASE WHEN typeof(n.name_revision)='integer' AND n.name_revision>=0
                     THEN n.name_revision END,
                CASE WHEN length(CAST(n.creation_label AS BLOB)) BETWEEN 1 AND 160 THEN n.creation_label END,
                g.conversation_id IS NOT NULL,
                typeof(l.request_key)='blob' AND length(l.request_key)=16
                    AND l.request_key<>X'00000000000000000000000000000000'
         FROM local_chat_creations l
         LEFT JOIN conversations c ON c.id=l.conversation_id
         LEFT JOIN local_chat_names n ON n.conversation_id=l.conversation_id
         LEFT JOIN fixture_groups g ON g.conversation_id=c.id
         WHERE l.conversation_id=?1",
            [chat],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            },
        )
        .optional()?;
    match match_row {
        None => Ok(None),
        Some((Some(label), revision, origin, false, true))
            if chat >= FIRST_ALLOCATED_CONVERSATION =>
        {
            let (_, revision) = stored_name(&label, origin, revision)
                .ok_or(Error::Invalid("stored local chat name"))?;
            Ok(Some(LocalChatName {
                chat: LocalChat { id: chat, label },
                version: LocalChatNameVersion {
                    profile,
                    chat,
                    revision,
                },
            }))
        }
        Some(_) => Err(Error::Invalid("stored local chat name")),
    }
}

impl Store {
    pub fn local_chat_name(&self, chat: ConversationId) -> Result<Option<LocalChatName>> {
        validate_name_scope(chat)?;
        read_name(&self.conn, self.profile, chat)
    }

    pub fn rename_local_chat(
        &mut self,
        request: RenameLocalChat<'_>,
    ) -> Result<LocalChatRenameOutcome> {
        let new_label = request.validated_label()?;
        let expected = request.expected;
        if expected.profile != self.profile {
            return Ok(LocalChatRenameOutcome::Unavailable);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut current) = read_name(&tx, self.profile, expected.chat)? else {
            return Ok(LocalChatRenameOutcome::Unavailable);
        };
        if current.version != expected {
            return Ok(LocalChatRenameOutcome::Stale { current });
        }
        if current.chat.label == new_label {
            return Ok(LocalChatRenameOutcome::Unchanged(current));
        }
        let next = expected
            .revision
            .checked_add(1)
            .ok_or(Error::Invalid("local chat name revision"))?;
        if tx.execute(
            "UPDATE conversations SET label=?2 WHERE id=?1 AND label=?3",
            params![expected.chat, new_label, current.chat.label],
        )? != 1 || tx.execute(
            "UPDATE local_chat_names SET name_revision=?3 WHERE conversation_id=?1 AND name_revision=?2",
            params![expected.chat, expected.revision, next],
        )? != 1 {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        current.chat.label = new_label.to_owned();
        current.version.revision = next;
        Ok(LocalChatRenameOutcome::Renamed(current))
    }
}

#[cfg(test)]
mod tests;
