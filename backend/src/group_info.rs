//! Local fixture group details. A synthetic roster slot is not an account
//! identity. The private description is only read for currently enrolled
//! viewers; ordinary conversation and poll queries still see just the label.

use std::{cmp::Ordering, fmt};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{
    ConversationId, Error, Result, Store,
    groups::{FixtureActorId, FixtureRole, MAX_FIXTURE_MEMBERS},
};

pub(crate) const MIGRATION: &str = include_str!("../migrations/0022-fixture-group-info.sql");

pub const MAX_GROUP_TITLE_BYTES: usize = 160;
pub const MAX_GROUP_DESCRIPTION_BYTES: usize = 512;

/// A read observation, available to any enrolled viewer. No write authority.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GroupInfoStamp {
    profile: [u8; 16],
    chat: ConversationId,
    incarnation: [u8; 16],
    viewer: FixtureActorId,
    info_revision: i64,
    roster_revision: i64,
}

impl GroupInfoStamp {
    /// Order snapshots only within the exact profile, group incarnation and
    /// viewer. Both counters are monotonic within this scope.
    pub fn compare(self, other: Self) -> Option<Ordering> {
        (self.profile == other.profile
            && self.chat == other.chat
            && self.incarnation == other.incarnation
            && self.viewer == other.viewer)
            .then_some(
                (self.info_revision, self.roster_revision)
                    .cmp(&(other.info_revision, other.roster_revision)),
            )
    }
}

impl fmt::Debug for GroupInfoStamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GroupInfoStamp").finish_non_exhaustive()
    }
}

/// An exact editor observation, not authority to bypass a current roster
/// check. A role change invalidates it even if that role is later restored.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GroupInfoVersion(GroupInfoStamp);

impl GroupInfoVersion {
    pub fn compare(self, other: Self) -> Option<Ordering> {
        self.0.compare(other.0)
    }

    pub(crate) fn validate_actor(self, actor: FixtureActorId) -> Result<()> {
        if self.0.viewer != actor {
            return Err(Error::MissingReference);
        }
        validate_scope(self.0.chat)
    }
}

impl fmt::Debug for GroupInfoVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GroupInfoVersion").finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct GroupInfo {
    pub title: String,
    pub description: Option<String>,
    pub role: FixtureRole,
    pub stamp: GroupInfoStamp,
    pub edit: Option<GroupInfoVersion>,
}

impl fmt::Debug for GroupInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GroupInfo").finish_non_exhaustive()
    }
}

impl GroupInfo {
    fn new(
        title: String,
        description: Option<String>,
        role: FixtureRole,
        stamp: GroupInfoStamp,
    ) -> Self {
        Self {
            title,
            description,
            role,
            stamp,
            edit: can_edit(role).then_some(GroupInfoVersion(stamp)),
        }
    }
}

#[derive(Clone, Copy)]
pub enum GroupTitle<'a> {
    Keep,
    Set(&'a str),
}

#[derive(Clone, Copy)]
pub enum GroupDescription<'a> {
    Keep,
    Set(&'a str),
    Clear,
}

#[derive(Clone, Copy)]
pub struct GroupInfoPatch<'a> {
    pub title: GroupTitle<'a>,
    pub description: GroupDescription<'a>,
}

impl<'a> GroupInfoPatch<'a> {
    pub(crate) fn validated(self) -> Result<Self> {
        Ok(Self {
            title: match self.title {
                GroupTitle::Keep => GroupTitle::Keep,
                GroupTitle::Set(raw) => GroupTitle::Set(
                    plain_line(raw, MAX_GROUP_TITLE_BYTES)
                        .ok_or(Error::Invalid("fixture group title"))?,
                ),
            },
            description: match self.description {
                GroupDescription::Keep => GroupDescription::Keep,
                GroupDescription::Clear => GroupDescription::Clear,
                GroupDescription::Set(raw) => GroupDescription::Set(
                    plain_line(raw, MAX_GROUP_DESCRIPTION_BYTES)
                        .ok_or(Error::Invalid("fixture group description"))?,
                ),
            },
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SetGroupInfoOutcome {
    Applied(GroupInfo),
    Unchanged(GroupInfo),
    /// No private data travels in this reply. Refresh explicitly if desired.
    Stale,
}

pub(crate) fn validate_scope(chat: ConversationId) -> Result<()> {
    if chat <= 0 {
        return Err(Error::Invalid("fixture group info scope"));
    }
    Ok(())
}

fn plain_line(raw: &str, max: usize) -> Option<&str> {
    if raw.len() > max
        || raw
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return None;
    }
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn can_edit(role: FixtureRole) -> bool {
    matches!(role, FixtureRole::Admin | FixtureRole::Owner)
}

struct Authority {
    role: Option<i64>,
    incarnation: Option<[u8; 16]>,
    roster_revision: Option<i64>,
    info_revision: Option<i64>,
    valid_roster: bool,
    overlapping_direct: bool,
}

fn authority(conn: &Connection, chat: ConversationId, viewer: FixtureActorId) -> Result<Authority> {
    conn.query_row(
        "SELECT CASE WHEN m.role BETWEEN 0 AND 2 THEN m.role END,
                CASE WHEN length(i.incarnation)=16
                          AND i.incarnation<>X'00000000000000000000000000000000'
                     THEN i.incarnation END,
                CASE WHEN g.revision>0 THEN g.revision END,
                CASE WHEN i.revision>=0 THEN i.revision END,
                (SELECT count(*) BETWEEN 1 AND ?3 AND min(role)>=0 AND max(role)=2
                 FROM (SELECT role FROM fixture_group_members
                       WHERE conversation_id=g.conversation_id ORDER BY actor LIMIT ?3+1)),
                EXISTS(SELECT 1 FROM local_chat_creations direct
                       WHERE direct.conversation_id=g.conversation_id)
         FROM fixture_groups g
         JOIN fixture_group_members m ON m.conversation_id=g.conversation_id AND m.actor=?2
         LEFT JOIN fixture_group_info i ON i.conversation_id=g.conversation_id
         WHERE g.conversation_id=?1",
        params![chat, viewer.get(), MAX_FIXTURE_MEMBERS as i64],
        |row| {
            Ok(Authority {
                role: row.get(0)?,
                incarnation: row.get(1)?,
                roster_revision: row.get(2)?,
                info_revision: row.get(3)?,
                valid_roster: row.get(4)?,
                overlapping_direct: row.get(5)?,
            })
        },
    )
    .optional()?
    .ok_or(Error::MissingReference)
}

impl Authority {
    fn verify(
        self,
        profile: [u8; 16],
        chat: ConversationId,
        viewer: FixtureActorId,
        expected: Option<GroupInfoVersion>,
    ) -> Result<(FixtureRole, GroupInfoStamp)> {
        let bad = Error::Invalid("stored fixture group info");
        // An old edit cannot distinguish absence from malformed identity
        // on a replacement group, and never proceeds to its live metadata.
        if expected.is_some_and(|version| Some(version.0.incarnation) != self.incarnation) {
            return Err(Error::MissingReference);
        }
        let Some(incarnation) = self.incarnation else {
            return Err(bad);
        };
        let role = match self.role {
            Some(0) => FixtureRole::Member,
            Some(1) => FixtureRole::Admin,
            Some(2) => FixtureRole::Owner,
            _ => return Err(bad),
        };
        if expected.is_some() && !can_edit(role) {
            return Err(Error::MissingReference);
        }
        let (Some(roster_revision), Some(info_revision)) =
            (self.roster_revision, self.info_revision)
        else {
            return Err(bad);
        };
        if !self.valid_roster || self.overlapping_direct {
            return Err(bad);
        }
        Ok((
            role,
            GroupInfoStamp {
                profile,
                chat,
                incarnation,
                viewer,
                info_revision,
                roster_revision,
            },
        ))
    }
}

/// Call only after enrollment (and edit eligibility/version for a write)
/// in the same transaction. Bound corrupt rows before materializing strings.
fn read_fields(conn: &Connection, chat: ConversationId) -> Result<(String, Option<String>)> {
    let fields = conn
        .query_row(
            "SELECT CASE WHEN length(CAST(c.label AS BLOB)) BETWEEN 1 AND ?2 THEN c.label END,
                    CASE WHEN i.revision>0 AND length(CAST(i.description AS BLOB)) BETWEEN 1 AND ?3
                         THEN i.description END,
                    i.description IS NULL
             FROM fixture_group_info i JOIN conversations c ON c.id=i.conversation_id
             WHERE i.conversation_id=?1",
            params![
                chat,
                MAX_GROUP_TITLE_BYTES as i64,
                MAX_GROUP_DESCRIPTION_BYTES as i64
            ],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            },
        )
        .optional()?;
    match fields {
        // Old group creation allowed control characters other than NUL and
        // did not canonicalize whitespace. Keep old valid labels verbatim.
        Some((Some(title), description, null_description))
            if !title.trim().is_empty()
                && !title.contains('\0')
                && description.as_deref().map_or(null_description, |text| {
                    plain_line(text, MAX_GROUP_DESCRIPTION_BYTES) == Some(text)
                }) =>
        {
            Ok((title, description))
        }
        _ => Err(Error::Invalid("stored fixture group info fields")),
    }
}

impl Store {
    pub fn fixture_group_info(
        &self,
        chat: ConversationId,
        viewer: FixtureActorId,
    ) -> Result<GroupInfo> {
        validate_scope(chat)?;
        let tx = self.conn.unchecked_transaction()?;
        let (role, stamp) =
            authority(&tx, chat, viewer)?.verify(self.profile, chat, viewer, None)?;
        let (title, description) = read_fields(&tx, chat)?;
        tx.commit()?;
        Ok(GroupInfo::new(title, description, role, stamp))
    }

    pub fn set_fixture_group_info(
        &mut self,
        actor: FixtureActorId,
        expected: GroupInfoVersion,
        patch: GroupInfoPatch<'_>,
    ) -> Result<SetGroupInfoOutcome> {
        expected.validate_actor(actor)?;
        if expected.0.profile != self.profile {
            return Err(Error::MissingReference);
        }
        let patch = patch.validated()?;
        let chat = expected.0.chat;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (role, stamp) =
            authority(&tx, chat, actor)?.verify(self.profile, chat, actor, Some(expected))?;
        if stamp != expected.0 {
            return Ok(SetGroupInfoOutcome::Stale);
        }
        let (old_title, old_description) = read_fields(&tx, chat)?;
        let title = match patch.title {
            GroupTitle::Keep => old_title.as_str(),
            GroupTitle::Set(title) => title,
        };
        let description = match patch.description {
            GroupDescription::Keep => old_description.as_deref(),
            GroupDescription::Set(text) => Some(text),
            GroupDescription::Clear => None,
        };
        if title == old_title.as_str() && description == old_description.as_deref() {
            let info = GroupInfo::new(old_title, old_description, role, stamp);
            return Ok(SetGroupInfoOutcome::Unchanged(info));
        }

        let next = stamp
            .info_revision
            .checked_add(1)
            .ok_or(Error::Invalid("fixture group info revision"))?;
        if title != old_title.as_str()
            && tx.execute(
                "UPDATE conversations SET label=?2 WHERE id=?1 AND label=?3",
                params![chat, title, old_title],
            )? != 1
        {
            return Err(Error::Conflict);
        }
        if tx.execute(
            "UPDATE fixture_group_info SET revision=?2, description=?3
             WHERE conversation_id=?1 AND incarnation=?4 AND revision=?5",
            params![
                chat,
                next,
                description,
                stamp.incarnation,
                stamp.info_revision
            ],
        )? != 1
        {
            return Err(Error::Conflict);
        }
        let info = GroupInfo::new(
            title.to_owned(),
            description.map(str::to_owned),
            role,
            GroupInfoStamp {
                info_revision: next,
                ..stamp
            },
        );
        tx.commit()?;
        Ok(SetGroupInfoOutcome::Applied(info))
    }
}

#[cfg(test)]
mod tests;
