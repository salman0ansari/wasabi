//! Scoped ordinary-group "who can add members" policy. No membership
//! operation or invite is involved, and an acknowledgment isn't a snapshot.
use std::{fmt, time::Duration};

use whatsapp_rust::{
    features::{GroupMetadata, MemberAddMode},
    prelude::Client,
    request::InfoQuery,
    wacore::iq::{groups::SetMemberAddModeIq, spec::IqSpec},
    wacore_binary::NodeRef,
};

use crate::{
    group_details::{connected, exact_group_attr, fresh_metadata, role, string_attr},
    protocol_store::WorkerStore,
    text::{Routes, direct, display_name},
    wire::{
        GroupMemberAddMode, GroupMemberAddReview, GroupMemberAddStatus, GroupPropertyChange,
        GroupPropertyOutcome, GroupPropertyRequest, MEMBER_REVIEW_NS, Scope, boot_ns,
        member_review_live,
    },
};

fn observed(metadata: &GroupMetadata) -> Option<GroupMemberAddMode> {
    if metadata.is_parent_group
        || metadata.parent_group_jid.is_some()
        || metadata.is_default_sub_group
        || metadata.is_general_chat
        || metadata.is_suspended
        || metadata.is_hidden_group
        || metadata.is_incognito
        || metadata.is_support_group
        || metadata.has_missing_participant_identification
        || !(1..=1024).contains(&metadata.participants.len())
        || metadata
            .participant_count
            .is_some_and(|n| n as usize != metadata.participants.len())
    {
        return None;
    }
    let subject = metadata.subject.as_deref()?;
    if subject.is_empty() || display_name(subject) != subject {
        return None;
    }
    // Absence/unknown is not a default. Only the pin's two recognized
    // values can be shown or proposed.
    Some(match metadata.member_add_mode? {
        MemberAddMode::AdminAdd => GroupMemberAddMode::AdminsOnly,
        MemberAddMode::AllMemberAdd => GroupMemberAddMode::AllMembers,
    })
}

struct Authority {
    item: Scope,
    revision: Scope,
    current: GroupMemberAddMode,
}

fn version(value: &str) -> bool {
    (1..=128).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn authority(
    routes: &Routes,
    account: Scope,
    peer: Scope,
    metadata: &GroupMetadata,
    own: usize,
    until_ns: u64,
) -> Option<Authority> {
    let current = observed(metadata)?;
    let member = metadata.participants.get(own)?;
    let role = role(member);
    if !role.can_edit_group() {
        return None;
    }
    let primary = direct(&member.jid)?;
    if primary != member.jid {
        return None;
    }

    let group_creation = metadata.creation_time.filter(|time| *time > 0)?;
    let subject = metadata.subject.as_deref()?;
    let roster = metadata
        .participant_version_id
        .as_deref()
        .filter(|s| version(s))?;
    let admins = metadata
        .admin_version_id
        .as_deref()
        .filter(|s| version(s))?;
    let item = routes.digest(
        b"group-member-add-mode-pending/v1",
        &[&account, &peer, &group_creation.to_be_bytes()],
    );
    let revision = routes.digest(
        b"group-member-add-mode-review/v1",
        &[
            &item,
            subject.as_bytes(),
            &metadata.subject_time.unwrap_or_default().to_be_bytes(),
            primary.to_string().as_bytes(),
            &[role as u8, current as u8],
            admins.as_bytes(),
            roster.as_bytes(),
            &until_ns.to_be_bytes(),
        ],
    );
    Some(Authority {
        item,
        revision,
        current,
    })
}

pub(crate) fn offer(
    routes: &Routes,
    store: Option<&WorkerStore>,
    scope: Scope,
    peer: Scope,
    metadata: &GroupMetadata,
    own: usize,
) -> Option<GroupMemberAddStatus> {
    let current = observed(metadata)?;
    let review = store.and_then(|store| {
        if !matches!(store.group_leave_attempted(peer), Ok(false)) {
            return None;
        }
        let until_ns = boot_ns()?.checked_add(MEMBER_REVIEW_NS)?;
        let proof = authority(routes, scope, peer, metadata, own, until_ns)?;
        Some(if store.group_member_add_mode_pending(proof.item).ok()? {
            GroupMemberAddReview::Pending
        } else {
            GroupMemberAddReview::Review {
                revision: proof.revision,
                until_ns,
            }
        })
    });
    Some(GroupMemberAddStatus { current, review })
}

// Use the exact standard typed request used by Groups::set_member_add_mode.
// The pin's default parser returns unit even without semantic reply data;
// only an authenticated, same-group IQ reply to this request retires a hold.
struct ExactMode(SetMemberAddModeIq);

#[derive(Debug)]
struct InvalidAcknowledgment;

impl fmt::Display for InvalidAcknowledgment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid group member-add permission acknowledgment")
    }
}

impl std::error::Error for InvalidAcknowledgment {}

impl IqSpec for ExactMode {
    type Response = ();
    type Error = InvalidAcknowledgment;

    fn build_iq(&self) -> InfoQuery<'static> {
        self.0.build_iq()
    }

    fn uses_contextual_response(&self) -> bool {
        true
    }

    fn parse_response_with_context(
        &self,
        response: &NodeRef<'_>,
        request: &NodeRef<'_>,
    ) -> Result<(), InvalidAcknowledgment> {
        let id = string_attr(request, "id")
            .filter(|id| version(id))
            .ok_or(InvalidAcknowledgment)?;
        if request.tag() != "iq"
            || string_attr(request, "type") != Some("set")
            || !exact_group_attr(request, "to", &self.0.group_jid)
            || string_attr(response, "id") != Some(id)
        {
            return Err(InvalidAcknowledgment);
        }
        self.parse_response(response)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<(), InvalidAcknowledgment> {
        if response.tag() != "iq"
            || string_attr(response, "type") != Some("result")
            || !exact_group_attr(response, "from", &self.0.group_jid)
            || response.get_attr("error").is_some()
            || response.get_optional_child("error").is_some()
        {
            return Err(InvalidAcknowledgment);
        }
        Ok(())
    }
}

pub(crate) async fn submit(
    client: &Client,
    routes: &Routes,
    store: &WorkerStore,
    scope: Scope,
    command: GroupPropertyRequest,
) -> GroupPropertyOutcome {
    use GroupPropertyOutcome as Outcome;
    let GroupPropertyChange::SetMemberAdd { mode, until_ns } = command.change else {
        return Outcome::NotStarted;
    };
    let peer = command.target.peer;
    let live = || {
        member_review_live(until_ns)
            && connected(client, routes, scope)
            && matches!(store.group_leave_attempted(peer), Ok(false))
    };
    if !live() {
        return Outcome::NotStarted;
    }
    let Some(chat) = routes.open_chat_route(&scope, &peer, true, command.target.route) else {
        return Outcome::NotStarted;
    };

    // One deliberate fresh, exact group read under the existing Group
    // Details authority. An intervening observed group change invalidates
    // the review; this local fence is not a provider compare-and-set.
    let Some(observed) = routes.group_echo.observation_stamp() else {
        return Outcome::NotStarted;
    };
    let still_reviewed = || live() && routes.group_echo.observation_stamp() == Some(observed);
    let Some((metadata, own)) = fresh_metadata(client, routes, scope, &chat).await else {
        return Outcome::NotStarted;
    };
    let Some(proof) = authority(routes, scope, peer, &metadata, own, until_ns) else {
        return Outcome::NotStarted;
    };
    if proof.revision != command.revision || proof.current == mode {
        return Outcome::ChangedElsewhere;
    }
    if !still_reviewed() {
        return Outcome::NotStarted;
    }
    match store.group_member_add_mode_pending(proof.item) {
        Ok(false) => (),
        Ok(true) => return Outcome::Unknown,
        Err(_) => return Outcome::NotStarted,
    }
    let Ok(fence) = store.reserve_group_member_add_mode(scope, proof.item, mode, command.revision)
    else {
        return Outcome::NotStarted;
    };
    if !still_reviewed() {
        let _ = fence.release();
        return Outcome::NotStarted;
    }
    let setting = match mode {
        GroupMemberAddMode::AdminsOnly => MemberAddMode::AdminAdd,
        GroupMemberAddMode::AllMembers => MemberAddMode::AllMemberAdd,
    };
    let request = ExactMode(SetMemberAddModeIq::new(&chat, setting));
    let response = tokio::time::timeout(Duration::from_secs(12), client.execute(request)).await;
    if matches!(response, Ok(Ok(()))) && live() && fence.release().is_ok() {
        Outcome::Acknowledged
    } else {
        // Retain the exact hold across loss/restart; no app retry or guessed
        // membership or current setting.
        Outcome::Unknown
    }
}
