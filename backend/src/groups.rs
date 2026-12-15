//! Local group fixtures, not account authorization. A supplied actor is a
//! synthetic roster slot; callers must not treat it as a verified identity.

use std::{fmt, num::NonZeroU32};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::{ConversationId, Store};

pub const MAX_FIXTURE_MEMBERS: usize = 256;
const FIRST_ALLOCATED_CONVERSATION: i64 = 1_024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FixtureActorId(NonZeroU32);

impl FixtureActorId {
    pub fn new(value: u32) -> Option<Self> {
        NonZeroU32::new(value).map(Self)
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }
}

#[repr(i64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureRole {
    Member = 0,
    Admin = 1,
    Owner = 2,
}

/// Expected revision belongs to one local profile and one conversation.
/// This is a concurrency token, not permission to act on behalf of anyone.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FixtureGroupRevision {
    profile: [u8; 16],
    conversation: ConversationId,
    revision: i64,
}

impl FixtureGroupRevision {
    pub fn conversation(self) -> ConversationId {
        self.conversation
    }

    pub fn number(self) -> i64 {
        self.revision
    }
}

impl fmt::Debug for FixtureGroupRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixtureGroupRevision")
            .field("conversation", &self.conversation)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixtureMember {
    pub actor: FixtureActorId,
    pub role: FixtureRole,
}

#[derive(PartialEq, Eq)]
pub struct FixtureGroup {
    pub label: String,
    pub revision: FixtureGroupRevision,
    /// Sorted by local actor slot.
    pub members: Vec<FixtureMember>,
}

impl fmt::Debug for FixtureGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixtureGroup")
            .field("revision", &self.revision)
            .field("member_count", &self.members.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureGroupChange {
    /// Add a regular member. An existing member's role is never reset.
    Add(FixtureActorId),
    Remove(FixtureActorId),
    SetRole {
        member: FixtureActorId,
        role: FixtureRole,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureGroupUpdate {
    Applied(FixtureGroupRevision),
    Unchanged(FixtureGroupRevision),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureGroupError {
    InvalidConversation,
    InvalidLabel,
    ConversationExists,
    NotAccessible,
    Forbidden,
    StaleRevision,
    MissingMember,
    LastOwner,
    GroupFull,
    RevisionExhausted,
    IdentityExhausted,
    Storage,
}

impl fmt::Display for FixtureGroupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidConversation => "Invalid local group conversation",
            Self::InvalidLabel => "Invalid local group label",
            Self::ConversationExists => "The local conversation identifier is already in use",
            Self::NotAccessible => "This fixture group is not accessible",
            Self::Forbidden => "The fixture actor cannot make this roster change",
            Self::StaleRevision => "The fixture group revision is no longer current",
            Self::MissingMember => "The fixture member is not enrolled",
            Self::LastOwner => "The fixture group must retain an owner",
            Self::GroupFull => "The fixture group has reached its member limit",
            Self::RevisionExhausted => "The fixture group revision cannot advance",
            Self::IdentityExhausted => "The local conversation identifier space is full",
            Self::Storage => "The local group roster could not be accessed",
        })
    }
}

impl std::error::Error for FixtureGroupError {}

impl From<rusqlite::Error> for FixtureGroupError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

type Result<T> = std::result::Result<T, FixtureGroupError>;

impl Store {
    /// Atomically reserve a new conversation, group identity, and owner.
    /// Existing conversations are never repurposed, including on duplicate
    /// submission; the caller can re-read an enrolled group's current state.
    pub fn create_fixture_group(
        &mut self,
        conversation: ConversationId,
        label: &str,
        owner: FixtureActorId,
    ) -> Result<FixtureGroupRevision> {
        use FixtureGroupError as E;
        if conversation <= 0 {
            return Err(E::InvalidConversation);
        }
        validate_label(label)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM conversations WHERE id=?1)",
            [conversation],
            |row| row.get(0),
        )?;
        if existing {
            return Err(E::ConversationExists);
        }
        insert_group(&tx, conversation, label, owner)?;
        tx.commit()?;
        Ok(FixtureGroupRevision {
            profile: self.profile,
            conversation,
            revision: 1,
        })
    }

    /// Allocate beyond existing conversation IDs and the reserved bootstrap
    /// fixture range. Allocation and group creation share the same write lock.
    pub fn create_allocated_fixture_group(
        &mut self,
        label: &str,
        owner: FixtureActorId,
    ) -> Result<FixtureGroupRevision> {
        validate_label(label)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let high: i64 =
            tx.query_row("SELECT COALESCE(MAX(id),0) FROM conversations", [], |row| {
                row.get(0)
            })?;
        let conversation = high
            .max(FIRST_ALLOCATED_CONVERSATION - 1)
            .checked_add(1)
            .ok_or(FixtureGroupError::IdentityExhausted)?;
        insert_group(&tx, conversation, label, owner)?;
        tx.commit()?;
        Ok(FixtureGroupRevision {
            profile: self.profile,
            conversation,
            revision: 1,
        })
    }

    /// List this group's members only for an enrolled synthetic viewer.
    /// A missing group and an unenrolled caller intentionally look alike.
    pub fn fixture_group(
        &self,
        conversation: ConversationId,
        viewer: FixtureActorId,
    ) -> Result<FixtureGroup> {
        use FixtureGroupError as E;
        if conversation <= 0 {
            return Err(E::InvalidConversation);
        }
        let tx = self.conn.unchecked_transaction()?;
        let (label, revision) = tx
            .query_row(
                "SELECT c.label, g.revision FROM fixture_groups g
                 JOIN conversations c ON c.id=g.conversation_id
                 JOIN fixture_group_members m ON m.conversation_id=g.conversation_id AND m.actor=?2
                 WHERE g.conversation_id=?1",
                params![conversation, viewer.get()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
            .ok_or(E::NotAccessible)?;
        let members = load_members(&tx, conversation)?;
        if !members
            .iter()
            .any(|member| member.role == FixtureRole::Owner)
        {
            return Err(E::Storage);
        }
        tx.commit()?;
        Ok(FixtureGroup {
            label,
            revision: FixtureGroupRevision {
                profile: self.profile,
                conversation,
                revision,
            },
            members,
        })
    }

    /// Owner: add/remove members and set roles except for loss of last owner.
    /// Admin: add regular members and remove only regular members.
    /// Member: read the roster only. No operation bypasses the revision CAS.
    pub fn change_fixture_group(
        &mut self,
        actor: FixtureActorId,
        expected: FixtureGroupRevision,
        change: FixtureGroupChange,
    ) -> Result<FixtureGroupUpdate> {
        use FixtureGroupError as E;
        use FixtureGroupUpdate::{Applied, Unchanged};
        use FixtureRole::{Admin, Member, Owner};
        let conversation = expected.conversation;
        if expected.profile != self.profile {
            return Err(E::StaleRevision);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (current, actor_role) = tx
            .query_row(
                "SELECT g.revision, m.role FROM fixture_groups g
                 JOIN fixture_group_members m ON m.conversation_id=g.conversation_id AND m.actor=?2
                 WHERE g.conversation_id=?1",
                params![conversation, actor.get()],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
            .ok_or(E::NotAccessible)?;
        let actor_role = decode_role(actor_role)?;
        if actor_role == Member
            || (actor_role == Admin && matches!(change, FixtureGroupChange::SetRole { .. }))
        {
            return Err(E::Forbidden);
        }
        if current != expected.revision {
            return Err(E::StaleRevision);
        }
        let member = match change {
            FixtureGroupChange::Add(member)
            | FixtureGroupChange::Remove(member)
            | FixtureGroupChange::SetRole { member, .. } => member,
        };
        let old = member_role(&tx, conversation, member)?;
        let new = match change {
            FixtureGroupChange::Add(_) if old.is_some() => return Ok(Unchanged(expected)),
            FixtureGroupChange::Add(_) => {
                let count: i64 = tx.query_row(
                    "SELECT count(*) FROM fixture_group_members WHERE conversation_id=?1",
                    [conversation],
                    |row| row.get(0),
                )?;
                if count >= MAX_FIXTURE_MEMBERS as i64 {
                    return Err(E::GroupFull);
                }
                Some(Member)
            }
            FixtureGroupChange::Remove(_) if old.is_none() => return Ok(Unchanged(expected)),
            FixtureGroupChange::Remove(_) if actor_role == Admin && old != Some(Member) => {
                return Err(E::Forbidden);
            }
            FixtureGroupChange::Remove(_) => None,
            FixtureGroupChange::SetRole { .. } if old.is_none() => return Err(E::MissingMember),
            FixtureGroupChange::SetRole { role, .. } if old == Some(role) => {
                return Ok(Unchanged(expected));
            }
            FixtureGroupChange::SetRole { role, .. } => Some(role),
        };
        if old == Some(Owner) && new != Some(Owner) {
            let retains_owner: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM fixture_group_members
                 WHERE conversation_id=?1 AND actor<>?2 AND role=?3)",
                params![conversation, member.get(), Owner as i64],
                |row| row.get(0),
            )?;
            if !retains_owner {
                return Err(E::LastOwner);
            }
        }
        let advance = current.checked_add(1).ok_or(E::RevisionExhausted)?;
        let changed = match (old, new) {
            (None, Some(role)) => add_member(&tx, conversation, member, role)?,
            (Some(_), None) => tx.execute(
                "DELETE FROM fixture_group_members WHERE conversation_id=?1 AND actor=?2",
                params![conversation, member.get()],
            )?,
            (Some(_), Some(role)) => tx.execute(
                "UPDATE fixture_group_members SET role=?1 WHERE conversation_id=?2 AND actor=?3",
                params![role as i64, conversation, member.get()],
            )?,
            (None, None) => return Err(E::Storage),
        };
        if changed != 1 {
            return Err(E::Storage);
        }
        let swapped = tx.execute(
            "UPDATE fixture_groups SET revision=?1 WHERE conversation_id=?2 AND revision=?3",
            params![advance, conversation, current],
        )?;
        if swapped != 1 {
            return Err(E::StaleRevision);
        }
        tx.commit()?;
        Ok(Applied(FixtureGroupRevision {
            revision: advance,
            ..expected
        }))
    }
}

fn validate_label(label: &str) -> Result<()> {
    if label.trim().is_empty() || label.len() > 160 || label.contains('\0') {
        return Err(FixtureGroupError::InvalidLabel);
    }
    Ok(())
}

fn insert_group(
    tx: &Connection,
    conversation: ConversationId,
    label: &str,
    owner: FixtureActorId,
) -> Result<()> {
    let conversation_added = tx.execute(
        "INSERT INTO conversations(id, label) VALUES (?1, ?2)",
        params![conversation, label],
    )?;
    let group_added = tx.execute(
        "INSERT INTO fixture_groups(conversation_id, revision) VALUES (?1, 1)",
        [conversation],
    )?;
    let owner_added = add_member(tx, conversation, owner, FixtureRole::Owner)?;
    if (conversation_added, group_added, owner_added) != (1, 1, 1) {
        return Err(FixtureGroupError::Storage);
    }
    Ok(())
}

fn add_member(
    conn: &Connection,
    conversation: ConversationId,
    actor: FixtureActorId,
    role: FixtureRole,
) -> Result<usize> {
    Ok(conn.execute(
        "INSERT INTO fixture_group_members(conversation_id, actor, role) VALUES (?1, ?2, ?3)",
        params![conversation, actor.get(), role as i64],
    )?)
}

fn member_role(
    conn: &Connection,
    conversation: ConversationId,
    actor: FixtureActorId,
) -> Result<Option<FixtureRole>> {
    conn.query_row(
        "SELECT role FROM fixture_group_members WHERE conversation_id=?1 AND actor=?2",
        params![conversation, actor.get()],
        |row| row.get::<_, i64>(0),
    )
    .optional()?
    .map(decode_role)
    .transpose()
}

fn load_members(conn: &Connection, conversation: ConversationId) -> Result<Vec<FixtureMember>> {
    let mut stmt = conn.prepare(
        "SELECT actor, role FROM fixture_group_members WHERE conversation_id=?1 ORDER BY actor LIMIT ?2",
    )?;
    let values = stmt.query_map(
        params![conversation, MAX_FIXTURE_MEMBERS as i64 + 1],
        |row| Ok((row.get::<_, u32>(0)?, row.get::<_, i64>(1)?)),
    )?;
    let mut members = Vec::new();
    for value in values {
        let (actor, role) = value?;
        if members.len() == MAX_FIXTURE_MEMBERS {
            return Err(FixtureGroupError::Storage);
        }
        members.push(FixtureMember {
            actor: FixtureActorId::new(actor).ok_or(FixtureGroupError::Storage)?,
            role: decode_role(role)?,
        });
    }
    Ok(members)
}

fn decode_role(value: i64) -> Result<FixtureRole> {
    match value {
        0 => Ok(FixtureRole::Member),
        1 => Ok(FixtureRole::Admin),
        2 => Ok(FixtureRole::Owner),
        _ => Err(FixtureGroupError::Storage),
    }
}

#[cfg(test)]
mod tests;
