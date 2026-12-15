//! One atomic local text forward to two through five independently reviewed
//! Inbox destinations. This does not send, infer recipients, or expose source
//! identity in a copy. Ordinary one-destination Forward keeps its own API.

use super::{
    Connection, ConversationId, Error, ForwardSource, MessageId, OptionalExtension, Result,
    SendText, Sha256, Store, TransactionBehavior, fmt, forward_source_fingerprint,
    insert_text_outbox, params, read_source, validate_source, validate_time,
};
use crate::{conversation_identity::FIRST_ALLOCATED_CONVERSATION, local_chat_names};
use sha2::Digest;

pub const MIN_FORWARD_DESTINATIONS: usize = 2;
pub const MAX_FORWARD_DESTINATIONS: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Targets {
    ids: [ConversationId; MAX_FORWARD_DESTINATIONS],
    len: u8,
}

impl Targets {
    pub(crate) fn checked(source: ForwardSource, targets: &[ConversationId]) -> Result<Self> {
        validate_source(source.conversation, source.message)?;
        if !(MIN_FORWARD_DESTINATIONS..=MAX_FORWARD_DESTINATIONS).contains(&targets.len()) {
            return Err(Error::Invalid("forward batch size"));
        }
        let mut ids = [0; MAX_FORWARD_DESTINATIONS];
        ids[..targets.len()].copy_from_slice(targets);
        let used = &mut ids[..targets.len()];
        used.sort_unstable();
        if used.iter().any(|id| *id <= 0 || *id == source.conversation)
            || used.windows(2).any(|pair| pair[0] == pair[1])
        {
            return Err(Error::Invalid("forward batch targets"));
        }
        Ok(Self {
            ids,
            len: targets.len() as u8,
        })
    }

    pub(crate) fn as_slice(&self) -> &[ConversationId] {
        &self.ids[..usize::from(self.len)]
    }
}

/// Exact reviewed source, canonical target set, and current target metadata
/// epoch. No embedded names, descriptions, bodies or permission to send.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ForwardBatchReview {
    source: ForwardSource,
    targets: Targets,
    source_prefs_revision: i64,
    destination_epoch: [u8; 32],
}

#[derive(PartialEq, Eq)]
pub struct ForwardBatchTarget {
    pub conversation: ConversationId,
    pub title: String,
}

#[derive(PartialEq, Eq)]
pub struct PreparedForwardBatch {
    pub review: ForwardBatchReview,
    pub targets: Vec<ForwardBatchTarget>,
}

/// Keep the full frozen request across an unknown outcome. The key and time
/// are caller-defined for explicit replay; the internal slot keys are not.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ForwardBatch {
    pub review: ForwardBatchReview,
    pub request_key: [u8; 16],
    pub now_ms: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ForwardBatchCopy {
    pub conversation: ConversationId,
    pub message: MessageId,
}

#[derive(PartialEq, Eq)]
pub enum ForwardBatchOutcome {
    QueuedLocally { copies: Vec<ForwardBatchCopy> },
    AlreadyStored { copies: Vec<ForwardBatchCopy> },
}

#[derive(PartialEq, Eq)]
pub enum ForwardBatchReceipt {
    /// No retained outputs under any of the five keys. Physical deletion
    /// outside the supported app/Store can't prove that a past batch never
    /// existed. A future delete feature must retain independent receipts.
    Missing,
    Stored {
        copies: Vec<ForwardBatchCopy>,
    },
}

macro_rules! redact_debug {
    ($($ty:ident),+ $(,)?) => {
        $(impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($ty)).finish_non_exhaustive()
            }
        })+
    };
}

redact_debug!(
    ForwardBatchReview,
    ForwardBatchTarget,
    PreparedForwardBatch,
    ForwardBatch,
    ForwardBatchCopy,
    ForwardBatchOutcome,
    ForwardBatchReceipt,
);

impl ForwardBatch {
    pub(crate) fn validate(self) -> Result<()> {
        if self.request_key == [0; 16] {
            return Err(Error::Invalid("forward batch key"));
        }
        // Tokens are minted only from a checked, immutable canonical set.
        validate_time(self.now_ms)
    }

    fn validate_profile(self, profile: [u8; 16]) -> Result<()> {
        self.validate()?;
        if self.review.source.profile != profile {
            return Err(Error::Invalid("forward batch scope"));
        }
        Ok(())
    }

    fn intent(self, slot: usize, chat: ConversationId) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"wasabi/forward-batch/slot-receipt/v1\0");
        hash.update(self.review.source.profile);
        hash.update(self.review.source.conversation.to_be_bytes());
        hash.update(self.review.source.message.to_be_bytes());
        hash.update(self.review.source.body_digest);
        hash.update(self.review.source_prefs_revision.to_be_bytes());
        hash.update(self.request_key);
        hash.update(self.now_ms.to_be_bytes());
        hash.update([self.review.targets.len]);
        for target in self.review.targets.as_slice() {
            hash.update(target.to_be_bytes());
        }
        hash.update(self.review.destination_epoch);
        hash.update([slot as u8]);
        hash.update(chat.to_be_bytes());
        hash.finalize().into()
    }
}

fn slot_keys(key: [u8; 16]) -> [String; MAX_FORWARD_DESTINATIONS] {
    // Public text, Draft, image and single Forward request validation rejects
    // '/'. Inbound's only internal key namespace starts with '/inbound/'.
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut prefix = String::from("/forward-batch/v1/");
    for byte in key {
        prefix.push(char::from(HEX[usize::from(byte >> 4)]));
        prefix.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    std::array::from_fn(|slot| format!("{prefix}/{slot}"))
}

struct Destination {
    prefs_revision: i64,
    kind: u8,
    origin: [u8; 16],
    revision: i64,
}

fn destination(row: &rusqlite::Row<'_>, chat: ConversationId, title: &str) -> Result<Destination> {
    let prefs_revision: i64 = row.get(1)?;
    let direct: bool = row.get(2)?;
    let group: bool = row.get(6)?;
    let (kind, origin, revision) = match (direct, group) {
        (true, false) if chat >= FIRST_ALLOCATED_CONVERSATION => {
            let origin: Option<[u8; 16]> = row.get(3)?;
            let prior: Option<String> = row.get(4)?;
            let revision: Option<i64> = row.get(5)?;
            let (_, revision) = local_chat_names::stored_name(title, prior, revision)
                .ok_or(Error::MissingReference)?;
            (1, origin.ok_or(Error::MissingReference)?, revision)
        }
        (false, true) => {
            let origin: Option<[u8; 16]> = row.get(7)?;
            let revision: Option<i64> = row.get(8)?;
            (
                2,
                origin.ok_or(Error::MissingReference)?,
                revision
                    .filter(|value| *value >= 0)
                    .ok_or(Error::MissingReference)?,
            )
        }
        _ => return Err(Error::MissingReference),
    };
    if title.trim().is_empty() || title.contains('\0') || prefs_revision < 0 {
        return Err(Error::MissingReference);
    }
    Ok(Destination {
        prefs_revision,
        kind,
        origin,
        revision,
    })
}

const DESTINATION_SQL: &str = "SELECT
       CASE WHEN length(CAST(c.label AS BLOB)) BETWEEN 1 AND 160 THEN c.label END,
       COALESCE(p.revision,0),
       l.conversation_id IS NOT NULL,
       CASE WHEN length(l.request_key)=16 AND l.request_key<>zeroblob(16) THEN l.request_key END,
       CASE WHEN length(CAST(n.creation_label AS BLOB)) BETWEEN 1 AND 160 THEN n.creation_label END,
       n.name_revision,
       g.conversation_id IS NOT NULL,
       CASE WHEN length(i.incarnation)=16 AND i.incarnation<>zeroblob(16) THEN i.incarnation END,
       i.revision
 FROM conversations c
 LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
 LEFT JOIN local_chat_creations l ON l.conversation_id=c.id
 LEFT JOIN local_chat_names n ON n.conversation_id=c.id
 LEFT JOIN fixture_groups g ON g.conversation_id=c.id
 LEFT JOIN fixture_group_info i ON i.conversation_id=g.conversation_id
 WHERE c.id=?1 AND COALESCE(p.archived,0)=0";

fn read_destinations(
    conn: &Connection,
    targets: Targets,
) -> Result<([u8; 32], Vec<ForwardBatchTarget>)> {
    let mut hash = Sha256::new();
    hash.update(b"wasabi/forward-batch/reviewed-destinations/v1\0");
    hash.update([targets.len]);
    let mut visible = Vec::with_capacity(usize::from(targets.len));
    let mut statement = conn.prepare_cached(DESTINATION_SQL)?;
    for &conversation in targets.as_slice() {
        let mut rows = statement.query([conversation])?;
        let row = rows.next()?.ok_or(Error::MissingReference)?;
        let title: Option<String> = row.get(0)?;
        let title = title.ok_or(Error::MissingReference)?;
        let meta = destination(row, conversation, &title)?;
        hash.update(conversation.to_be_bytes());
        hash.update([meta.kind]);
        hash.update(meta.origin);
        hash.update(meta.revision.to_be_bytes());
        hash.update(meta.prefs_revision.to_be_bytes());
        hash.update((title.len() as u16).to_be_bytes());
        hash.update(title.as_bytes());
        visible.push(ForwardBatchTarget {
            conversation,
            title,
        });
    }
    Ok((hash.finalize().into(), visible))
}

const SOURCE_INBOX_SQL: &str = "SELECT COALESCE(p.revision,0)
 FROM conversations c LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
 WHERE c.id=?1 AND COALESCE(p.archived,0)=0 AND COALESCE(p.revision,0)>=0";

fn source_inbox_revision(conn: &Connection, chat: ConversationId) -> Result<i64> {
    conn.query_row(SOURCE_INBOX_SQL, [chat], |r| r.get(0))
        .optional()?
        .ok_or(Error::MissingReference)
}

fn read_current_source(conn: &Connection, source: ForwardSource) -> Result<String> {
    // Stronger metadata guard for the new Batch path only. No template, PNG,
    // detached row, or corrupt overlay becomes a source fallback.
    use crate::local_message_info::{LocalMessageContent, LocalMessageState, read_info};
    let info = read_info(conn, source.conversation, source.message)?;
    if info.content != LocalMessageContent::Text
        || info.state == LocalMessageState::OutgoingCanceledLocally
    {
        return Err(Error::MissingReference);
    }
    let (body, revision) = read_source(conn, source.conversation, source.message)?;
    if forward_source_fingerprint(&body, revision) != source.body_digest {
        return Err(Error::Conflict);
    }
    Ok(body)
}

const SLOT_SQL: &str = "SELECT m.id,
       CASE WHEN m.conversation_id=?2 AND m.created_ms=?3 AND m.reply_message_id IS NULL
                 AND f.conversation_id=?2 AND f.intent=?4
                 AND EXISTS (
                     SELECT 1 FROM outbox o WHERE o.message_id=m.id AND o.canceled_local_ms IS NULL
                     AND typeof(o.phase)='integer' AND o.phase BETWEEN 0 AND 5
                     AND typeof(o.attempt)='integer' AND o.attempt>=0
                     AND typeof(o.ready_ms)='integer' AND o.ready_ms>=0
                     AND (o.attempt>0 OR (o.phase=0 AND o.ready_ms=m.created_ms))
                     AND ((o.phase=1 AND typeof(o.leased_ms)='integer' AND typeof(o.deadline_ms)='integer'
                          AND o.leased_ms>=0 AND o.deadline_ms>o.leased_ms)
                          OR (o.phase<>1 AND o.leased_ms IS NULL AND o.deadline_ms IS NULL))
                 )
                 AND NOT EXISTS (SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
                 AND NOT EXISTS (SELECT 1 FROM message_images a WHERE a.message_id=m.id)
                 AND NOT EXISTS (SELECT 1 FROM message_text_edits e WHERE e.message_id=m.id)
            THEN 1 ELSE 0 END
 FROM messages m LEFT JOIN forward_text_enqueues f ON f.message_id=m.id
 WHERE m.request_key=?1";

fn lookup_batch(
    conn: &Connection,
    cmd: ForwardBatch,
    keys: &[String; MAX_FORWARD_DESTINATIONS],
) -> Result<ForwardBatchReceipt> {
    let active = cmd.review.targets.as_slice();
    let mut copies = Vec::with_capacity(active.len());
    let mut any = false;
    let mut invalid = false;
    let mut statement = conn.prepare_cached(SLOT_SQL)?;
    // Even if the requested set shrinks, inspect unused slots for remnants.
    // Never compose across different read snapshots or fill a partial batch.
    for (slot, key) in keys.iter().enumerate() {
        let chat = active.get(slot).copied().unwrap_or(0);
        let intent = cmd.intent(slot, chat);
        let found = statement
            .query_row(params![key, chat, cmd.now_ms, intent.as_slice()], |r| {
                Ok((r.get::<_, MessageId>(0)?, r.get::<_, bool>(1)?))
            })
            .optional()?;
        if let Some((message, exact)) = found {
            any = true;
            if chat > 0 && message > 0 && exact {
                copies.push(ForwardBatchCopy {
                    conversation: chat,
                    message,
                });
            } else {
                invalid = true;
            }
        }
    }
    if !any {
        Ok(ForwardBatchReceipt::Missing)
    } else if invalid || copies.len() != active.len() {
        Err(Error::Conflict)
    } else {
        Ok(ForwardBatchReceipt::Stored { copies })
    }
}

impl Store {
    /// Review an exact other-chat set under the same profile's read snapshot.
    /// No body or receipt identity is returned. Raw selections are not yet
    /// authority to queue a batch; the caller must confirm these labels.
    pub fn prepare_forward_batch(
        &self,
        source: ForwardSource,
        targets: &[ConversationId],
    ) -> Result<PreparedForwardBatch> {
        let target_set = Targets::checked(source, targets)?;
        if source.profile != self.profile {
            return Err(Error::Invalid("forward batch scope"));
        }
        let tx = self.conn.unchecked_transaction()?;
        let source_prefs_revision = source_inbox_revision(&tx, source.conversation)?;
        read_current_source(&tx, source)?;
        let (destination_epoch, targets) = read_destinations(&tx, target_set)?;
        tx.commit()?;
        Ok(PreparedForwardBatch {
            review: ForwardBatchReview {
                source,
                targets: target_set,
                source_prefs_revision,
                destination_epoch,
            },
            targets,
        })
    }

    /// One read-only snapshot. Old exact stored results are independent of
    /// source existence or current destination label/Archive eligibility.
    pub fn forward_batch_receipt(&self, cmd: ForwardBatch) -> Result<ForwardBatchReceipt> {
        cmd.validate_profile(self.profile)?;
        let keys = slot_keys(cmd.request_key);
        let tx = self.conn.unchecked_transaction()?;
        let found = lookup_batch(&tx, cmd, &keys)?;
        tx.commit()?;
        Ok(found)
    }

    /// All inputs and current eligibilities settle before the first insert.
    /// The existing text+index+outbox operation and every slot receipt share
    /// one IMMEDIATE transaction; replay is inert, never an implicit retry.
    pub fn enqueue_forward_batch(&mut self, cmd: ForwardBatch) -> Result<ForwardBatchOutcome> {
        cmd.validate_profile(self.profile)?;
        let keys = slot_keys(cmd.request_key);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let ForwardBatchReceipt::Stored { copies } = lookup_batch(&tx, cmd, &keys)? {
            return Ok(ForwardBatchOutcome::AlreadyStored { copies });
        }
        if source_inbox_revision(&tx, cmd.review.source.conversation)?
            != cmd.review.source_prefs_revision
        {
            return Err(Error::Conflict);
        }
        let (destination_epoch, _) = read_destinations(&tx, cmd.review.targets)?;
        if destination_epoch != cmd.review.destination_epoch {
            return Err(Error::Conflict);
        }
        let body = read_current_source(&tx, cmd.review.source)?;
        let target_ids = cmd.review.targets.as_slice();
        let mut copies = Vec::with_capacity(target_ids.len());
        for (slot, (&conversation, request_key)) in target_ids.iter().zip(&keys).enumerate() {
            // Bypass only the public grammar for our own fixed reserved key.
            // Exact review and rechecks above already validate the destination,
            // time and body; Forward never copies any reply reference.
            let message = insert_text_outbox(
                &tx,
                SendText {
                    conversation,
                    request_key,
                    text: &body,
                    reply_to: None,
                    now_ms: cmd.now_ms,
                },
            )?;
            let intent = cmd.intent(slot, conversation);
            tx.execute(
                "INSERT INTO forward_text_enqueues(message_id,conversation_id,intent) VALUES(?1,?2,?3)",
                params![message, conversation, intent.as_slice()],
            )?;
            copies.push(ForwardBatchCopy {
                conversation,
                message,
            });
        }
        tx.commit()?;
        Ok(ForwardBatchOutcome::QueuedLocally { copies })
    }
}

#[cfg(test)]
mod tests;
