//! User-local conversation preferences and monotonic read markers. Never
//! emit a network receipt; an incoming row only becomes read when the caller
//! explicitly advances the same conversation through a durable message ID.

use std::fmt;

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::{ConversationId, Error, MessageId, Store};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0005-inbox-state.sql");
pub(crate) const FAVOURITES_MIGRATION: &str =
    include_str!("../migrations/0015-conversation-favourites.sql");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Preferences {
    pub revision: i64,
    pub pinned: bool,
    pub archived: bool,
    pub muted: bool,
    pub marked_unread: bool,
    pub read_through: MessageId,
    /// Local list membership, independent of pin, archive and message stars.
    pub favourite: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Pin(bool),
    Favourite(bool),
    Archive(bool),
    Mute(bool),
    MarkUnread(bool),
    ReadThrough(MessageId),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    Inbox,
    Unread,
    Groups,
    Archived,
    Favourites,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConversationKind {
    Direct,
    FixtureGroup,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ChatSummary {
    pub id: ConversationId,
    pub label: String,
    pub kind: ConversationKind,
    pub preferences: Preferences,
    pub latest: Option<MessageId>,
    pub unread: i64,
}

impl fmt::Debug for ChatSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatSummary")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("latest", &self.latest)
            .field("unread", &self.unread)
            .field("preferences", &self.preferences)
            .finish_non_exhaustive()
    }
}

/// An opaque seek anchor for the same private profile and inbox filter.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    profile: [u8; 16],
    filter: Filter,
    pinned: bool,
    latest: MessageId,
    id: ConversationId,
}

impl fmt::Debug for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cursor")
            .field("filter", &self.filter)
            .field("pinned", &self.pinned)
            .field("latest", &self.latest)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Page {
    pub rows: Vec<ChatSummary>,
    pub next: Option<Cursor>,
}

#[derive(Debug)]
pub enum UpdateError {
    Stale { current: Preferences },
    Store(Error),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stale { .. } => f.write_str("Conversation changed; refresh it before retrying"),
            Self::Store(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<Error> for UpdateError {
    fn from(value: Error) -> Self {
        Self::Store(value)
    }
}

impl From<rusqlite::Error> for UpdateError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Store(value.into())
    }
}

fn read_prefs(conn: &rusqlite::Connection, chat: ConversationId) -> crate::Result<Preferences> {
    conn.query_row(
        "SELECT COALESCE(p.revision,0), COALESCE(p.pinned,0),
                COALESCE(p.archived,0), COALESCE(p.muted,0),
                COALESCE(p.mark_unread,0), COALESCE(p.read_through,0), COALESCE(p.favourite,0)
         FROM conversations c LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
         WHERE c.id=?1",
        [chat],
        |r| {
            Ok(Preferences {
                revision: r.get(0)?,
                pinned: r.get(1)?,
                archived: r.get(2)?,
                muted: r.get(3)?,
                marked_unread: r.get(4)?,
                read_through: r.get(5)?,
                favourite: r.get(6)?,
            })
        },
    )
    .optional()?
    .ok_or(Error::MissingReference)
}

fn read_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChatSummary> {
    let latest: i64 = row.get(8)?;
    Ok(ChatSummary {
        id: row.get(0)?,
        label: row.get(1)?,
        kind: if row.get(10)? {
            ConversationKind::FixtureGroup
        } else {
            ConversationKind::Direct
        },
        preferences: Preferences {
            revision: row.get(2)?,
            pinned: row.get(3)?,
            archived: row.get(4)?,
            muted: row.get(5)?,
            marked_unread: row.get(6)?,
            read_through: row.get(7)?,
            favourite: row.get(11)?,
        },
        latest: (latest > 0).then_some(latest),
        unread: row.get(9)?,
    })
}

impl Store {
    pub fn conversation_preferences(&self, chat: ConversationId) -> crate::Result<Preferences> {
        if chat <= 0 {
            return Err(Error::Invalid("conversation"));
        }
        read_prefs(&self.conn, chat)
    }

    /// Read an exact saved conversation without inspecting unrelated pages.
    /// Count and read marker come from the same SQLite statement snapshot.
    pub fn conversation_summary(&self, chat: ConversationId) -> crate::Result<ChatSummary> {
        if chat <= 0 {
            return Err(Error::Invalid("conversation"));
        }
        self.conn
            .query_row(
                "SELECT c.id, c.label, COALESCE(p.revision,0), COALESCE(p.pinned,0),
                        COALESCE(p.archived,0), COALESCE(p.muted,0), COALESCE(p.mark_unread,0),
                        COALESCE(p.read_through,0),
                        COALESCE((SELECT m.id FROM messages m WHERE m.conversation_id=c.id
                                  ORDER BY m.id DESC LIMIT 1),0),
                        (SELECT COUNT(*) FROM messages m JOIN inbound_events i ON m.id=i.message_id
                         WHERE m.conversation_id=c.id AND m.id>COALESCE(p.read_through,0)),
                        EXISTS(SELECT 1 FROM fixture_groups g WHERE g.conversation_id=c.id),
                        COALESCE(p.favourite,0)
                 FROM conversations c LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
                 WHERE c.id=?1",
                [chat],
                read_summary,
            )
            .optional()?
            .ok_or(Error::MissingReference)
    }

    pub fn update_conversation(
        &mut self,
        chat: ConversationId,
        expected_revision: i64,
        change: Change,
    ) -> Result<Preferences, UpdateError> {
        if chat <= 0 || expected_revision < 0 {
            return Err(Error::Invalid("conversation revision").into());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = read_prefs(&tx, chat)?;
        if old.revision != expected_revision {
            return Err(UpdateError::Stale { current: old });
        }
        let mut new = old;
        match change {
            Change::Pin(pinned) => new.pinned = pinned,
            Change::Favourite(favourite) => new.favourite = favourite,
            Change::Archive(archived) => new.archived = archived,
            Change::Mute(muted) => new.muted = muted,
            Change::MarkUnread(mark) => new.marked_unread = mark,
            Change::ReadThrough(id) => {
                if id <= 0 {
                    return Err(Error::Invalid("read marker").into());
                }
                let valid: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM messages WHERE id=?1 AND conversation_id=?2)",
                    params![id, chat],
                    |r| r.get(0),
                )?;
                if !valid {
                    return Err(Error::MissingReference.into());
                }
                if id >= old.read_through {
                    new.read_through = id;
                    new.marked_unread = false;
                }
            }
        }
        if new != old {
            new.revision = old
                .revision
                .checked_add(1)
                .ok_or(Error::Invalid("conversation revision"))?;
            tx.execute(
                "INSERT INTO conversation_preferences(
                   conversation_id,revision,pinned,archived,muted,mark_unread,read_through,favourite
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
                 ON CONFLICT(conversation_id) DO UPDATE SET
                    revision=excluded.revision,
                    pinned=excluded.pinned,
                    archived=excluded.archived,
                    muted=excluded.muted,
                    mark_unread=excluded.mark_unread,
                    read_through=excluded.read_through,
                    favourite=excluded.favourite",
                params![
                    chat,
                    new.revision,
                    new.pinned,
                    new.archived,
                    new.muted,
                    new.marked_unread,
                    new.read_through,
                    new.favourite
                ],
            )?;
        }
        tx.commit()?;
        Ok(new)
    }

    /// Stable keyset within a stationary inbox, latest row first with pinned
    /// first. Favourites exclude archived chats before pagination.
    /// Refresh from the first page after a membership, composition
    /// or sort-key change. Never treat an unread badge as a read receipt.
    pub fn list_conversations(
        &self,
        filter: Filter,
        after: Option<Cursor>,
        limit: usize,
    ) -> crate::Result<Page> {
        if !(1..=200).contains(&limit) {
            return Err(Error::Invalid("inbox limit"));
        }
        if after
            .is_some_and(|position| position.filter != filter || position.profile != self.profile)
        {
            return Err(Error::Invalid("inbox cursor scope"));
        }
        let category = match filter {
            Filter::Inbox => 0,
            Filter::Unread => 1,
            Filter::Archived => 2,
            Filter::Groups => 3,
            Filter::Favourites => 4,
        };
        let mut stmt = self.conn.prepare(
            "WITH base AS (
                 SELECT c.id, c.label, COALESCE(p.revision,0) AS revision,
                        COALESCE(p.pinned,0) AS pin, COALESCE(p.archived,0) AS archive,
                        COALESCE(p.muted,0) AS mute, COALESCE(p.mark_unread,0) AS mark,
                        COALESCE(p.read_through,0) AS read_through,
                        COALESCE(p.favourite,0) AS favourite,
                        EXISTS(SELECT 1 FROM fixture_groups g WHERE g.conversation_id=c.id) AS in_group,
                        COALESCE((SELECT m.id FROM messages m WHERE m.conversation_id=c.id
                                  ORDER BY m.id DESC LIMIT 1),0) AS latest
                 FROM conversations c LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
                 WHERE COALESCE(p.archived,0)=(?1=2)
                   AND (?1<>4 OR COALESCE(p.favourite,0)=1)
             ), inbox AS (
                 SELECT b.*, (SELECT COUNT(*) FROM messages m
                              JOIN inbound_events i ON m.id=i.message_id
                              WHERE m.conversation_id=b.id AND m.id>b.read_through) AS unread
                 FROM base b
                 WHERE ?2 IS NULL OR pin<?2 OR (pin=?2 AND
                       (latest<?3 OR (latest=?3 AND id>?4)))
             )
             SELECT id,label,revision,pin,archive,mute,mark,read_through,latest,unread,in_group,favourite
             FROM inbox WHERE (?1<>1 OR mark=1 OR unread>0) AND (?1<>3 OR in_group)
             ORDER BY pin DESC, latest DESC, id ASC LIMIT ?5",
        )?;
        let mut rows = stmt
            .query_map(
                params![
                    category,
                    after.map(|a| a.pinned),
                    after.map(|a| a.latest),
                    after.map(|a| a.id),
                    limit as i64 + 1
                ],
                read_summary,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next = if rows.len() > limit {
            rows.truncate(limit);
            rows.last().map(|c| Cursor {
                profile: self.profile,
                filter,
                pinned: c.preferences.pinned,
                latest: c.latest.unwrap_or(0),
                id: c.id,
            })
        } else {
            None
        };
        Ok(Page { rows, next })
    }
}

#[cfg(test)]
mod tests;
