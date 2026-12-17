//! Group snapshots travel only after a user-requested read. JIDs never
//! cross the pipe; optional directory hashes only match already saved names.
use std::io::{self, Read, Write};

use super::{
    MAX_NEW_GROUP_NAME, Scope, array, boot_ns, bytes, invalid, new_group_name_valid, write_bytes,
};

pub(crate) const MAX_GROUP_ROSTER: usize = 64;
pub(crate) const MAX_JOIN_REQUESTS: usize = 32;
const JOIN_REQUESTS_VIEW_NS: u64 = 30_000_000_000;
pub(crate) const MAX_GROUP_DESCRIPTION: usize = 1024;
pub(crate) const MAX_GROUP_SUBJECT: usize = 120;
const DESC_BUDGET: usize = MAX_GROUP_DESCRIPTION + MAX_GROUP_SUBJECT;
pub(crate) const MEMBER_REVIEW_NS: u64 = 120_000_000_000;

pub(crate) fn member_review_live(until_ns: u64) -> bool {
    boot_ns().is_some_and(|now| now < until_ns && until_ns - now <= MEMBER_REVIEW_NS)
}

pub(crate) struct GroupInfoRequest {
    pub(crate) sequence: u64,
    pub(crate) peer: Scope,
    pub(crate) route: Vec<u8>,
}

impl GroupInfoRequest {
    pub(super) fn valid(&self) -> bool {
        self.sequence != 0 && self.peer != [0; 32] && (29..=96).contains(&self.route.len())
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let request = Self {
            sequence: u64::from_be_bytes(array(input)?),
            peer: array(input)?,
            route: bytes(input, 29, 96, &mut 96)?,
        };
        request.valid().then_some(request).ok_or_else(invalid)
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&self.sequence.to_be_bytes())?;
        out.write_all(&self.peer)?;
        write_bytes(out, &self.route)
    }
}

pub(crate) const INVITE_URL_PREFIX: &str = "https://chat.whatsapp.com/";
pub(crate) const INVITE_PREVIEW_NS: u64 = 45_000_000_000;

pub(crate) fn valid_invite_code(code: &str) -> bool {
    (8..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) struct GroupInviteRequest {
    pub(crate) target: GroupInfoRequest,
    pub(crate) scope: Scope,
    pub(crate) subject: String,
}

impl GroupInviteRequest {
    pub(super) fn valid(&self) -> bool {
        self.target.valid() && self.scope != [0; 32] && subject_valid(&self.subject)
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let target = GroupInfoRequest::read(input)?;
        let scope = array(input)?;
        let mut budget = MAX_GROUP_SUBJECT;
        let subject = String::from_utf8(bytes(input, 1, MAX_GROUP_SUBJECT, &mut budget)?)
            .map_err(|_| invalid())?;
        let request = Self {
            target,
            scope,
            subject,
        };
        request.valid().then_some(request).ok_or_else(invalid)
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        self.target.write(out)?;
        out.write_all(&self.scope)?;
        write_bytes(out, self.subject.as_bytes())
    }
}

// Sensitive short-lived capability: no Debug, log or saved projection.
#[derive(Clone)]
pub(crate) struct InviteLink {
    pub(crate) code: String,
    pub(crate) until_ns: u64,
}

impl InviteLink {
    pub(crate) fn live(&self) -> bool {
        boot_ns().is_some_and(|now| now < self.until_ns && self.until_ns - now <= INVITE_PREVIEW_NS)
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Option<Self>> {
        match array::<1>(input)?[0] {
            0 => Ok(None),
            1 => {
                let until_ns = u64::from_be_bytes(array(input)?);
                let code =
                    String::from_utf8(bytes(input, 8, 64, &mut 64)?).map_err(|_| invalid())?;
                if until_ns == 0 || !valid_invite_code(&code) {
                    return Err(invalid());
                }
                Ok(Some(Self { code, until_ns }))
            }
            _ => Err(invalid()),
        }
    }

    pub(super) fn write(invite: Option<&Self>, out: &mut impl Write) -> io::Result<()> {
        if let Some(link) = invite {
            if link.until_ns == 0 || !valid_invite_code(&link.code) {
                return Err(invalid());
            }
            out.write_all(&[1])?;
            out.write_all(&link.until_ns.to_be_bytes())?;
            write_bytes(out, link.code.as_bytes())
        } else {
            out.write_all(&[0])
        }
    }
}

// Only a scoped, short-lived review proof; no applicant data in Group Info.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct GroupJoinRequestsOffer {
    pub(crate) proof: Scope,
    pub(crate) until_ns: u64,
}

impl GroupJoinRequestsOffer {
    fn valid(self) -> bool {
        self.proof != [0; 32] && self.until_ns != 0
    }

    pub(crate) fn live(self) -> bool {
        self.valid() && member_review_live(self.until_ns)
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let offer = Self {
            proof: array(input)?,
            until_ns: u64::from_be_bytes(array(input)?),
        };
        offer.valid().then_some(offer).ok_or_else(invalid)
    }

    fn write(self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&self.proof)?;
        out.write_all(&self.until_ns.to_be_bytes())
    }
}

pub(crate) struct GroupJoinRequestsQuery {
    pub(crate) target: GroupInfoRequest,
    pub(crate) scope: Scope,
    pub(crate) offer: GroupJoinRequestsOffer,
}

impl GroupJoinRequestsQuery {
    pub(super) fn valid(&self) -> bool {
        self.target.valid() && self.scope != [0; 32] && self.offer.valid()
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let query = Self {
            target: GroupInfoRequest::read(input)?,
            scope: array(input)?,
            offer: GroupJoinRequestsOffer::read(input)?,
        };
        query.valid().then_some(query).ok_or_else(invalid)
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        self.target.write(out)?;
        out.write_all(&self.scope)?;
        self.offer.write(out)
    }
}

// Only opaque same-account directory keys cross the pipe. They are used for
// one local read, never stored, copied, or shown to the user.
#[derive(Clone)]
pub(crate) enum GroupJoinRequestsOutcome {
    Unavailable,
    TooMany,
    Snapshot { until_ns: u64, peers: Vec<Scope> },
}

// The worker checks this before delivery, and Studio rechecks it before paint.
pub(crate) fn join_requests_remaining(until_ns: u64) -> Option<u64> {
    until_ns
        .checked_sub(boot_ns()?)
        .filter(|remaining| (1..=JOIN_REQUESTS_VIEW_NS).contains(remaining))
}

pub(crate) fn join_requests_expiry(offer: GroupJoinRequestsOffer) -> Option<u64> {
    let now = boot_ns()?;
    let cap = now.checked_add(JOIN_REQUESTS_VIEW_NS)?;
    let limit = offer.until_ns.min(cap);
    (limit > now).then_some(limit)
}

#[derive(Clone)]
pub(crate) struct GroupJoinRequestsReply {
    pub(crate) sequence: u64,
    pub(crate) scope: Scope,
    pub(crate) peer: Scope,
    pub(crate) outcome: GroupJoinRequestsOutcome,
}

impl GroupJoinRequestsReply {
    fn valid(&self) -> bool {
        self.sequence != 0
            && self.scope != [0; 32]
            && self.peer != [0; 32]
            && match &self.outcome {
                GroupJoinRequestsOutcome::Snapshot { until_ns, peers } => {
                    *until_ns != 0
                        && peers.len() <= MAX_JOIN_REQUESTS
                        && peers
                            .iter()
                            .enumerate()
                            .all(|(i, peer)| *peer != [0; 32] && !peers[..i].contains(peer))
                }
                _ => true,
            }
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let scope = array(input)?;
        let peer = array(input)?;
        let outcome = match array::<1>(input)?[0] {
            0 => GroupJoinRequestsOutcome::Unavailable,
            1 => GroupJoinRequestsOutcome::TooMany,
            2 => {
                let until_ns = u64::from_be_bytes(array(input)?);
                let count = usize::from(array::<1>(input)?[0]);
                if count > MAX_JOIN_REQUESTS {
                    return Err(invalid());
                }
                let mut peers = Vec::with_capacity(count);
                for _ in 0..count {
                    peers.push(array(input)?);
                }
                GroupJoinRequestsOutcome::Snapshot { until_ns, peers }
            }
            _ => return Err(invalid()),
        };
        let reply = Self {
            sequence,
            scope,
            peer,
            outcome,
        };
        reply.valid().then_some(reply).ok_or_else(invalid)
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        out.write_all(&self.sequence.to_be_bytes())?;
        out.write_all(&self.scope)?;
        out.write_all(&self.peer)?;
        match &self.outcome {
            GroupJoinRequestsOutcome::Unavailable => out.write_all(&[0]),
            GroupJoinRequestsOutcome::TooMany => out.write_all(&[1]),
            GroupJoinRequestsOutcome::Snapshot { until_ns, peers } => {
                out.write_all(&[2])?;
                out.write_all(&until_ns.to_be_bytes())?;
                out.write_all(&[peers.len() as u8])?;
                for peer in peers {
                    out.write_all(peer)?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum RosterRole {
    Member = 1,
    Admin = 2,
    SuperAdmin = 3,
}

impl RosterRole {
    fn read(value: u8) -> io::Result<Self> {
        match value {
            1 => Ok(Self::Member),
            2 => Ok(Self::Admin),
            3 => Ok(Self::SuperAdmin),
            _ => Err(invalid()),
        }
    }

    pub(crate) const fn can_edit_group(self) -> bool {
        matches!(self, Self::Admin | Self::SuperAdmin)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RosterMember {
    pub(crate) directory_peer: Option<Scope>,
    pub(crate) remove_proof: Option<Scope>,
    pub(crate) role_proof: Option<Scope>,
    pub(crate) mine: bool,
    pub(crate) role: RosterRole,
}

#[derive(Clone, Copy)]
pub(crate) enum GroupNameEdit {
    Pending,
    Review { revision: Scope, until_ns: u64 },
}

#[derive(Clone, Copy)]
pub(crate) enum GroupEditingReview {
    Pending,
    Review { revision: Scope, until_ns: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum GroupMemberAddMode {
    AdminsOnly = 1,
    AllMembers = 2,
}

impl GroupMemberAddMode {
    fn read(tag: u8) -> io::Result<Self> {
        match tag {
            1 => Ok(Self::AdminsOnly),
            2 => Ok(Self::AllMembers),
            _ => Err(invalid()),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum GroupMemberAddReview {
    Pending,
    Review { revision: Scope, until_ns: u64 },
}

#[derive(Clone, Copy)]
pub(crate) struct GroupMemberAddStatus {
    pub(crate) current: GroupMemberAddMode,
    pub(crate) review: Option<GroupMemberAddReview>,
}

impl GroupMemberAddStatus {
    fn read(input: &mut impl Read) -> io::Result<Option<Self>> {
        let tag = array::<1>(input)?[0];
        if tag == 0 {
            return Ok(None);
        }
        let current = GroupMemberAddMode::read(array::<1>(input)?[0])?;
        let review = match tag {
            1 => None,
            2 => Some(GroupMemberAddReview::Pending),
            3 => Some(GroupMemberAddReview::Review {
                revision: array(input)?,
                until_ns: u64::from_be_bytes(array(input)?),
            }),
            _ => return Err(invalid()),
        };
        Ok(Some(Self { current, review }))
    }

    fn write(status: Option<Self>, out: &mut impl Write) -> io::Result<()> {
        let Some(status) = status else {
            return out.write_all(&[0]);
        };
        match status.review {
            None => out.write_all(&[1, status.current as u8]),
            Some(GroupMemberAddReview::Pending) => out.write_all(&[2, status.current as u8]),
            Some(GroupMemberAddReview::Review { revision, until_ns }) => {
                out.write_all(&[3, status.current as u8])?;
                out.write_all(&revision)?;
                out.write_all(&until_ns.to_be_bytes())
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct GroupInfoData {
    pub(crate) fetched_ms: i64,
    pub(crate) subject: Option<String>,
    pub(crate) subject_version_ms: Option<i64>,
    pub(crate) name_edit: Option<GroupNameEdit>,
    pub(crate) description: Option<String>,
    pub(crate) description_revision: Option<Scope>,
    pub(crate) posting_revision: Option<Scope>,
    pub(crate) posting_until_ns: Option<u64>,
    pub(crate) posting_pending: bool,
    pub(crate) admin_editing: bool,
    pub(crate) editing: Option<GroupEditingReview>,
    pub(crate) member_add: Option<GroupMemberAddStatus>,
    pub(crate) leave_revision: Option<Scope>,
    pub(crate) leave_attempted: bool,
    pub(crate) member_until_ns: Option<u64>,
    pub(crate) add_proof: Option<Scope>,
    pub(crate) join_requests: Option<GroupJoinRequestsOffer>,
    pub(crate) excerpt: bool,
    pub(crate) admin_posting: bool,
    pub(crate) disappearing_seconds: Option<u32>,
    pub(crate) returned: u16,
    pub(crate) reported: Option<u32>,
    pub(crate) roster: Vec<RosterMember>,
}

pub(super) fn subject_valid(value: &str) -> bool {
    (1..=MAX_GROUP_SUBJECT).contains(&value.len()) && value.trim()==value
        && !value.chars().any(|c| c.is_control() || matches!(c,
            '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

pub(crate) fn valid_group_description(value: &str) -> bool {
    (1..=MAX_GROUP_DESCRIPTION).contains(&value.len())
        && value.trim() == value
        && !value.chars().any(|c| (c.is_control() && c!='\n' && c!='\t') || matches!(c,
            '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

fn optional_text(
    input: &mut impl Read,
    max: usize,
    budget: &mut usize,
) -> io::Result<Option<String>> {
    let raw = bytes(input, 0, max, budget)?;
    if raw.is_empty() {
        Ok(None)
    } else {
        String::from_utf8(raw).map(Some).map_err(|_| invalid())
    }
}

impl GroupInfoData {
    pub(super) fn valid(&self) -> bool {
        self.fetched_ms > 0
            && self.subject.as_deref().is_none_or(subject_valid)
            && self
                .subject_version_ms
                .is_none_or(|time| time > 0 && self.subject.is_some())
            && self.name_edit.is_none_or(|action| {
                self.subject_version_ms.is_some()
                    && self
                        .roster
                        .iter()
                        .any(|row| row.mine && row.role.can_edit_group())
                    && match action {
                        GroupNameEdit::Pending => true,
                        GroupNameEdit::Review { revision, until_ns } => {
                            revision != [0; 32] && until_ns != 0
                        }
                    }
            })
            && self
                .description
                .as_deref()
                .is_none_or(valid_group_description)
            && self.editing.is_none_or(|offer| {
                self.subject.is_some()
                    && self
                        .roster
                        .iter()
                        .any(|row| row.mine && row.role.can_edit_group())
                    && match offer {
                        GroupEditingReview::Pending => true,
                        GroupEditingReview::Review { revision, until_ns } => {
                            revision != [0; 32] && until_ns != 0
                        }
                    }
            })
            && self.member_add.is_none_or(|status| {
                self.subject.is_some()
                    && status.review.is_none_or(|review| {
                        !self.leave_attempted
                            && self
                                .roster
                                .iter()
                                .any(|row| row.mine && row.role.can_edit_group())
                            && match review {
                                GroupMemberAddReview::Pending => true,
                                GroupMemberAddReview::Review { revision, until_ns } => {
                                    revision != [0; 32] && until_ns != 0
                                }
                            }
                    })
            })
            && self.description_revision.is_none_or(|revision| {
                revision != [0; 32]
                    && !self.excerpt
                    && self
                        .roster
                        .iter()
                        .any(|row| row.mine && row.role.can_edit_group())
            })
            && self.posting_revision.is_some() == self.posting_until_ns.is_some()
            && self.posting_revision.is_none_or(|revision| {
                revision != [0; 32]
                    && !self.posting_pending
                    && self.subject.is_some()
                    && self.posting_until_ns.is_some_and(|until| until != 0)
                    && self
                        .roster
                        .iter()
                        .any(|row| row.mine && row.role.can_edit_group())
            })
            && self.leave_revision.is_none_or(|revision| {
                revision != [0; 32] && self.subject.is_some() && !self.leave_attempted
            })
            && (!self.excerpt || self.description.is_some())
            && self
                .disappearing_seconds
                .is_none_or(|seconds| seconds <= 31_536_000)
            && (1..=1024).contains(&self.returned)
            && self
                .reported
                .is_none_or(|total| (1..=100_000).contains(&total))
            && (1..=MAX_GROUP_ROSTER).contains(&self.roster.len())
            && self.roster.len() <= usize::from(self.returned)
            && self.roster.iter().filter(|row| row.mine).count() == 1
            && self.roster.iter().all(|row| {
                row.directory_peer != Some([0; 32])
                    && (!row.mine || row.directory_peer.is_none())
                    && row.remove_proof.is_none_or(|proof| {
                        proof != [0; 32]
                            && row.directory_peer.is_some()
                            && !row.mine
                            && row.role == RosterRole::Member
                    })
                    && row.role_proof.is_none_or(|proof| {
                        proof != [0; 32]
                            && row.directory_peer.is_some()
                            && !row.mine
                            && GroupMemberChange::for_role(row.role).is_some()
                    })
            })
            && self.join_requests.is_none_or(|offer| {
                offer.valid()
                    && self.subject.is_some()
                    && self
                        .roster
                        .iter()
                        .any(|row| row.mine && row.role.can_edit_group())
            })
            && self.add_proof != Some([0; 32])
            && self.member_until_ns.is_some()
                == (self.add_proof.is_some()
                    || self
                        .roster
                        .iter()
                        .any(|row| row.remove_proof.is_some() || row.role_proof.is_some()))
            && self.member_until_ns.is_none_or(|until| {
                until != 0
                    && self.subject.is_some()
                    && self.roster.len() == usize::from(self.returned)
                    && self
                        .roster
                        .iter()
                        .any(|row| row.mine && row.role.can_edit_group())
            })
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let fetched_ms = i64::from_be_bytes(array(input)?);
        let flags = array::<1>(input)?[0];
        if flags > 31 {
            return Err(invalid());
        }
        let expiration = u32::from_be_bytes(array(input)?);
        let returned = u16::from_be_bytes(array(input)?);
        let total = u32::from_be_bytes(array(input)?);
        let version = i64::from_be_bytes(array(input)?);
        let name_edit = match array::<1>(input)?[0] {
            0 => None,
            1 => Some(GroupNameEdit::Pending),
            2 => Some(GroupNameEdit::Review {
                revision: array(input)?,
                until_ns: u64::from_be_bytes(array(input)?),
            }),
            _ => return Err(invalid()),
        };
        let editing = match array::<1>(input)?[0] {
            0 => None,
            1 => Some(GroupEditingReview::Pending),
            2 => Some(GroupEditingReview::Review {
                revision: array(input)?,
                until_ns: u64::from_be_bytes(array(input)?),
            }),
            _ => return Err(invalid()),
        };
        let member_add = GroupMemberAddStatus::read(input)?;
        let description_revision: Scope = array(input)?;
        let posting_revision: Scope = array(input)?;
        let posting_until_ns = u64::from_be_bytes(array(input)?);
        let leave_revision: Scope = array(input)?;
        let member_until_ns = u64::from_be_bytes(array(input)?);
        let add_proof: Scope = array(input)?;
        let join_requests = match array::<1>(input)?[0] {
            0 => None,
            1 => Some(GroupJoinRequestsOffer::read(input)?),
            _ => return Err(invalid()),
        };
        let mut budget = DESC_BUDGET;
        let subject = optional_text(input, MAX_GROUP_SUBJECT, &mut budget)?;
        let description = optional_text(input, MAX_GROUP_DESCRIPTION, &mut budget)?;
        let count = usize::from(array::<1>(input)?[0]);
        if !(1..=MAX_GROUP_ROSTER).contains(&count) {
            return Err(invalid());
        }
        let mut roster = Vec::with_capacity(count);
        for _ in 0..count {
            let tag = array::<1>(input)?[0];
            let role = RosterRole::read(array::<1>(input)?[0])?;
            let (mine, directory_peer, remove_proof, role_proof) = match tag {
                0 => (false, None, None, None),
                1 => (true, None, None, None),
                2 => (false, Some(array(input)?), None, None),
                3 => (false, Some(array(input)?), Some(array(input)?), None),
                4 => (false, Some(array(input)?), None, Some(array(input)?)),
                5 => (
                    false,
                    Some(array(input)?),
                    Some(array(input)?),
                    Some(array(input)?),
                ),
                _ => return Err(invalid()),
            };
            roster.push(RosterMember {
                directory_peer,
                remove_proof,
                role_proof,
                mine,
                role,
            });
        }
        let snapshot = Self {
            fetched_ms,
            subject,
            subject_version_ms: (version != 0).then_some(version),
            name_edit,
            description,
            description_revision: (description_revision != [0; 32]).then_some(description_revision),
            leave_revision: (leave_revision != [0; 32]).then_some(leave_revision),
            posting_revision: (posting_revision != [0; 32]).then_some(posting_revision),
            posting_until_ns: (posting_until_ns != 0).then_some(posting_until_ns),
            leave_attempted: flags & 4 != 0,
            posting_pending: flags & 8 != 0,
            admin_editing: flags & 16 != 0,
            editing,
            member_add,
            member_until_ns: (member_until_ns != 0).then_some(member_until_ns),
            add_proof: (add_proof != [0; 32]).then_some(add_proof),
            join_requests,
            excerpt: flags & 2 != 0,
            admin_posting: flags & 1 != 0,
            disappearing_seconds: (expiration != u32::MAX).then_some(expiration),
            returned,
            reported: (total != 0).then_some(total),
            roster,
        };
        snapshot.valid().then_some(snapshot).ok_or_else(invalid)
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        out.write_all(&self.fetched_ms.to_be_bytes())?;
        out.write_all(&[u8::from(self.admin_posting)
            | (u8::from(self.excerpt) << 1)
            | (u8::from(self.leave_attempted) << 2)
            | (u8::from(self.posting_pending) << 3)
            | (u8::from(self.admin_editing) << 4)])?;
        out.write_all(&self.disappearing_seconds.unwrap_or(u32::MAX).to_be_bytes())?;
        out.write_all(&self.returned.to_be_bytes())?;
        out.write_all(&self.reported.unwrap_or(0).to_be_bytes())?;
        out.write_all(&self.subject_version_ms.unwrap_or(0).to_be_bytes())?;
        match self.name_edit {
            None => out.write_all(&[0])?,
            Some(GroupNameEdit::Pending) => out.write_all(&[1])?,
            Some(GroupNameEdit::Review { revision, until_ns }) => {
                out.write_all(&[2])?;
                out.write_all(&revision)?;
                out.write_all(&until_ns.to_be_bytes())?;
            }
        }
        match self.editing {
            None => out.write_all(&[0])?,
            Some(GroupEditingReview::Pending) => out.write_all(&[1])?,
            Some(GroupEditingReview::Review { revision, until_ns }) => {
                out.write_all(&[2])?;
                out.write_all(&revision)?;
                out.write_all(&until_ns.to_be_bytes())?;
            }
        }
        GroupMemberAddStatus::write(self.member_add, out)?;
        out.write_all(&self.description_revision.unwrap_or([0; 32]))?;
        out.write_all(&self.posting_revision.unwrap_or([0; 32]))?;
        out.write_all(&self.posting_until_ns.unwrap_or(0).to_be_bytes())?;
        out.write_all(&self.leave_revision.unwrap_or([0; 32]))?;
        out.write_all(&self.member_until_ns.unwrap_or(0).to_be_bytes())?;
        out.write_all(&self.add_proof.unwrap_or([0; 32]))?;
        if let Some(offer) = self.join_requests {
            out.write_all(&[1])?;
            offer.write(out)?;
        } else {
            out.write_all(&[0])?;
        }
        write_bytes(out, self.subject.as_deref().unwrap_or("").as_bytes())?;
        write_bytes(out, self.description.as_deref().unwrap_or("").as_bytes())?;
        out.write_all(&[self.roster.len() as u8])?;
        for row in &self.roster {
            let tag = if row.mine {
                1
            } else if row.role_proof.is_some() {
                if row.remove_proof.is_some() { 5 } else { 4 }
            } else if row.remove_proof.is_some() {
                3
            } else if row.directory_peer.is_some() {
                2
            } else {
                0
            };
            out.write_all(&[tag, row.role as u8])?;
            if let Some(key) = row.directory_peer {
                out.write_all(&key)?;
            }
            if let Some(proof) = row.remove_proof {
                out.write_all(&proof)?;
            }
            if let Some(proof) = row.role_proof {
                out.write_all(&proof)?;
            }
        }
        Ok(())
    }
}

pub(crate) enum GroupPropertyChange {
    SetDescription(String),
    ClearDescription,
    SetPosting {
        admins_only: bool,
        until_ns: u64,
    },
    SetEditing {
        admins_only: bool,
        until_ns: u64,
    },
    SetName {
        name: String,
        until_ns: u64,
    },
    SetMemberAdd {
        mode: GroupMemberAddMode,
        until_ns: u64,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupPropertyKind {
    Description,
    Posting,
    Editing,
    Name,
    MemberAdd,
}

impl GroupPropertyChange {
    pub(crate) const fn kind(&self) -> GroupPropertyKind {
        match self {
            Self::SetDescription(_) | Self::ClearDescription => GroupPropertyKind::Description,
            Self::SetPosting { .. } => GroupPropertyKind::Posting,
            Self::SetEditing { .. } => GroupPropertyKind::Editing,
            Self::SetName { .. } => GroupPropertyKind::Name,
            Self::SetMemberAdd { .. } => GroupPropertyKind::MemberAdd,
        }
    }

    pub(crate) const fn expires(&self) -> Option<u64> {
        match self {
            Self::SetPosting { until_ns, .. }
            | Self::SetEditing { until_ns, .. }
            | Self::SetName { until_ns, .. }
            | Self::SetMemberAdd { until_ns, .. } => Some(*until_ns),
            _ => None,
        }
    }
}

pub(crate) struct GroupPropertyRequest {
    pub(crate) target: GroupInfoRequest,
    pub(crate) revision: Scope,
    pub(crate) change: GroupPropertyChange,
}

impl GroupPropertyRequest {
    pub(super) fn valid(&self) -> bool {
        self.target.valid()
            && self.revision != [0; 32]
            && match &self.change {
                GroupPropertyChange::SetDescription(text) => valid_group_description(text),
                GroupPropertyChange::ClearDescription => true,
                GroupPropertyChange::SetPosting { until_ns, .. }
                | GroupPropertyChange::SetEditing { until_ns, .. }
                | GroupPropertyChange::SetMemberAdd { until_ns, .. } => *until_ns != 0,
                GroupPropertyChange::SetName { name, until_ns } => {
                    *until_ns != 0 && new_group_name_valid(name)
                }
            }
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let target = GroupInfoRequest::read(input)?;
        let revision = array(input)?;
        let mut budget = MAX_GROUP_DESCRIPTION;
        let change = match array::<1>(input)?[0] {
            1 => GroupPropertyChange::SetDescription(
                String::from_utf8(bytes(input, 1, MAX_GROUP_DESCRIPTION, &mut budget)?)
                    .map_err(|_| invalid())?,
            ),
            2 => GroupPropertyChange::ClearDescription,
            3 => {
                let admins_only = match array::<1>(input)?[0] {
                    0 => false,
                    1 => true,
                    _ => return Err(invalid()),
                };
                GroupPropertyChange::SetPosting {
                    admins_only,
                    until_ns: u64::from_be_bytes(array(input)?),
                }
            }
            4 => GroupPropertyChange::SetName {
                until_ns: u64::from_be_bytes(array(input)?),
                name: String::from_utf8(bytes(input, 1, MAX_NEW_GROUP_NAME, &mut budget)?)
                    .map_err(|_| invalid())?,
            },
            5 => {
                let admins_only = match array::<1>(input)?[0] {
                    0 => false,
                    1 => true,
                    _ => return Err(invalid()),
                };
                GroupPropertyChange::SetEditing {
                    admins_only,
                    until_ns: u64::from_be_bytes(array(input)?),
                }
            }
            6 => GroupPropertyChange::SetMemberAdd {
                mode: GroupMemberAddMode::read(array::<1>(input)?[0])?,
                until_ns: u64::from_be_bytes(array(input)?),
            },
            _ => return Err(invalid()),
        };
        let command = Self {
            target,
            revision,
            change,
        };
        command.valid().then_some(command).ok_or_else(invalid)
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        self.target.write(out)?;
        out.write_all(&self.revision)?;
        match &self.change {
            GroupPropertyChange::SetDescription(text) => {
                out.write_all(&[1])?;
                write_bytes(out, text.as_bytes())
            }
            GroupPropertyChange::ClearDescription => out.write_all(&[2]),
            GroupPropertyChange::SetPosting {
                admins_only,
                until_ns,
            } => {
                out.write_all(&[3, u8::from(*admins_only)])?;
                out.write_all(&until_ns.to_be_bytes())
            }
            GroupPropertyChange::SetEditing {
                admins_only,
                until_ns,
            } => {
                out.write_all(&[5, u8::from(*admins_only)])?;
                out.write_all(&until_ns.to_be_bytes())
            }
            GroupPropertyChange::SetName { name, until_ns } => {
                out.write_all(&[4])?;
                out.write_all(&until_ns.to_be_bytes())?;
                write_bytes(out, name.as_bytes())
            }
            GroupPropertyChange::SetMemberAdd { mode, until_ns } => {
                out.write_all(&[6, *mode as u8])?;
                out.write_all(&until_ns.to_be_bytes())
            }
        }
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum GroupPropertyOutcome {
    NotStarted = 1,
    Acknowledged = 2,
    ChangedElsewhere = 3,
    Unknown = 4,
}

impl GroupPropertyOutcome {
    pub(super) fn read(tag: u8) -> io::Result<Self> {
        match tag {
            1 => Ok(Self::NotStarted),
            2 => Ok(Self::Acknowledged),
            3 => Ok(Self::ChangedElsewhere),
            4 => Ok(Self::Unknown),
            _ => Err(invalid()),
        }
    }
}

pub(crate) struct GroupLeaveRequest {
    pub(crate) target: GroupInfoRequest,
    pub(crate) revision: Scope,
}

impl GroupLeaveRequest {
    pub(super) fn valid(&self) -> bool {
        self.target.valid() && self.revision != [0; 32]
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let request = Self {
            target: GroupInfoRequest::read(input)?,
            revision: array(input)?,
        };
        request.valid().then_some(request).ok_or_else(invalid)
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        self.target.write(out)?;
        out.write_all(&self.revision)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum GroupLeaveOutcome {
    NotStarted,
    Acknowledged,
    ObservedRemoved(i64),
    Unknown,
}

impl GroupLeaveOutcome {
    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        match array::<1>(input)?[0] {
            1 => Ok(Self::NotStarted),
            2 => Ok(Self::Acknowledged),
            3 => {
                let at = i64::from_be_bytes(array(input)?);
                (at > 0)
                    .then_some(Self::ObservedRemoved(at))
                    .ok_or_else(invalid)
            }
            4 => Ok(Self::Unknown),
            _ => Err(invalid()),
        }
    }

    pub(super) fn write(self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::NotStarted => out.write_all(&[1]),
            Self::Acknowledged => out.write_all(&[2]),
            Self::ObservedRemoved(at) if at > 0 => {
                out.write_all(&[3])?;
                out.write_all(&at.to_be_bytes())
            }
            Self::Unknown => out.write_all(&[4]),
            _ => Err(invalid()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum GroupMemberChange {
    Remove = 1,
    Add = 2,
    Promote = 3,
    Demote = 4,
}

impl GroupMemberChange {
    pub(crate) const fn for_role(role: RosterRole) -> Option<Self> {
        match role {
            RosterRole::Member => Some(Self::Promote),
            RosterRole::Admin => Some(Self::Demote),
            RosterRole::SuperAdmin => None,
        }
    }

    pub(crate) const fn is_role(self) -> bool {
        matches!(self, Self::Promote | Self::Demote)
    }

    pub(super) fn read(value: u8) -> io::Result<Self> {
        match value {
            1 => Ok(Self::Remove),
            2 => Ok(Self::Add),
            3 => Ok(Self::Promote),
            4 => Ok(Self::Demote),
            _ => Err(invalid()),
        }
    }
}

pub(crate) struct GroupMemberRequest {
    pub(crate) target: GroupInfoRequest,
    pub(crate) change: GroupMemberChange,
    pub(crate) member: Scope,
    pub(crate) member_route: Vec<u8>,
    pub(crate) proof: Scope,
    pub(crate) until_ns: u64,
}

impl GroupMemberRequest {
    pub(super) fn valid(&self) -> bool {
        self.target.valid()
            && self.member != [0; 32]
            && self.proof != [0; 32]
            && (29..=96).contains(&self.member_route.len())
            && self.until_ns != 0
    }

    pub(super) fn read(input: &mut impl Read) -> io::Result<Self> {
        let request = Self {
            target: GroupInfoRequest::read(input)?,
            change: GroupMemberChange::read(array::<1>(input)?[0])?,
            member: array(input)?,
            member_route: bytes(input, 29, 96, &mut 96)?,
            proof: array(input)?,
            until_ns: u64::from_be_bytes(array(input)?),
        };
        request.valid().then_some(request).ok_or_else(invalid)
    }

    pub(super) fn write(&self, out: &mut impl Write) -> io::Result<()> {
        self.target.write(out)?;
        out.write_all(&[self.change as u8])?;
        out.write_all(&self.member)?;
        write_bytes(out, &self.member_route)?;
        out.write_all(&self.proof)?;
        out.write_all(&self.until_ns.to_be_bytes())
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum GroupMemberOutcome {
    NotStarted = 1,
    Removed = 2,
    Rejected = 3,
    PreviouslyAttempted = 4,
    Unknown = 5,
    Added = 6,
    InviteRequired = 7,
    AlreadyPresent = 8,
    RoleAcknowledged = 9,
}

impl GroupMemberOutcome {
    pub(super) fn valid_for(self, change: GroupMemberChange) -> bool {
        match self {
            Self::NotStarted | Self::Rejected | Self::PreviouslyAttempted | Self::Unknown => true,
            Self::Removed => matches!(change, GroupMemberChange::Remove),
            Self::Added | Self::InviteRequired | Self::AlreadyPresent => {
                matches!(change, GroupMemberChange::Add)
            }
            Self::RoleAcknowledged => change.is_role(),
        }
    }
    pub(super) fn read(tag: u8) -> io::Result<Self> {
        match tag {
            1 => Ok(Self::NotStarted),
            2 => Ok(Self::Removed),
            3 => Ok(Self::Rejected),
            4 => Ok(Self::PreviouslyAttempted),
            5 => Ok(Self::Unknown),
            6 => Ok(Self::Added),
            7 => Ok(Self::InviteRequired),
            8 => Ok(Self::AlreadyPresent),
            9 => Ok(Self::RoleAcknowledged),
            _ => Err(invalid()),
        }
    }
}
