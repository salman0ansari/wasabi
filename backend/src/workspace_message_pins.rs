//! Single private Workspace pin for an exact saved local text message.

use std::{cmp::Ordering, fmt};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{ConversationId, Error, MessageContext, MessageId, Result, Store, local_chat_names};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0021-workspace-message-pins.sql");

const SUMMARY_BYTES: usize = 160;
const REVEAL_RADIUS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WorkspacePinVersion {
    profile: [u8; 16],
    local_origin: [u8; 16],
    chat: ConversationId,
    revision: i64,
}

impl fmt::Debug for WorkspacePinVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspacePinVersion")
            .finish_non_exhaustive()
    }
}

impl WorkspacePinVersion {
    /// Never reveal token fields or order snapshots across two owners.
    pub fn compare(self, other: Self) -> Option<Ordering> {
        (self.profile == other.profile
            && self.local_origin == other.local_origin
            && self.chat == other.chat)
            .then_some(self.revision.cmp(&other.revision))
    }

    pub(crate) fn validate_shape(self) -> Result<()> {
        if self.chat <= 0 || self.revision < 0 || self.local_origin == [0; 16] {
            return Err(Error::Invalid("workspace message-pin scope/revision"));
        }
        Ok(())
    }

    fn validate(self, profile: [u8; 16]) -> Result<()> {
        self.validate_shape()?;
        if self.profile != profile {
            return Err(Error::Invalid("workspace message-pin scope/revision"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinTarget {
    None,
    Saved(MessageId),
    /// A real stored pin whose anchor cannot safely be shown. No anchor leaks.
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspacePinState {
    pub version: WorkspacePinVersion,
    pub target: PinTarget,
}

#[derive(PartialEq, Eq)]
pub struct WorkspacePinSnapshot {
    pub state: WorkspacePinState,
    pub summary: Option<String>,
}

impl fmt::Debug for WorkspacePinSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspacePinSnapshot")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetWorkspacePinOutcome {
    Applied(WorkspacePinState),
    Unchanged(WorkspacePinState),
    Stale(WorkspacePinState),
}

#[derive(PartialEq, Eq)]
pub enum WorkspacePinReveal {
    Exact {
        state: WorkspacePinState,
        context: MessageContext,
    },
    Stale(WorkspacePinState),
    Unavailable(WorkspacePinState),
}

impl fmt::Debug for WorkspacePinReveal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspacePinReveal").finish_non_exhaustive()
    }
}

fn owner(
    conn: &Connection,
    profile: [u8; 16],
    chat: ConversationId,
    expected_origin: Option<[u8; 16]>,
) -> Result<[u8; 16]> {
    let stored: Option<Option<[u8; 16]>> = conn
        .query_row(
            "SELECT CASE WHEN typeof(request_key)='blob' AND length(request_key)=16
                         AND request_key<>X'00000000000000000000000000000000'
                         THEN request_key END
             FROM local_chat_creations WHERE conversation_id=?1",
            [chat],
            |row| row.get(0),
        )
        .optional()?;
    let key = stored
        .ok_or(Error::MissingReference)?
        .ok_or(Error::Invalid("workspace message-pin origin"))?;
    if expected_origin.is_some_and(|expected| expected != key) {
        // Stop at proof of the wrong local origin; do not touch a
        // replacement chat's label, pin marker or saved message.
        return Err(Error::Invalid("workspace message-pin owner changed"));
    }
    // The typed reader validates the ledger, canonical label/origin,
    // creation-key shape and absence of a group on this same snapshot.
    if local_chat_names::read_name(conn, profile, chat)?.is_none() {
        return Err(Error::MissingReference);
    }
    Ok(key)
}

fn valid_saved_text(conn: &Connection, chat: ConversationId, message: MessageId) -> Result<bool> {
    // Exact scoped PK probes only. No current body fetch and no direction
    // fallback. A valid terminal local cancel is still saved history.
    let valid: Option<bool> = conn
        .query_row(
            "SELECT CASE
                WHEN a.message_id IS NOT NULL THEN 0
                WHEN i.message_id IS NOT NULL AND o.message_id IS NULL THEN 1
                WHEN i.message_id IS NULL AND typeof(o.phase)='integer' AND o.phase BETWEEN 0 AND 5
                     AND typeof(o.attempt)='integer' AND o.attempt>=0
                     AND typeof(o.ready_ms)='integer' AND o.ready_ms>=0
                     AND ((o.phase=1 AND typeof(o.leased_ms)='integer'
                                     AND typeof(o.deadline_ms)='integer'
                                     AND o.leased_ms>=0 AND o.deadline_ms>o.leased_ms)
                          OR (o.phase<>1 AND o.leased_ms IS NULL AND o.deadline_ms IS NULL))
                     AND (o.canceled_local_ms IS NULL OR
                          (typeof(o.canceled_local_ms)='integer' AND o.canceled_local_ms>=0
                           AND o.phase=0 AND o.attempt=0
                           AND o.leased_ms IS NULL AND o.deadline_ms IS NULL))
                     THEN 1
                ELSE 0 END
             FROM messages m
             LEFT JOIN inbound_events i ON i.message_id=m.id
             LEFT JOIN outbox o ON o.message_id=m.id
             LEFT JOIN message_images a ON a.message_id=m.id
             WHERE m.conversation_id=?1 AND m.id=?2",
            params![chat, message],
            |row| row.get(0),
        )
        .optional()?;
    Ok(valid.unwrap_or(false))
}

fn read(
    conn: &Connection,
    profile: [u8; 16],
    chat: ConversationId,
    local_origin: [u8; 16],
) -> Result<WorkspacePinState> {
    let stored: Option<(Option<i64>, i64)> = conn
        .query_row(
            "SELECT message_id, revision FROM workspace_message_pins WHERE conversation_id=?1",
            [chat],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (target, revision) = match stored {
        None => (PinTarget::None, 0),
        Some((None, revision)) if revision > 0 => (PinTarget::None, revision),
        Some((Some(id), revision)) if id > 0 && revision > 0 => (
            if valid_saved_text(conn, chat, id)? {
                PinTarget::Saved(id)
            } else {
                PinTarget::Unavailable
            },
            revision,
        ),
        Some(_) => return Err(Error::Invalid("stored workspace message pin")),
    };
    Ok(WorkspacePinState {
        version: WorkspacePinVersion {
            profile,
            local_origin,
            chat,
            revision,
        },
        target,
    })
}

fn snippet(body: &str) -> Option<String> {
    let mut result = String::with_capacity(SUMMARY_BYTES);
    for ch in body.trim().chars() {
        let ch = if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            ' '
        } else {
            ch
        };
        if result.len() + ch.len_utf8() > SUMMARY_BYTES - '…'.len_utf8() {
            result.push('…');
            break;
        }
        result.push(ch);
    }
    let text = result.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

impl Store {
    /// First prove the exact profile-local direct-chat owner, then optional
    /// marker and bounded preview in one read-only SQLite snapshot.
    pub fn workspace_pin(&self, chat: ConversationId) -> Result<WorkspacePinSnapshot> {
        if chat <= 0 {
            return Err(Error::Invalid("workspace message-pin scope"));
        }
        let tx = self.conn.unchecked_transaction()?;
        let local_origin = owner(&tx, self.profile, chat, None)?;
        let state = read(&tx, self.profile, chat, local_origin)?;
        let summary = if let PinTarget::Saved(id) = state.target {
            // context_around is a single SELECT on this same connection.
            let context = self.context_around(chat, id, 0)?;
            if context.anchor != id
                || context.rows.len() != 1
                || context.rows[0].id != id
                || context.rows[0].conversation != chat
            {
                return Err(Error::Invalid("workspace message-pin preview scope"));
            }
            snippet(&context.rows[0].body)
        } else {
            None
        };
        tx.commit()?;
        Ok(WorkspacePinSnapshot { state, summary })
    }

    /// Explicit set/replace/clear. No message, claim, draft, FTS, profile
    /// title, receipt, star, unread or reading mutation is involved.
    pub fn set_workspace_pin(
        &mut self,
        expected: WorkspacePinVersion,
        desired: Option<MessageId>,
    ) -> Result<SetWorkspacePinOutcome> {
        expected.validate(self.profile)?;
        if desired.is_some_and(|id| id <= 0) {
            return Err(Error::Invalid("workspace message-pin target"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let local_origin = owner(
            &tx,
            self.profile,
            expected.chat,
            Some(expected.local_origin),
        )?;
        let current = read(&tx, self.profile, expected.chat, local_origin)?;
        if current.version != expected {
            return Ok(SetWorkspacePinOutcome::Stale(current));
        }
        let requested = desired.map_or(PinTarget::None, PinTarget::Saved);
        if current.target == requested {
            return Ok(SetWorkspacePinOutcome::Unchanged(current));
        }
        if let Some(id) = desired
            && !valid_saved_text(&tx, expected.chat, id)?
        {
            return Err(Error::MissingReference);
        }
        let revision = expected
            .revision
            .checked_add(1)
            .ok_or(Error::Invalid("workspace message-pin revision exhausted"))?;
        let changed = if expected.revision == 0 {
            tx.execute(
                "INSERT INTO workspace_message_pins(conversation_id,message_id,revision)
                 VALUES(?1,?2,?3)",
                params![expected.chat, desired, revision],
            )?
        } else {
            tx.execute(
                "UPDATE workspace_message_pins SET message_id=?2,revision=?3
                 WHERE conversation_id=?1 AND revision=?4",
                params![expected.chat, desired, revision, expected.revision],
            )?
        };
        if changed != 1 {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        Ok(SetWorkspacePinOutcome::Applied(WorkspacePinState {
            version: WorkspacePinVersion {
                revision,
                ..expected
            },
            target: requested,
        }))
    }

    /// Explicit bounded exact reveal, with version and anchor checked in this
    /// read snapshot. Showing it is not a history/reading/selection command.
    pub fn reveal_workspace_pin(
        &self,
        expected: WorkspacePinVersion,
    ) -> Result<WorkspacePinReveal> {
        expected.validate(self.profile)?;
        let tx = self.conn.unchecked_transaction()?;
        let local_origin = owner(
            &tx,
            self.profile,
            expected.chat,
            Some(expected.local_origin),
        )?;
        let state = read(&tx, self.profile, expected.chat, local_origin)?;
        if state.version != expected {
            return Ok(WorkspacePinReveal::Stale(state));
        }
        let PinTarget::Saved(id) = state.target else {
            return Ok(WorkspacePinReveal::Unavailable(state));
        };
        let context = self.context_around(expected.chat, id, REVEAL_RADIUS)?;
        if context.anchor != id
            || context.rows.len() > REVEAL_RADIUS * 2 + 1
            || !context.rows.iter().any(|row| row.id == id)
            || !context.rows.windows(2).all(|pair| pair[0].id < pair[1].id)
            || context
                .rows
                .iter()
                .any(|row| row.conversation != expected.chat)
        {
            return Err(Error::Invalid("workspace message-pin reveal scope"));
        }
        tx.commit()?;
        Ok(WorkspacePinReveal::Exact { state, context })
    }
}

#[cfg(test)]
mod tests;
