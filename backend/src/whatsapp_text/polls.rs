//! Saved linked poll definitions and exact read-only voting authority.
//! No vote data, protocol secrets or provider handles enter SQLite.
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::fmt;

use super::{Scope, SendTarget, groups, label_valid};
use crate::{ConversationId, Delivery, Error, Message, MessageId, Result, Store};

const QUESTION: usize = 384;
const OPTION: usize = 160;
const MAX_OPTIONS: usize = 12;
const MIN_BLOB: i64 = 11;
const MAX_BLOB: i64 = 2332;
pub(super) const MARKER: &str = "WhatsApp poll";

#[derive(Clone, PartialEq, Eq)]
pub struct Definition {
    pub question: String,
    pub options: Vec<String>,
    pub selectable: u8,
}

impl fmt::Debug for Definition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkedPollDefinition")
            .field("option_count", &self.options.len())
            .field("selectable", &self.selectable)
            .finish_non_exhaustive()
    }
}

#[derive(PartialEq, Eq)]
pub struct VoteReview {
    pub identity: Scope,
    pub definition: Definition,
    pub group: Option<GroupVoteReview>,
}

#[derive(PartialEq, Eq)]
pub struct GroupVoteReview {
    pub author: Scope,
    pub subject: Option<String>,
}

/// Fresh local authority for one already reviewed group. No poll text,
/// choices, provider result or provisional message is written here.
pub struct ReviewedGroupPoll {
    pub route: Vec<u8>,
    pub subject: Option<String>,
}

pub(crate) fn eligible_group_destination(
    account: Scope,
    chat: ConversationId,
    target: &SendTarget,
) -> bool {
    account != [0; 32]
        && chat > 0
        && target.group
        && target.peer != [0; 32]
        && (1..=256).contains(&target.label.len())
}

impl Store {
    pub(crate) fn review_group_poll(
        &self,
        account: Scope,
        chat: ConversationId,
        target: SendTarget,
    ) -> Result<ReviewedGroupPoll> {
        if !eligible_group_destination(account, chat, &target) {
            return Err(Error::MissingReference);
        }
        self.conn
            .query_row(
                "SELECT r.route,g.subject FROM whatsapp_text_routes r
                 JOIN conversations c ON c.id=r.conversation_id
                 LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
                 LEFT JOIN whatsapp_group_observations g ON g.account_scope=r.account_scope AND g.peer=r.peer
                 WHERE r.account_scope=?1 AND r.conversation_id=?2 AND r.peer=?3 AND r.kind=1
                   AND c.label=?4 AND coalesce(p.archived,0)=0
                   AND coalesce(g.posting,0)=0 AND coalesce(g.expiration,0)=0
                   AND length(r.route) BETWEEN 29 AND 96
                   AND (g.subject IS NULL OR length(CAST(g.subject AS BLOB)) BETWEEN 1 AND 120)",
                params![account, chat, target.peer, target.label],
                |row| Ok(ReviewedGroupPoll { route: row.get(0)?, subject: row.get(1)? }),
            )
            .optional()?
            .filter(|proof| {
                proof.subject.as_deref().is_none_or(label_valid)
                    && target.label == groups::group_title(
                        &groups::GroupFacts { subject: proof.subject.clone(), ..Default::default() },
                        chat,
                    )
            })
            .ok_or(Error::MissingReference)
    }

    pub(crate) fn review_direct_poll_vote(
        &self,
        account: Scope,
        peer: Scope,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<VoteReview> {
        if account == [0; 32] || peer == [0; 32] || chat <= 0 || message <= 0 {
            return Err(Error::MissingReference);
        }
        let (identity, encoded) = self
            .conn
            .query_row(
                "SELECT x.own_key,d.definition FROM whatsapp_text_routes r
             JOIN conversations c ON c.id=r.conversation_id
             JOIN messages m ON m.id=?4 AND m.conversation_id=c.id
             JOIN inbound_events i ON i.message_id=m.id
             JOIN whatsapp_message_references x ON x.conversation_id=c.id AND x.message_id=m.id
             JOIN whatsapp_received_polls d ON d.conversation_id=c.id AND d.message_id=m.id
             LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
             WHERE r.account_scope=?1 AND r.peer=?2 AND c.id=?3 AND r.kind=0
               AND coalesce(p.archived,0)=0
               AND m.created_ms>0 AND m.body='WhatsApp poll' AND m.reply_message_id IS NULL
               AND i.stream_key='/whatsapp-in/v1/' || lower(hex(r.peer))
               AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/poll'
               AND x.forwarded=0 AND x.quote_key IS NULL AND x.reply_capsule IS NULL
               AND length(d.definition) BETWEEN ?5 AND ?6
               AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle t WHERE t.message_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_message_references y
                  WHERE y.conversation_id=c.id AND y.own_key=x.own_key AND y.message_id<>m.id)",
                params![account, peer, chat, message, MIN_BLOB, MAX_BLOB],
                |row| Ok((row.get::<_, Scope>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?
            .filter(|(key, _)| *key != [0; 32])
            .ok_or(Error::MissingReference)?;
        let definition = Definition::decode(&encoded).ok_or(Error::InboundLedger)?;
        Ok(VoteReview {
            identity,
            definition,
            group: None,
        })
    }

    pub(crate) fn review_group_poll_vote(
        &self,
        account: Scope,
        chat: ConversationId,
        message: MessageId,
        target: SendTarget,
    ) -> Result<VoteReview> {
        if message <= 0 || !eligible_group_destination(account, chat, &target) {
            return Err(Error::MissingReference);
        }
        let (identity, encoded, author, subject) = self.conn.query_row(
            "SELECT x.own_key,d.definition,a.actor,g.subject
               FROM whatsapp_text_routes r
               JOIN conversations c ON c.id=r.conversation_id
               JOIN messages m ON m.id=?4 AND m.conversation_id=c.id
               JOIN inbound_events i ON i.message_id=m.id
               JOIN whatsapp_message_references x ON x.conversation_id=c.id AND x.message_id=m.id
               JOIN whatsapp_received_polls d ON d.conversation_id=c.id AND d.message_id=m.id
               JOIN whatsapp_group_authors a ON a.conversation_id=c.id AND a.message_id=m.id
               LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
               LEFT JOIN whatsapp_group_observations g ON g.account_scope=r.account_scope AND g.peer=r.peer
               WHERE r.account_scope=?1 AND r.peer=?2 AND c.id=?3 AND r.kind=1
                 AND c.label=?5 AND coalesce(p.archived,0)=0
                 AND coalesce(g.posting,0)=0 AND coalesce(g.expiration,0)=0
                 AND (g.subject IS NULL OR length(CAST(g.subject AS BLOB)) BETWEEN 1 AND 120)
                 AND m.created_ms>0 AND m.body='WhatsApp poll' AND m.reply_message_id IS NULL
                 AND i.stream_key='/whatsapp-group-in/v1/' || lower(hex(r.peer))
                 AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/poll'
                 AND i.sequence>0 AND length(i.event_key)=64 AND i.event_key NOT GLOB '*[^0-9a-f]*'
                 AND i.event_key GLOB '*[1-9a-f]*'
                 AND x.forwarded=0 AND x.quote_kind IS NULL AND x.quote_key IS NULL AND x.reply_capsule IS NULL
                 AND length(d.definition) BETWEEN ?6 AND ?7
                 AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments f WHERE f.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations l WHERE l.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me f WHERE f.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle t WHERE t.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_message_references y
                      WHERE y.conversation_id=c.id AND y.own_key=x.own_key AND y.message_id<>m.id)",
            params![account,target.peer,chat,message,target.label,MIN_BLOB,MAX_BLOB],
            |row| Ok((row.get::<_,Scope>(0)?,row.get::<_,Vec<u8>>(1)?,
                      row.get::<_,Scope>(2)?,row.get::<_,Option<String>>(3)?)),
        ).optional()?.ok_or(Error::MissingReference)?;
        if identity == [0; 32]
            || author == [0; 32]
            || !subject.as_deref().is_none_or(label_valid)
            || target.label
                != groups::group_title(
                    &groups::GroupFacts {
                        subject: subject.clone(),
                        ..Default::default()
                    },
                    chat,
                )
        {
            return Err(Error::MissingReference);
        }
        let definition = Definition::decode(&encoded).ok_or(Error::InboundLedger)?;
        Ok(VoteReview {
            identity,
            definition,
            group: Some(GroupVoteReview { author, subject }),
        })
    }
}

fn valid_text(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.trim() == value
        && !value.chars().any(|ch| {
            ch.is_control()
                || matches!(ch,
            '\u{061c}'|'\u{200e}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}

impl Definition {
    pub(super) fn valid(&self) -> bool {
        (2..=MAX_OPTIONS).contains(&self.options.len())
            && (1..=self.options.len()).contains(&usize::from(self.selectable))
            && valid_text(&self.question, QUESTION)
            && self
                .options
                .iter()
                .enumerate()
                .all(|(i, label)| valid_text(label, OPTION) && !self.options[..i].contains(label))
    }

    pub(super) fn charge(&self) -> usize {
        4 + self.question.len()
            + self
                .options
                .iter()
                .map(|label| label.len() + 2)
                .sum::<usize>()
    }

    fn encode(&self) -> Result<Vec<u8>> {
        if !self.valid() {
            return Err(Error::Invalid("linked poll definition"));
        }
        let mut body = Vec::with_capacity(self.charge());
        body.extend_from_slice(&[self.selectable, self.options.len() as u8]);
        for part in std::iter::once(&self.question).chain(&self.options) {
            body.extend_from_slice(&(part.len() as u16).to_be_bytes());
            body.extend_from_slice(part.as_bytes());
        }
        Ok(body)
    }

    fn decode(body: &[u8]) -> Option<Self> {
        let (&selectable, rest) = body.split_first()?;
        let (&count, mut rest) = rest.split_first()?;
        if !(2..=MAX_OPTIONS).contains(&usize::from(count)) {
            return None;
        }
        let question = read_part(&mut rest, QUESTION)?;
        let options = (0..count)
            .map(|_| read_part(&mut rest, OPTION))
            .collect::<Option<Vec<_>>>()?;
        let found = Self {
            question,
            options,
            selectable,
        };
        (rest.is_empty() && found.valid()).then_some(found)
    }
}

fn read_part(input: &mut &[u8], max: usize) -> Option<String> {
    let current = *input;
    let (prefix, rest) = current.split_at_checked(2)?;
    let size = usize::from(u16::from_be_bytes(prefix.try_into().ok()?));
    if !(1..=max).contains(&size) {
        return None;
    }
    let (value, tail) = rest.split_at_checked(size)?;
    *input = tail;
    Some(std::str::from_utf8(value).ok()?.to_owned())
}

pub(super) fn attest(
    tx: &Transaction<'_>,
    chat: ConversationId,
    message: MessageId,
    poll: Option<&Definition>,
    applied: bool,
) -> Result<()> {
    if applied {
        if let Some(poll) = poll {
            tx.execute("INSERT INTO whatsapp_received_polls(message_id,conversation_id,definition) VALUES(?1,?2,?3)",
                params![message,chat,poll.encode()?])?;
        }
        return Ok(());
    }
    let prior = tx
        .query_row(
            "SELECT CASE WHEN length(definition) BETWEEN ?3 AND ?4 THEN definition ELSE x'' END
           FROM whatsapp_received_polls WHERE message_id=?1 AND conversation_id=?2",
            params![message, chat, MIN_BLOB, MAX_BLOB],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?;
    if prior != poll.map(Definition::encode).transpose()? {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(crate) fn decorate(conn: &Connection, rows: &mut [Message]) -> Result<()> {
    let is_poll = |row: &Message| {
        !row.revoked_on_whatsapp
            && matches!(
                row.delivery,
                Delivery::WhatsAppPollReceived | Delivery::WhatsAppGroupPollReceived
            )
    };
    if !rows.iter().any(is_poll) {
        return Ok(());
    }
    let mut read = conn.prepare_cached(
        "SELECT definition FROM whatsapp_received_polls WHERE message_id=?1 AND conversation_id=?2
            AND length(definition) BETWEEN ?3 AND ?4",
    )?;
    for row in rows.iter_mut().filter(|row| is_poll(row)) {
        if row.body != MARKER || row.edited_on_whatsapp || row.received_media.is_some() {
            return Err(Error::InboundLedger);
        }
        let bytes = read
            .query_row(
                params![row.id, row.conversation, MIN_BLOB, MAX_BLOB],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?
            .ok_or(Error::InboundLedger)?;
        row.linked_poll = Some(Definition::decode(&bytes).ok_or(Error::InboundLedger)?);
    }
    Ok(())
}
