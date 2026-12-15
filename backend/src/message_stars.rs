//! Durable private message stars. This module only commits/returns the local
//! user's metadata, never loads a message body or changes delivery state.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{ConversationId, Error, MessageId, Result, Store};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0014-message-stars.sql");
const MAX_PAGE: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StarRevision {
    profile: [u8; 16],
    conversation: ConversationId,
    message: MessageId,
    revision: i64,
}

impl StarRevision {
    pub fn conversation(self) -> ConversationId {
        self.conversation
    }

    pub fn message(self) -> MessageId {
        self.message
    }

    pub fn revision(self) -> i64 {
        self.revision
    }
}

impl fmt::Debug for StarRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StarRevision")
            .field("conversation", &self.conversation)
            .field("message", &self.message)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StarState {
    pub version: StarRevision,
    pub starred: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StarOutcome {
    Applied(StarState),
    Unchanged(StarState),
    /// The exact target changed. Re-read or ask for another decision; never
    /// replay a toggle or treat a stale request as an acknowledgement.
    Refresh(StarState),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StarScope {
    All,
    Conversation(ConversationId),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StarCursor {
    profile: [u8; 16],
    scope: StarScope,
    last: MessageId,
}

impl fmt::Debug for StarCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StarCursor")
            .field("scope", &self.scope)
            .field("last", &self.last)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct StarPage {
    pub rows: Vec<StarState>,
    pub next: Option<StarCursor>,
}

pub(crate) fn validate_target(conversation: ConversationId, message: MessageId) -> Result<()> {
    if conversation <= 0 || message <= 0 {
        return Err(Error::Invalid("message star target"));
    }
    Ok(())
}

pub(crate) fn validate_page(
    scope: StarScope,
    after: Option<StarCursor>,
    limit: usize,
) -> Result<()> {
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err(Error::Invalid("message star page limit"));
    }
    if matches!(scope, StarScope::Conversation(chat) if chat <= 0) {
        return Err(Error::Invalid("message star conversation"));
    }
    if after.is_some_and(|cursor| cursor.scope != scope || cursor.last <= 0) {
        return Err(Error::Invalid("message star cursor scope"));
    }
    Ok(())
}

fn state(
    profile: [u8; 16],
    conversation: ConversationId,
    message: MessageId,
    revision: i64,
    starred: bool,
) -> StarState {
    StarState {
        version: StarRevision {
            profile,
            conversation,
            message,
            revision,
        },
        starred,
    }
}

fn read(
    conn: &Connection,
    profile: [u8; 16],
    conversation: ConversationId,
    message: MessageId,
) -> Result<StarState> {
    let (stored_conversation, revision, starred) = conn
        .query_row(
            "SELECT s.conversation_id, s.revision, s.starred
             FROM messages m LEFT JOIN message_star_state s ON s.message_id=m.id
             WHERE m.conversation_id=?1 AND m.id=?2",
            params![conversation, message],
            |row| {
                Ok((
                    row.get::<_, Option<ConversationId>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    let (revision, starred) = match (stored_conversation, revision, starred) {
        (None, None, None) => (0, false),
        (Some(chat), Some(revision), Some(starred @ (0 | 1)))
            if chat == conversation && revision > 0 =>
        {
            (revision, starred == 1)
        }
        _ => return Err(Error::Invalid("stored message star")),
    };
    Ok(state(profile, conversation, message, revision, starred))
}

// A validation probe is a projection, not a filter. A manually damaged
// reference is an error, not a reason to walk more rows within a page.
const PAGE_ALL: &str = "
    SELECT s.message_id, s.conversation_id, s.revision,
           EXISTS(SELECT 1 FROM messages m WHERE m.conversation_id=s.conversation_id AND m.id=s.message_id)
    FROM message_star_state s INDEXED BY message_star_active_global
    WHERE s.starred=1 AND s.message_id<=?1
    ORDER BY s.message_id DESC LIMIT ?2";

const PAGE_CHAT: &str = "
    SELECT s.message_id, s.conversation_id, s.revision,
           EXISTS(SELECT 1 FROM messages m WHERE m.conversation_id=s.conversation_id AND m.id=s.message_id)
    FROM message_star_state s INDEXED BY message_star_active_conversation
    WHERE s.starred=1 AND s.message_id<=?1 AND s.conversation_id=?3
    ORDER BY s.message_id DESC LIMIT ?2";

impl Store {
    /// Reads local metadata for the exact persisted same-chat message.
    pub fn message_star(
        &self,
        conversation: ConversationId,
        message: MessageId,
    ) -> Result<StarState> {
        validate_target(conversation, message)?;
        read(&self.conn, self.profile, conversation, message)
    }

    /// Compare and set the exact message's local star, never toggle by guess.
    pub fn set_message_star(
        &mut self,
        expected: StarRevision,
        starred: bool,
    ) -> Result<StarOutcome> {
        if expected.profile != self.profile || expected.revision < 0 {
            return Err(Error::Invalid("message star revision"));
        }
        validate_target(expected.conversation, expected.message)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = read(&tx, self.profile, expected.conversation, expected.message)?;
        if current.version != expected {
            return Ok(StarOutcome::Refresh(current));
        }
        if current.starred == starred {
            return Ok(StarOutcome::Unchanged(current));
        }

        let revision = expected
            .revision
            .checked_add(1)
            .ok_or(Error::Invalid("message star revision exhausted"))?;
        let changed = if expected.revision == 0 {
            tx.execute(
                "INSERT INTO message_star_state (message_id,conversation_id,revision,starred)
                 VALUES (?1,?2,?3,?4)",
                params![expected.message, expected.conversation, revision, starred],
            )?
        } else {
            tx.execute(
                "UPDATE message_star_state SET revision=?3, starred=?4
                 WHERE message_id=?1 AND conversation_id=?2 AND revision=?5",
                params![
                    expected.message,
                    expected.conversation,
                    revision,
                    starred,
                    expected.revision
                ],
            )?
        };
        if changed != 1 {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        Ok(StarOutcome::Applied(state(
            self.profile,
            expected.conversation,
            expected.message,
            revision,
            starred,
        )))
    }

    /// Newest local message ID first. The cursor is scoped to this profile and
    /// filter and excludes the last returned row. Pages are not co-snapshots:
    /// refresh from the start to see stars newly selected at higher IDs.
    pub fn starred_messages(
        &self,
        scope: StarScope,
        after: Option<StarCursor>,
        limit: usize,
    ) -> Result<StarPage> {
        validate_page(scope, after, limit)?;
        if after.is_some_and(|cursor| cursor.profile != self.profile) {
            return Err(Error::Invalid("message star cursor scope"));
        }
        let through = after.map_or(i64::MAX, |cursor| cursor.last - 1);
        let tx = self.conn.unchecked_transaction()?;
        // A scoped page distinguishes an existing empty conversation from a
        // missing one, within the same read snapshot as the metadata list.
        let (query, chat) = match scope {
            StarScope::All => (PAGE_ALL, None),
            StarScope::Conversation(chat) => {
                let exists = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM conversations WHERE id=?1)",
                    [chat],
                    |row| row.get::<_, bool>(0),
                )?;
                if !exists {
                    return Err(Error::MissingReference);
                }
                (PAGE_CHAT, Some(chat))
            }
        };
        let mut states = Vec::with_capacity(limit + 1);
        {
            let mut stmt = tx.prepare_cached(query)?;
            let remaining = limit as i64 + 1;
            let mut rows = if let Some(chat) = chat {
                stmt.query(params![through, remaining, chat])?
            } else {
                stmt.query(params![through, remaining])?
            };
            while let Some(row) = rows.next()? {
                let message: MessageId = row.get(0)?;
                let conversation: ConversationId = row.get(1)?;
                let revision: i64 = row.get(2)?;
                let valid: bool = row.get(3)?;
                if !valid || message <= 0 || conversation <= 0 || revision <= 0 {
                    return Err(Error::Invalid("stored message star"));
                }
                states.push(state(self.profile, conversation, message, revision, true));
            }
        }

        let next = if states.len() > limit {
            states.truncate(limit);
            Some(StarCursor {
                profile: self.profile,
                scope,
                last: states[limit - 1].version.message,
            })
        } else {
            None
        };
        tx.commit()?;
        Ok(StarPage { rows: states, next })
    }
}

#[cfg(test)]
mod tests;
