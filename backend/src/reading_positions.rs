//! Local reading position only. The anchored message must already exist in
//! the same conversation; this module does not return any message content.
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::fmt;

use crate::{ConversationId, Error, MessageId, Result, Store};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0012-reading-position.sql");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadingOffset(i16);
impl ReadingOffset {
    pub const MIN: i16 = -4096;
    pub const MAX: i16 = 256;

    pub fn new(points: i16) -> Result<Self> {
        if (Self::MIN..=Self::MAX).contains(&points) {
            Ok(Self(points))
        } else {
            Err(Error::Invalid("reading offset"))
        }
    }

    pub fn points(self) -> i16 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadingPosition {
    #[default]
    Latest,
    Anchor {
        message: MessageId,
        offset: ReadingOffset,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReadingRevision {
    profile: [u8; 16],
    conversation: ConversationId,
    revision: i64,
}
impl ReadingRevision {
    pub fn conversation(self) -> ConversationId {
        self.conversation
    }

    pub fn revision(self) -> i64 {
        self.revision
    }
}
impl fmt::Debug for ReadingRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadingRevision")
            .field("conversation", &self.conversation)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedReadingPosition {
    pub version: ReadingRevision,
    pub position: ReadingPosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadingOutcome {
    Applied(SavedReadingPosition),
    Refresh(SavedReadingPosition),
}

struct Current {
    saved: SavedReadingPosition,
    // An explicit Latest update may normalize an obsolete on-disk anchor.
    // Reading it never changes revision, file bytes or later deletion.
    obsolete_anchor: bool,
}

fn read(conn: &Connection, profile: [u8; 16], conversation: ConversationId) -> Result<Current> {
    if conversation <= 0 {
        return Err(Error::Invalid("reading conversation"));
    }
    let (revision, stored_anchor, stored_offset, valid_anchor) = conn
        .query_row(
            "SELECT COALESCE(p.revision, 0), p.anchor_message_id, p.offset_points, m.id
         FROM conversations c
         LEFT JOIN conversation_reading_positions p ON p.conversation_id=c.id
         LEFT JOIN messages m ON m.conversation_id=c.id AND m.id=p.anchor_message_id
         WHERE c.id=?1",
            [conversation],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<MessageId>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<MessageId>>(3)?,
                ))
            },
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    let position = match (
        valid_anchor,
        stored_offset.and_then(|raw| i16::try_from(raw).ok()),
    ) {
        (Some(message), Some(points)) if message > 0 => {
            ReadingOffset::new(points).map_or(ReadingPosition::Latest, |offset| {
                ReadingPosition::Anchor { message, offset }
            })
        }
        _ => ReadingPosition::Latest,
    };
    Ok(Current {
        saved: SavedReadingPosition {
            version: ReadingRevision {
                profile,
                conversation,
                revision,
            },
            position,
        },
        obsolete_anchor: stored_anchor.is_some() && position == ReadingPosition::Latest,
    })
}

impl Store {
    /// Resolves scoped persisted metadata, never the body of the anchor.
    pub fn reading_position(&self, conversation: ConversationId) -> Result<SavedReadingPosition> {
        Ok(read(&self.conn, self.profile, conversation)?.saved)
    }

    pub fn save_reading_position(
        &mut self,
        expected: ReadingRevision,
        position: ReadingPosition,
    ) -> Result<ReadingOutcome> {
        // Reject untrusted/foreign version before reading any scoped state.
        if expected.profile != self.profile || expected.conversation <= 0 || expected.revision < 0 {
            return Err(Error::Invalid("reading revision"));
        }
        if matches!(position, ReadingPosition::Anchor { message, .. } if message <= 0) {
            return Err(Error::Invalid("reading anchor"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = read(&tx, self.profile, expected.conversation)?;
        if current.saved.version != expected {
            return Ok(ReadingOutcome::Refresh(current.saved));
        }
        if current.saved.position == position && !current.obsolete_anchor {
            return Ok(ReadingOutcome::Applied(current.saved));
        }

        let (anchor, offset) = match position {
            ReadingPosition::Latest => (None, None),
            ReadingPosition::Anchor { message, offset } => {
                let exists = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id=?1 AND id=?2)",
                    params![expected.conversation, message],
                    |row| row.get::<_, bool>(0),
                )?;
                if !exists {
                    return Err(Error::MissingReference);
                }
                (Some(message), Some(offset.points()))
            }
        };
        let revision = expected
            .revision
            .checked_add(1)
            .ok_or(Error::Invalid("reading revision"))?;
        tx.execute(
            "INSERT INTO conversation_reading_positions(conversation_id,revision,anchor_message_id,offset_points)
             VALUES(?1,?2,?3,?4)
             ON CONFLICT(conversation_id) DO UPDATE SET
                revision=excluded.revision,
                anchor_message_id=excluded.anchor_message_id,
                offset_points=excluded.offset_points",
            params![expected.conversation, revision, anchor, offset],
        )?;
        tx.commit()?;
        Ok(ReadingOutcome::Applied(SavedReadingPosition {
            version: ReadingRevision {
                revision,
                ..expected
            },
            position,
        }))
    }
}

#[cfg(test)]
mod tests;
