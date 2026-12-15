//! Explicit, local-only cancellation of ordinary queued text before
//! its first claim. This never deletes the message or tries to retract an
//! effect. The text, index, quote, request identity and receipts stay intact.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{ConversationId, Error, MAX_MESSAGE_TEXT_BYTES, MessageId, Result, Store};
use crate::{validate_message_text, validate_time};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0018-queued-text-cancel.sql");

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CancelQueuedTextVersion {
    profile: [u8; 16],
    conversation: ConversationId,
    message: MessageId,
    edit_revision: i64,
}

impl fmt::Debug for CancelQueuedTextVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelQueuedTextVersion")
            .finish_non_exhaustive()
    }
}

impl CancelQueuedTextVersion {
    pub(crate) fn validate(self) -> Result<()> {
        validate_scope(self.conversation, self.message)?;
        if self.edit_revision < 0 {
            return Err(Error::Invalid("queued text cancellation revision"));
        }
        Ok(())
    }
}

/// A bounded copy of effective text for explicit confirmation. The opaque
/// version binds the reviewed body to its exact row and durable edit revision.
#[derive(Clone, PartialEq, Eq)]
pub struct CancelableQueuedText {
    pub version: CancelQueuedTextVersion,
    pub text: String,
}

impl fmt::Debug for CancelableQueuedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelableQueuedText")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy)]
pub struct CancelQueuedText {
    pub expected: CancelQueuedTextVersion,
    pub now_ms: i64,
}

impl CancelQueuedText {
    pub(crate) fn validate(self) -> Result<()> {
        self.expected.validate()?;
        validate_time(self.now_ms)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelQueuedTextOutcome {
    CanceledLocally,
    /// The same reviewed revision was canceled earlier. No write, and not
    /// proof of who requested cancellation.
    AlreadyCanceledLocally,
    /// The reviewed revision changed. Prepare again; never reapply intent.
    Stale,
    /// Missing, out of scope, different kind, or ever claimed.
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelQueuedTextReadback {
    /// This exact reviewed row is terminal; not proof of a particular caller.
    CanceledLocally,
    /// This exact revision is still eligible in this read snapshot. A new
    /// explicit confirmation must still race with future changes/claim.
    StillEligible,
    Stale,
    Unavailable,
}

pub(crate) fn validate_scope(chat: ConversationId, message: MessageId) -> Result<()> {
    if chat <= 0 || message <= 0 {
        return Err(Error::Invalid("queued text cancellation scope"));
    }
    Ok(())
}

struct State {
    revision: i64,
    canceled: bool,
    text: Option<String>,
}

fn read_state(
    conn: &Connection,
    chat: ConversationId,
    message: MessageId,
    include_text: bool,
) -> Result<Option<State>> {
    // The same ordinary kind exclusions as the editor. Draft-origin text
    // has its own receipt but is still ordinary. Mutation/readback don't
    // copy text or return a new version. Prepare never returns canceled text.
    // NULL is deliberately refused by the bool decoder for a malformed marker.
    conn.query_row(
        "SELECT COALESCE(e.revision,0),
                CASE WHEN o.canceled_local_ms IS NULL THEN 0
                     WHEN typeof(o.canceled_local_ms)='integer' AND o.canceled_local_ms>=0 THEN 1
                     ELSE NULL END,
                CASE WHEN ?3 AND o.canceled_local_ms IS NULL THEN COALESCE(e.body,m.body) END
         FROM messages m JOIN outbox o ON o.message_id=m.id
         LEFT JOIN message_text_edits e ON e.message_id=m.id AND e.conversation_id=m.conversation_id
         WHERE m.conversation_id=?1 AND m.id=?2
           AND typeof(o.phase)='integer' AND o.phase=0
           AND typeof(o.attempt)='integer' AND o.attempt=0
           AND o.leased_ms IS NULL AND o.deadline_ms IS NULL
           AND length(CAST(COALESCE(e.body,m.body) AS BLOB)) BETWEEN 1 AND ?4
           AND NOT EXISTS (SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
           AND NOT EXISTS (SELECT 1 FROM message_images a WHERE a.message_id=m.id)
           AND NOT EXISTS (SELECT 1 FROM forward_text_enqueues f WHERE f.message_id=m.id)",
        params![chat, message, include_text, MAX_MESSAGE_TEXT_BYTES as i64],
        |row| {
            Ok(State {
                revision: row.get(0)?,
                canceled: row.get(1)?,
                text: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

fn readback(
    conn: &Connection,
    expected: CancelQueuedTextVersion,
) -> Result<CancelQueuedTextReadback> {
    use CancelQueuedTextReadback as Read;
    match read_state(conn, expected.conversation, expected.message, false)? {
        None => Ok(Read::Unavailable),
        Some(state) if state.revision != expected.edit_revision => Ok(Read::Stale),
        Some(state) if state.canceled => Ok(Read::CanceledLocally),
        Some(_) => Ok(Read::StillEligible),
    }
}

impl Store {
    /// Read one bounded confirmation snapshot; ineligible/bodyless outcomes
    /// never disclose text or create authority for another chat.
    pub fn prepare_queued_text_cancel(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<Option<CancelableQueuedText>> {
        validate_scope(chat, message)?;
        let Some(state) = read_state(&self.conn, chat, message, true)? else {
            return Ok(None);
        };
        let Some(text) = state.text else {
            return Ok(None);
        };
        validate_message_text(&text)?;
        let version = CancelQueuedTextVersion {
            profile: self.profile,
            conversation: chat,
            message,
            edit_revision: state.revision,
        };
        version.validate()?;
        Ok(Some(CancelableQueuedText { version, text }))
    }

    /// Resolve a missing response with a read, not another mutation. A
    /// different profile, missing row or previously claimed row is not proof
    /// of cancellation. No token, text or request data is returned.
    pub fn read_queued_text_cancel(
        &self,
        expected: CancelQueuedTextVersion,
    ) -> Result<CancelQueuedTextReadback> {
        expected.validate()?;
        if expected.profile != self.profile {
            return Ok(CancelQueuedTextReadback::Unavailable);
        }
        readback(&self.conn, expected)
    }

    /// Share the same IMMEDIATE writer boundary as first claim, Edit and
    /// new Forward. After the first attempt there is never another chance
    /// to cancel, even if reconciliation restores a raw Queued phase.
    pub fn cancel_queued_text(&mut self, cmd: CancelQueuedText) -> Result<CancelQueuedTextOutcome> {
        use CancelQueuedTextOutcome as Outcome;
        use CancelQueuedTextReadback as Read;
        cmd.validate()?;
        let expected = cmd.expected;
        if expected.profile != self.profile {
            return Ok(Outcome::Unavailable);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match readback(&tx, expected)? {
            Read::Unavailable => return Ok(Outcome::Unavailable),
            Read::Stale => return Ok(Outcome::Stale),
            Read::CanceledLocally => return Ok(Outcome::AlreadyCanceledLocally),
            Read::StillEligible => (),
        }

        // The complete kind/byte checks above and this exact-state CAS run
        // while the same writer lock is held. Never touch the edit/FTS row,
        // pending draft, ready order, lease state, receipts or request key.
        let changed = tx.execute(
            "UPDATE outbox SET canceled_local_ms=?4
             WHERE message_id=?1 AND canceled_local_ms IS NULL
               AND phase=0 AND attempt=0 AND leased_ms IS NULL AND deadline_ms IS NULL
               AND EXISTS (
                   SELECT 1 FROM messages m
                   LEFT JOIN message_text_edits e
                       ON e.message_id=m.id AND e.conversation_id=m.conversation_id
                   WHERE m.id=outbox.message_id AND m.conversation_id=?2
                     AND COALESCE(e.revision,0)=?3
               )",
            params![
                expected.message,
                expected.conversation,
                expected.edit_revision,
                cmd.now_ms
            ],
        )?;
        if changed != 1 {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        Ok(Outcome::CanceledLocally)
    }
}

#[cfg(test)]
mod tests;
