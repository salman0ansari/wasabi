//! Independent, deliberately created local conversations. No phone number,
//! contact claim, account identity, delivery or invitation goes with a row.

use std::fmt;

use rusqlite::{TransactionBehavior, params};

use crate::{
    ConversationId, Error, Result, Store,
    conversation_identity::{FIRST_ALLOCATED_CONVERSATION, next_allocated_conversation},
    local_chat_names::{record_origin, stored_name},
};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0013-local-chat-creations.sql");
const LABEL_BYTES: usize = 160;
const MAX_PAGE: usize = 100;

pub struct CreateLocalChat<'a> {
    /// The caller's explicit creation attempt, not a contact identifier.
    pub request_key: [u8; 16],
    pub label: &'a str,
}

impl<'a> CreateLocalChat<'a> {
    /// Called on borrowed input before actor dispatch and again before
    /// storage. The byte cap applies before trimming or owned copies.
    pub(crate) fn validated_label(&self) -> Result<&'a str> {
        if self.request_key == [0; 16] {
            return Err(Error::Invalid("local chat request identity"));
        }
        canonical_label(self.label).ok_or(Error::Invalid("local chat label"))
    }
}

pub(crate) fn canonical_label(label: &str) -> Option<&str> {
    if label.len() > LABEL_BYTES
        || label
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return None;
    }
    let trimmed = label.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[derive(Clone, PartialEq, Eq)]
pub struct LocalChat {
    pub id: ConversationId,
    pub label: String,
}

impl fmt::Debug for LocalChat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalChat")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LocalChatCursor {
    profile: [u8; 16],
    through: ConversationId,
}

impl fmt::Debug for LocalChatCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalChatCursor")
            .field("through", &self.through)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct LocalChats {
    pub rows: Vec<LocalChat>,
    pub next: Option<LocalChatCursor>,
}

pub(crate) fn validate_limit(limit: usize) -> Result<()> {
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err(Error::Invalid("local chat page limit"));
    }
    Ok(())
}

fn decode_chat(row: &rusqlite::Row<'_>) -> Result<LocalChat> {
    let id = row.get(0)?;
    let label: String = row.get(1)?;
    let is_group: bool = row.get(2)?;
    // A direct creation must never have an attached fixture-group record,
    // even if foreign data were manually altered outside the typed API.
    if id < FIRST_ALLOCATED_CONVERSATION || is_group {
        return Err(Error::Invalid("stored local chat identity"));
    }
    if canonical_label(&label) != Some(&*label) {
        return Err(Error::Invalid("stored local chat label"));
    }
    Ok(LocalChat { id, label })
}

impl Store {
    pub fn create_local_chat(&mut self, request: CreateLocalChat<'_>) -> Result<LocalChat> {
        let label = request.validated_label()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior = {
            let mut stmt = tx.prepare(
                "SELECT l.conversation_id,
                        CASE WHEN length(CAST(c.label AS BLOB)) BETWEEN 1 AND 160 THEN c.label END,
                        g.conversation_id IS NOT NULL,
                        CASE WHEN length(CAST(n.creation_label AS BLOB)) BETWEEN 1 AND 160
                             THEN n.creation_label END,
                        CASE WHEN typeof(n.name_revision)='integer' AND n.name_revision>=0
                             THEN n.name_revision END
                 FROM local_chat_creations l
                 LEFT JOIN conversations c ON c.id = l.conversation_id
                 LEFT JOIN fixture_groups g ON g.conversation_id = c.id
                 LEFT JOIN local_chat_names n ON n.conversation_id = l.conversation_id
                 WHERE l.request_key = ?1",
            )?;
            let mut rows = stmt.query([request.request_key])?;
            rows.next()?
                .map(|row| {
                    let chat = decode_chat(row)?;
                    let (original, _) = stored_name(&chat.label, row.get(3)?, row.get(4)?)
                        .ok_or(Error::Invalid("stored local chat creation name"))?;
                    Ok::<_, Error>((chat, original))
                })
                .transpose()?
        };
        if let Some((prior, original)) = prior {
            if original != label {
                return Err(Error::Conflict);
            }
            tx.commit()?;
            return Ok(prior);
        }

        let id = next_allocated_conversation(&tx)?
            .ok_or(Error::Invalid("local conversation identity space"))?;
        tx.execute(
            "INSERT INTO conversations(id,label) VALUES(?1,?2)",
            params![id, label],
        )?;
        tx.execute(
            "INSERT INTO local_chat_creations(request_key,conversation_id) VALUES(?1,?2)",
            params![request.request_key, id],
        )?;
        record_origin(&tx, id, label)?;
        tx.commit()?;
        Ok(LocalChat {
            id,
            label: label.to_owned(),
        })
    }

    pub fn local_chat(&self, chat: ConversationId) -> Result<Option<LocalChat>> {
        if chat <= 0 {
            return Err(Error::Invalid("local chat identity"));
        }
        if chat < FIRST_ALLOCATED_CONVERSATION {
            return Ok(None);
        }
        let mut stmt = self.conn.prepare(
            "SELECT l.conversation_id, c.label, g.conversation_id IS NOT NULL
             FROM local_chat_creations l
             LEFT JOIN conversations c ON c.id = l.conversation_id
             LEFT JOIN fixture_groups g ON g.conversation_id = c.id
             WHERE l.conversation_id = ?1",
        )?;
        let mut rows = stmt.query([chat])?;
        rows.next()?.map(decode_chat).transpose()
    }

    /// Newest allocated ID first. A newly appended conversation cannot
    /// move an older page, and a cursor belongs to exactly one profile.
    pub fn local_chat_page(
        &self,
        after: Option<LocalChatCursor>,
        limit: usize,
    ) -> Result<LocalChats> {
        validate_limit(limit)?;
        if after.is_some_and(|cursor| cursor.profile != self.profile) {
            return Err(Error::Invalid("local chat cursor scope"));
        }
        let through = after.map_or(i64::MAX, |cursor| cursor.through);
        let mut stmt = self.conn.prepare(
            "SELECT l.conversation_id, c.label, g.conversation_id IS NOT NULL
             FROM local_chat_creations l
             LEFT JOIN conversations c ON c.id = l.conversation_id
             LEFT JOIN fixture_groups g ON g.conversation_id = c.id
             WHERE l.conversation_id <= ?1
             ORDER BY l.conversation_id DESC
             LIMIT ?2",
        )?;
        let mut iter = stmt.query(params![through, limit as i64 + 1])?;
        let mut rows = Vec::with_capacity(limit);
        while let Some(row) = iter.next()? {
            let chat = decode_chat(row)?;
            if rows.len() == limit {
                // The extra row becomes the first candidate on the next
                // page. Its identity remains a stable inclusive upper bound.
                return Ok(LocalChats {
                    rows,
                    next: Some(LocalChatCursor {
                        profile: self.profile,
                        through: chat.id,
                    }),
                });
            }
            rows.push(chat);
        }
        Ok(LocalChats { rows, next: None })
    }
}

#[cfg(test)]
mod tests;
