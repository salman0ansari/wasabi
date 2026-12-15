//! Local per-recipient receipt fixtures. Outbox acceptance only enables
//! enrollment; it never implies participant delivery or read status.

use std::{cmp::Ordering, fmt, num::NonZeroU32};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{ConversationId, Delivery, MessageId, Store};

pub const MAX_FIXTURE_RECIPIENTS: usize = 256;

/// A local synthetic slot, not an account, contact, or device identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FixtureRecipientId(NonZeroU32);

impl FixtureRecipientId {
    pub fn new(value: u32) -> Option<Self> {
        NonZeroU32::new(value).map(Self)
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixtureReceiptScope {
    pub conversation: ConversationId,
    pub message: MessageId,
}

/// Pending can only be created by explicit enrollment, not by an observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureObservation {
    Delivered,
    Read,
}

#[repr(i64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FixtureProgress {
    Pending = 0,
    Delivered = 1,
    Read = 2,
}

impl From<FixtureObservation> for FixtureProgress {
    fn from(value: FixtureObservation) -> Self {
        match value {
            FixtureObservation::Delivered => Self::Delivered,
            FixtureObservation::Read => Self::Read,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixtureReceipt {
    pub recipient: FixtureRecipientId,
    pub progress: FixtureProgress,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FixtureReceiptView {
    /// No explicit roster exists; recipient counts are unknown.
    Untracked,
    /// Sorted by recipient slot. The explicit roster may be empty.
    Tracked(Vec<FixtureReceipt>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FixtureReceiptCounts {
    pub pending: usize,
    pub delivered_only: usize,
    pub read: usize,
}

impl FixtureReceiptView {
    pub fn counts(&self) -> Option<FixtureReceiptCounts> {
        let Self::Tracked(receipts) = self else {
            return None;
        };
        let mut counts = FixtureReceiptCounts::default();
        for item in receipts {
            match item.progress {
                FixtureProgress::Pending => counts.pending += 1,
                FixtureProgress::Delivered => counts.delivered_only += 1,
                FixtureProgress::Read => counts.read += 1,
            }
        }
        Some(counts)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureEnrollment {
    Created,
    Unchanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureUpdate {
    Advanced,
    Duplicate,
    Stale,
}

/// Diagnostics contain neither SQLite details nor message content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureReceiptError {
    InvalidScope,
    MissingMessage,
    NotOutgoing,
    NotAccepted,
    InvalidRoster,
    RosterConflict,
    Untracked,
    NotEnrolled,
    Storage,
}

impl fmt::Display for FixtureReceiptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidScope => "Invalid fixture receipt scope",
            Self::MissingMessage => "No message exists in the requested conversation",
            Self::NotOutgoing => "Fixture receipts are for outgoing messages only",
            Self::NotAccepted => "The local outbox has not accepted this message",
            Self::InvalidRoster => "The fixture roster exceeds its limit or repeats a recipient",
            Self::RosterConflict => "The message already has a different fixture roster",
            Self::Untracked => "The message has no enrolled fixture roster",
            Self::NotEnrolled => "The fixture recipient is not enrolled for this message",
            Self::Storage => "The local receipt ledger could not be accessed",
        })
    }
}

impl std::error::Error for FixtureReceiptError {}

impl From<rusqlite::Error> for FixtureReceiptError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

type Result<T> = std::result::Result<T, FixtureReceiptError>;

impl Store {
    /// Record an immutable recipient snapshot. Repeating the same set,
    /// irrespective of order, does not write or reset existing progress.
    pub fn enroll_receipt_roster(
        &mut self,
        scope: FixtureReceiptScope,
        recipients: &[FixtureRecipientId],
    ) -> Result<FixtureEnrollment> {
        if recipients.len() > MAX_FIXTURE_RECIPIENTS {
            return Err(FixtureReceiptError::InvalidRoster);
        }
        let mut recipients = recipients.to_vec();
        recipients.sort_unstable();
        if recipients.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(FixtureReceiptError::InvalidRoster);
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_confirmed(&tx, scope)?;
        if has_roster(&tx, scope)? {
            let old = load_members(&tx, scope.message)?;
            if old.iter().map(|row| row.recipient).eq(recipients) {
                return Ok(FixtureEnrollment::Unchanged);
            }
            return Err(FixtureReceiptError::RosterConflict);
        }

        tx.execute(
            "INSERT INTO fixture_receipt_rosters(message_id, conversation_id) VALUES (?1, ?2)",
            params![scope.message, scope.conversation],
        )?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO fixture_receipt_members(message_id, recipient) VALUES (?1, ?2)",
            )?;
            for recipient in recipients {
                insert.execute(params![scope.message, recipient.get()])?;
            }
        }
        tx.commit()?;
        Ok(FixtureEnrollment::Created)
    }

    /// Apply an explicit local observation to an enrolled recipient.
    /// Read can arrive first and dominates later delivery observations.
    pub fn record_fixture_receipt(
        &mut self,
        scope: FixtureReceiptScope,
        recipient: FixtureRecipientId,
        observed: FixtureObservation,
    ) -> Result<FixtureUpdate> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_confirmed(&tx, scope)?;
        if !has_roster(&tx, scope)? {
            return Err(FixtureReceiptError::Untracked);
        }
        let old = tx
            .query_row(
                "SELECT progress FROM fixture_receipt_members WHERE message_id=?1 AND recipient=?2",
                params![scope.message, recipient.get()],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .map(parse_progress)
            .transpose()?
            .ok_or(FixtureReceiptError::NotEnrolled)?;
        let observed = FixtureProgress::from(observed);
        match observed.cmp(&old) {
            Ordering::Equal => Ok(FixtureUpdate::Duplicate),
            Ordering::Less => Ok(FixtureUpdate::Stale),
            Ordering::Greater => {
                let changed = tx.execute(
                    "UPDATE fixture_receipt_members SET progress=?1
                     WHERE message_id=?2 AND recipient=?3 AND progress=?4",
                    params![observed as i64, scope.message, recipient.get(), old as i64],
                )?;
                if changed != 1 {
                    return Err(FixtureReceiptError::Storage);
                }
                tx.commit()?;
                Ok(FixtureUpdate::Advanced)
            }
        }
    }

    /// Read from one SQLite snapshot without reading the message's content.
    pub fn fixture_receipts(&self, scope: FixtureReceiptScope) -> Result<FixtureReceiptView> {
        let tx = self.conn.unchecked_transaction()?;
        require_confirmed(&tx, scope)?;
        let view = if has_roster(&tx, scope)? {
            FixtureReceiptView::Tracked(load_members(&tx, scope.message)?)
        } else {
            FixtureReceiptView::Untracked
        };
        tx.commit()?;
        Ok(view)
    }
}

fn require_confirmed(conn: &Connection, scope: FixtureReceiptScope) -> Result<()> {
    use FixtureReceiptError as E;
    if scope.conversation <= 0 || scope.message <= 0 {
        return Err(E::InvalidScope);
    }
    let status = conn
        .query_row(
            "SELECT o.phase, EXISTS(SELECT 1 FROM inbound_events WHERE message_id=m.id),
                    o.canceled_local_ms IS NOT NULL
             FROM messages m LEFT JOIN outbox o ON o.message_id=m.id
             WHERE m.conversation_id=?1 AND m.id=?2",
            params![scope.conversation, scope.message],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            },
        )
        .optional()?;
    match status {
        None => Err(E::MissingMessage),
        Some((None, true, false)) => Err(E::NotOutgoing),
        Some((Some(phase), false, false)) if phase == Delivery::Confirmed as i64 => Ok(()),
        Some((Some(_), false, _)) => Err(E::NotAccepted),
        Some(_) => Err(E::Storage),
    }
}

fn has_roster(conn: &Connection, scope: FixtureReceiptScope) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM fixture_receipt_rosters
         WHERE message_id=?1 AND conversation_id=?2)",
        params![scope.message, scope.conversation],
        |row| row.get(0),
    )?)
}

fn load_members(conn: &Connection, message: MessageId) -> Result<Vec<FixtureReceipt>> {
    let mut stmt = conn.prepare(
        "SELECT recipient, progress FROM fixture_receipt_members WHERE message_id=?1
         ORDER BY recipient LIMIT ?2",
    )?;
    let values = stmt.query_map(params![message, MAX_FIXTURE_RECIPIENTS as i64 + 1], |row| {
        Ok((row.get::<_, u32>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut receipts = Vec::new();
    for value in values {
        let (recipient, progress) = value?;
        if receipts.len() == MAX_FIXTURE_RECIPIENTS {
            return Err(FixtureReceiptError::Storage);
        }
        receipts.push(FixtureReceipt {
            recipient: FixtureRecipientId::new(recipient).ok_or(FixtureReceiptError::Storage)?,
            progress: parse_progress(progress)?,
        });
    }
    Ok(receipts)
}

fn parse_progress(value: i64) -> Result<FixtureProgress> {
    match value {
        0 => Ok(FixtureProgress::Pending),
        1 => Ok(FixtureProgress::Delivered),
        2 => Ok(FixtureProgress::Read),
        _ => Err(FixtureReceiptError::Storage),
    }
}

#[cfg(test)]
mod tests;
