//! Profile-local annotation of an exact saved message. Not a
//! participant response, receipt, message edit or delivery command.

use std::{cmp::Ordering, fmt};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{ConversationId, Error, MessageId, Result, Store};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0020-message-local-reactions.sql");

/// One choice from the existing fixed menu, never a caller-provided string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalReaction {
    Love,
    Like,
    Laugh,
    Thanks,
    Fire,
}

impl LocalReaction {
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Love => "❤️",
            Self::Like => "👍",
            Self::Laugh => "😂",
            Self::Thanks => "🙏",
            Self::Fire => "🔥",
        }
    }

    fn ordinal(self) -> i64 {
        match self {
            Self::Like => 1,
            Self::Love => 2,
            Self::Laugh => 3,
            Self::Thanks => 4,
            Self::Fire => 5,
        }
    }

    fn from_ordinal(ordinal: i64) -> Result<Self> {
        match ordinal {
            1 => Ok(Self::Like),
            2 => Ok(Self::Love),
            3 => Ok(Self::Laugh),
            4 => Ok(Self::Thanks),
            5 => Ok(Self::Fire),
            _ => Err(Error::Invalid("stored message reaction")),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReactionRevision {
    profile: [u8; 16],
    conversation: ConversationId,
    message: MessageId,
    revision: i64,
}

impl fmt::Debug for ReactionRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReactionRevision").finish_non_exhaustive()
    }
}

impl ReactionRevision {
    /// Compare scoped snapshots without exposing an opaque token or
    /// imposing an order across two profiles or messages.
    pub fn compare(self, other: Self) -> Option<Ordering> {
        (self.profile == other.profile
            && self.conversation == other.conversation
            && self.message == other.message)
            .then_some(self.revision.cmp(&other.revision))
    }

    pub(crate) fn validate(self) -> Result<()> {
        validate_target(self.conversation, self.message)?;
        if self.revision < 0 {
            return Err(Error::Invalid("message reaction revision"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReactionState {
    pub version: ReactionRevision,
    pub reaction: Option<LocalReaction>,
}

impl fmt::Debug for ReactionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReactionState").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReactionOutcome {
    Applied(ReactionState),
    Unchanged(ReactionState),
    /// A new read for this exact row, not permission to retry a write.
    Stale(ReactionState),
}

pub(crate) fn validate_target(chat: ConversationId, message: MessageId) -> Result<()> {
    if chat <= 0 || message <= 0 {
        return Err(Error::Invalid("message reaction target"));
    }
    Ok(())
}

fn read(
    conn: &Connection,
    profile: [u8; 16],
    chat: ConversationId,
    message: MessageId,
) -> Result<ReactionState> {
    // No content or unrelated rows. Direction and status establish that
    // this is a real saved message; gate a malformed outbox/marker rather
    // than treating it as queued or canceled. Join metadata by message ID
    // (not ID AND chat) so corruption can't turn into an absent reaction.
    let (inbound, outgoing, valid_outbox, stored, stored_chat, revision, glyph) = conn
        .query_row(
            "SELECT i.message_id IS NOT NULL, o.message_id IS NOT NULL,
                    CASE WHEN typeof(o.phase)='integer' AND o.phase BETWEEN 0 AND 5
                              AND typeof(o.attempt)='integer' AND o.attempt>=0
                              AND typeof(o.ready_ms)='integer' AND o.ready_ms>=0
                              AND ((o.phase=1 AND typeof(o.leased_ms)='integer'
                                              AND typeof(o.deadline_ms)='integer'
                                              AND o.leased_ms>=0 AND o.deadline_ms>o.leased_ms)
                                   OR (o.phase<>1 AND o.leased_ms IS NULL AND o.deadline_ms IS NULL))
                              AND (o.canceled_local_ms IS NULL
                                   OR (typeof(o.canceled_local_ms)='integer' AND o.canceled_local_ms>=0
                                       AND o.phase=0 AND o.attempt=0
                                       AND o.leased_ms IS NULL AND o.deadline_ms IS NULL))
                         THEN 1 ELSE 0 END,
                    r.message_id IS NOT NULL, r.conversation_id, r.revision, r.glyph
             FROM messages m
             LEFT JOIN inbound_events i ON i.message_id=m.id
             LEFT JOIN outbox o ON o.message_id=m.id
             LEFT JOIN message_local_reactions r ON r.message_id=m.id
             WHERE m.conversation_id=?1 AND m.id=?2",
            params![chat, message],
            |r| {
                Ok((
                    r.get::<_, bool>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, bool>(2)?,
                    r.get::<_, bool>(3)?,
                    r.get::<_, Option<ConversationId>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                ))
            },
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    match (inbound, outgoing, valid_outbox) {
        (true, false, _) | (false, true, true) => (),
        (false, false, _) => return Err(Error::MissingReference),
        _ => return Err(Error::Invalid("stored message reaction target")),
    }

    let (revision, reaction) = match (stored, stored_chat, revision, glyph) {
        (false, None, None, None) => (0, None),
        (true, Some(owner), Some(revision), glyph) if owner == chat && revision > 0 => (
            revision,
            glyph.map(LocalReaction::from_ordinal).transpose()?,
        ),
        _ => return Err(Error::Invalid("stored message reaction")),
    };
    Ok(ReactionState {
        version: ReactionRevision {
            profile,
            conversation: chat,
            message,
            revision,
        },
        reaction,
    })
}

impl Store {
    /// Read exact saved state, including readback after a lost response.
    /// The absence of a message and an off-scope ID do not disclose data.
    pub fn local_message_reaction(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<ReactionState> {
        validate_target(chat, message)?;
        read(&self.conn, self.profile, chat, message)
    }

    /// Explicitly set or remove; repeating intent is never a toggle.
    /// A valid canceled message is still history and may be annotated, but
    /// this command leaves its body, claim phase and all receipts untouched.
    pub fn set_local_message_reaction(
        &mut self,
        expected: ReactionRevision,
        reaction: Option<LocalReaction>,
    ) -> Result<ReactionOutcome> {
        expected.validate()?;
        if expected.profile != self.profile {
            return Err(Error::Invalid("message reaction scope"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = read(&tx, self.profile, expected.conversation, expected.message)?;
        if current.version != expected {
            return Ok(ReactionOutcome::Stale(current));
        }
        if current.reaction == reaction {
            return Ok(ReactionOutcome::Unchanged(current));
        }
        let revision = expected
            .revision
            .checked_add(1)
            .ok_or(Error::Invalid("message reaction revision exhausted"))?;
        let glyph = reaction.map(LocalReaction::ordinal);
        let changed = if expected.revision == 0 {
            tx.execute(
                "INSERT INTO message_local_reactions(message_id,conversation_id,revision,glyph)
                 VALUES(?1,?2,?3,?4)",
                params![expected.message, expected.conversation, revision, glyph],
            )?
        } else {
            tx.execute(
                "UPDATE message_local_reactions SET revision=?3,glyph=?4
                 WHERE message_id=?1 AND conversation_id=?2 AND revision=?5",
                params![
                    expected.message,
                    expected.conversation,
                    revision,
                    glyph,
                    expected.revision
                ],
            )?
        };
        if changed != 1 {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        Ok(ReactionOutcome::Applied(ReactionState {
            version: ReactionRevision {
                revision,
                ..expected
            },
            reaction,
        }))
    }
}

#[cfg(test)]
mod tests;
