//! Explicit exact group info read. No roster persistence, extra contact
//! discovery, automatic requests or raw account/member IDs on the app pipe.
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use whatsapp_rust::{
    Jid,
    features::{
        GroupDescription, GroupError, GroupMetadata, GroupParticipant, PreviousDescription,
    },
    prelude::Client,
    wacore::iq::groups::{GroupMetadataOutcome, GroupQueryIq},
    wacore_binary::{NodeRef, node::ValueRef},
};

use crate::{
    group_add_mode, group_editing, group_join_requests, group_leave,
    group_member::RosterProof,
    group_name,
    protocol_store::WorkerStore,
    relations::local,
    text::{Routes, direct, display_name, group_jid},
    wire::{
        GroupInfoData, GroupInfoRequest, GroupInviteRequest, GroupPropertyChange,
        GroupPropertyKind, GroupPropertyOutcome, GroupPropertyRequest, INVITE_PREVIEW_NS,
        INVITE_URL_PREFIX, InviteLink, MAX_GROUP_DESCRIPTION, MAX_GROUP_ROSTER, MEMBER_REVIEW_NS,
        RosterMember, RosterRole, Scope, boot_ns, member_review_live, valid_group_description,
        valid_invite_code,
    },
};

pub(crate) fn connected(client: &Client, routes: &Routes, scope: Scope) -> bool {
    client.is_logged_in()
        && client.is_socket_connected()
        && routes.account_scope(client) == Some(scope)
}

pub(crate) async fn current(
    client: &Client,
    routes: &Routes,
    scope: Scope,
    peer: Scope,
    route: Vec<u8>,
) -> Option<(Jid, GroupMetadata, usize)> {
    if !connected(client, routes, scope) {
        return None;
    }
    let chat = routes.open_chat_route(&scope, &peer, true, route)?;
    let groups = client.groups();
    let metadata = tokio::time::timeout(Duration::from_secs(12), groups.fetch_metadata(&chat))
        .await
        .ok()?
        .ok()?;
    if !connected(client, routes, scope)
        || group_jid(&metadata.id).as_ref() != Some(&chat)
        || !(1..=1024).contains(&metadata.participants.len())
    {
        return None;
    }
    let mut exact = metadata
        .participants
        .iter()
        .enumerate()
        .filter(|(_, row)| direct(&row.jid).is_some_and(|member| local(client, &member)));
    let (index, _) = exact.next()?;
    if exact.next().is_some() {
        return None;
    }
    Some((chat, metadata, index))
}

// Use the pinned full query directly, with no phash, cache, LID/PN discovery,
// or reuse of a metadata request already in flight before this check.
pub(crate) async fn fresh_metadata(
    client: &Client,
    routes: &Routes,
    scope: Scope,
    chat: &Jid,
) -> Option<(GroupMetadata, usize)> {
    if !connected(client, routes, scope) {
        return None;
    }
    let GroupMetadataOutcome::Full(raw) = tokio::time::timeout(
        Duration::from_secs(12),
        client.execute(GroupQueryIq::new(chat)),
    )
    .await
    .ok()?
    .ok()?
    else {
        return None;
    };
    let metadata = GroupMetadata::from(*raw);
    if !connected(client, routes, scope)
        || group_jid(&metadata.id).as_ref() != Some(chat)
        || !(1..=1024).contains(&metadata.participants.len())
    {
        return None;
    }
    let mut own = metadata
        .participants
        .iter()
        .enumerate()
        .filter(|(_, row)| direct(&row.jid).is_some_and(|actor| local(client, &actor)));
    let index = own.next()?.0;
    if own.next().is_some() {
        return None;
    }
    Some((metadata, index))
}

pub(crate) fn string_attr<'a>(node: &'a NodeRef<'_>, key: &str) -> Option<&'a str> {
    match node.get_attr(key)? {
        ValueRef::String(value) => Some(value.as_ref()),
        ValueRef::Jid(_) => None,
    }
}

pub(crate) fn address_bounded(value: &ValueRef<'_>) -> bool {
    match value {
        ValueRef::String(raw) => (3..=64).contains(&raw.len()),
        ValueRef::Jid(jid) => (1..=48).contains(&jid.user.len()),
    }
}

pub(crate) fn exact_group_attr(node: &NodeRef<'_>, key: &str, group: &Jid) -> bool {
    node.get_attr(key)
        .filter(|value| address_bounded(value))
        .and_then(ValueRef::to_jid)
        .as_ref()
        == Some(group)
}

/// An expressly requested read of an existing bearer link, not a reset,
/// invite send or join. Check both live authority and the link's group.
pub(crate) async fn read_invite(
    client: Arc<Client>,
    routes: Arc<Routes>,
    command: GroupInviteRequest,
) -> Option<InviteLink> {
    let scope = command.scope;
    let (chat, metadata, own) = current(
        &client,
        &routes,
        scope,
        command.target.peer,
        command.target.route,
    )
    .await?;
    if !role(metadata.participants.get(own)?).can_edit_group()
        || metadata.subject.as_deref().map(display_name).as_deref()
            != Some(command.subject.as_str())
        || metadata.is_parent_group
        || metadata.parent_group_jid.is_some()
        || metadata.is_default_sub_group
        || metadata.is_general_chat
        || metadata.is_hidden_group
        || metadata.is_incognito
        || metadata.is_suspended
        || metadata.is_support_group
        || metadata.has_missing_participant_identification
        || !connected(&client, &routes, scope)
    {
        return None;
    }

    let groups = client.groups();
    let url = tokio::time::timeout(
        Duration::from_secs(12),
        groups.get_invite_link(chat.clone(), false),
    )
    .await
    .ok()?
    .ok()?;
    let code = url
        .strip_prefix(INVITE_URL_PREFIX)
        .filter(|code| valid_invite_code(code))?;
    if !connected(&client, &routes, scope) {
        return None;
    }

    let named_group = tokio::time::timeout(Duration::from_secs(12), groups.get_invite_info(code))
        .await
        .ok()?
        .ok()?;
    if group_jid(&named_group.id).as_ref() != Some(&chat) || !connected(&client, &routes, scope) {
        return None;
    }
    let invite = InviteLink {
        code: code.to_owned(),
        until_ns: boot_ns()?.checked_add(INVITE_PREVIEW_NS)?,
    };
    invite.live().then_some(invite)
}

pub(crate) fn role(member: &GroupParticipant) -> RosterRole {
    if member.is_super_admin() {
        RosterRole::SuperAdmin
    } else if member.is_admin() {
        RosterRole::Admin
    } else {
        RosterRole::Member
    }
}

fn excerpt(raw: Option<&str>) -> (Option<String>, bool) {
    let Some(raw) = raw else {
        return (None, false);
    };
    let mut out = String::new();
    let mut clipped = false;
    for c in raw.chars() {
        if (c.is_control() && c != '\n' && c != '\t')
            || matches!(c,
            '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            clipped = true;
            continue;
        }
        if out.len() + c.len_utf8() > MAX_GROUP_DESCRIPTION {
            clipped = true;
            break;
        }
        out.push(c);
    }
    let out = out.trim();
    if out.is_empty() {
        (None, false)
    } else {
        (Some(out.to_owned()), clipped)
    }
}

pub(crate) async fn load(
    client: Arc<Client>,
    routes: Arc<Routes>,
    scope: Scope,
    command: GroupInfoRequest,
    leave_store: Option<Arc<WorkerStore>>,
    review: Option<crate::group_device_echo::Review>,
) -> Option<GroupInfoData> {
    // One explicit Group Details read, never a second data request for
    // mirroring. Its full answer must postdate the user's read, not coalesce
    // behind an action's older in-flight roster.
    let chat = routes.open_chat_route(&scope, &command.peer, true, command.route)?;
    let (metadata, own) = fresh_metadata(&client, &routes, scope, &chat).await?;
    let description_revision = description_revision(&routes, &scope, &command.peer, &metadata, own);
    let join_requests = group_join_requests::offer(&routes, scope, command.peer, &metadata, own);
    let posting = leave_store.as_ref().and_then(|store| {
        let until = boot_ns()?.checked_add(MEMBER_REVIEW_NS)?;
        let authority = posting_authority(&routes, &scope, &command.peer, &metadata, own, until)?;
        match store.group_posting_pending(authority.item) {
            Ok(pending) => Some((authority.revision, until, pending)),
            Err(_) => None,
        }
    });
    let editing = leave_store.as_ref().and_then(|store| {
        group_editing::offer(&routes, store, scope, command.peer, &metadata, own)
    });
    let member_add = group_add_mode::offer(
        &routes,
        leave_store.as_deref(),
        scope,
        command.peer,
        &metadata,
        own,
    );
    let posting_pending = posting.is_some_and(|(_, _, pending)| pending);
    let posting_revision = posting
        .filter(|(_, _, pending)| !pending)
        .map(|(revision, _, _)| revision);
    let posting_until_ns = posting
        .filter(|(_, _, pending)| !pending)
        .map(|(_, until, _)| until);
    let leave_state = leave_store
        .as_ref()
        .map(|store| store.group_leave_attempted(command.peer));
    let leave_attempted = matches!(leave_state, Some(Ok(true)));
    let leave_revision = if matches!(leave_state, Some(Ok(false))) {
        group_leave::revision(&routes, &scope, &command.peer, &metadata, own)
    } else {
        None
    };
    let fetched_ms = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()?;
    let subject = metadata
        .subject
        .as_deref()
        .map(display_name)
        .filter(|s| !s.is_empty());
    let subject_version_ms = subject
        .as_ref()
        .and(metadata.subject_time)
        .and_then(|secs| secs.checked_mul(1000))
        .and_then(|ms| i64::try_from(ms).ok())
        .filter(|ms| *ms > 0);
    let (description, excerpt) = excerpt(metadata.description.as_deref());
    let name_edit = leave_store
        .as_ref()
        .and_then(|store| group_name::offer(&routes, store, scope, command.peer, &metadata, own));
    let membership = leave_store.as_ref().and_then(|store| {
        RosterProof::new(&client, &routes, scope, command.peer, &metadata, own)
            .zip(boot_ns().and_then(|now| now.checked_add(MEMBER_REVIEW_NS)))
            .map(|(proof, until)| (proof, until, store))
    });
    let mut roster = vec![RosterMember {
        directory_peer: None,
        remove_proof: None,
        role_proof: None,
        mine: true,
        role: role(&metadata.participants[own]),
    }];
    let mut peers = HashSet::with_capacity(MAX_GROUP_ROSTER);
    for (index, participant) in metadata.participants.iter().enumerate() {
        if index == own {
            continue;
        }
        let Some(actor) = direct(&participant.jid) else {
            continue;
        };
        if !peers.insert(actor.clone()) {
            continue;
        }
        let directory_peer = membership
            .as_ref()
            .and_then(|(proof, _, _)| proof.contact_peer(&routes, index))
            .unwrap_or_else(|| routes.peer(&scope, &actor.to_string()));
        roster.push(RosterMember {
            directory_peer: Some(directory_peer),
            remove_proof: membership
                .as_ref()
                .and_then(|(proof, until, store)| proof.offer(&routes, store, index, *until)),
            role_proof: membership
                .as_ref()
                .and_then(|(proof, until, store)| proof.role_offer(&routes, store, index, *until)),
            mine: false,
            role: role(participant),
        });
        if roster.len() == MAX_GROUP_ROSTER {
            break;
        }
    }
    let add_proof = membership
        .as_ref()
        .and_then(|(proof, until, _)| proof.add_offer(&routes, *until));
    let member_until_ns = membership
        .filter(|_| {
            add_proof.is_some()
                || roster
                    .iter()
                    .any(|row| row.remove_proof.is_some() || row.role_proof.is_some())
        })
        .map(|(_, until, _)| until);
    if matches!(leave_state, Some(Ok(false)))
        && let Some(review) = review
    {
        routes
            .group_echo
            .observe(&client, &routes, review, &chat, &metadata, own);
    }
    Some(GroupInfoData {
        fetched_ms,
        subject,
        subject_version_ms,
        name_edit,
        description,
        description_revision,
        posting_revision,
        posting_until_ns,
        posting_pending,
        admin_editing: metadata.is_locked,
        editing,
        member_add,
        leave_revision,
        leave_attempted,
        member_until_ns,
        add_proof,
        join_requests,
        excerpt,
        admin_posting: metadata.is_announcement,
        disappearing_seconds: metadata
            .ephemeral
            .map_or(Some(0), |e| e.expiration)
            .filter(|n| *n <= 31_536_000),
        returned: u16::try_from(metadata.participants.len()).ok()?,
        reported: metadata
            .participant_count
            .filter(|n| (1..=100_000).contains(n)),
        roster,
    })
}

// Bind the exact fully displayed description and server revision without ever
// putting the server token on the pipe. Never grant a write from an excerpt,
// incomplete old value, community/subgroup, or a non-admin roster entry.
fn description_revision(
    routes: &Routes,
    account: &Scope,
    peer: &Scope,
    meta: &GroupMetadata,
    own: usize,
) -> Option<Scope> {
    if !role(meta.participants.get(own)?).can_edit_group()
        || meta.is_parent_group
        || meta.parent_group_jid.is_some()
        || meta.is_default_sub_group
        || meta.is_general_chat
        || meta.is_suspended
        || meta.is_hidden_group
        || meta.is_incognito
    {
        return None;
    }
    let created = meta.creation_time.filter(|sec| *sec != 0)?.to_be_bytes();
    let (id, body) = match (meta.description_id.as_deref(), meta.description.as_deref()) {
        (None, None) => ("", ""),
        (Some(id), Some(body))
            if (1..=128).contains(&id.len())
                && id.bytes().all(|b| b.is_ascii_graphic())
                && valid_group_description(body) =>
        {
            (id, body)
        }
        _ => return None,
    };
    Some(routes.digest(
        b"exact-group-description-for-review/v1",
        &[account, peer, &created, id.as_bytes(), body.as_bytes()],
    ))
}

struct PostingAuthority {
    item: Scope,
    revision: Scope,
}

fn posting_authority(
    routes: &Routes,
    scope: &Scope,
    peer: &Scope,
    meta: &GroupMetadata,
    own: usize,
    until_ns: u64,
) -> Option<PostingAuthority> {
    let member = meta.participants.get(own)?;
    let own_role = role(member);
    if !own_role.can_edit_group()
        || meta.is_parent_group
        || meta.parent_group_jid.is_some()
        || meta.is_default_sub_group
        || meta.is_general_chat
        || meta.is_suspended
        || meta.is_hidden_group
        || meta.is_incognito
        || meta.is_support_group
        || meta.has_missing_participant_identification
        || meta
            .participant_count
            .is_some_and(|reported| reported as usize != meta.participants.len())
    {
        return None;
    }
    let created = meta.creation_time.filter(|time| *time > 0)?.to_be_bytes();
    let subject = display_name(meta.subject.as_deref()?);
    if subject.is_empty() {
        return None;
    }
    let version = |value: &str| {
        (1..=128).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_graphic())
    };
    let admin = meta
        .admin_version_id
        .as_deref()
        .filter(|value| version(value))?;
    let members = meta
        .participant_version_id
        .as_deref()
        .filter(|value| version(value))?;
    let actor = direct(&member.jid)?.to_string();
    let item = routes.digest(
        b"ordinary-group-posting-in-flight/v1",
        &[scope, peer, &created],
    );
    let revision = routes.digest(
        b"ordinary-group-posting-review/v1",
        &[
            &item,
            subject.as_bytes(),
            &meta.subject_time.unwrap_or(0).to_be_bytes(),
            actor.as_bytes(),
            &[own_role as u8, u8::from(meta.is_announcement)],
            admin.as_bytes(),
            members.as_bytes(),
            &until_ns.to_be_bytes(),
        ],
    );
    Some(PostingAuthority { item, revision })
}

async fn change_posting(
    client: &Client,
    routes: &Routes,
    store: &WorkerStore,
    scope: Scope,
    command: GroupPropertyRequest,
) -> GroupPropertyOutcome {
    use GroupPropertyOutcome as Outcome;
    let GroupPropertyChange::SetPosting {
        admins_only,
        until_ns,
    } = command.change
    else {
        return Outcome::NotStarted;
    };
    if !member_review_live(until_ns) {
        return Outcome::NotStarted;
    }
    // Confirm permits one fresh current-group read. This SDK operation
    // does not expose a server-side CAS; WhatsApp remains the authority.
    let peer = command.target.peer;
    let Some((chat, metadata, own)) =
        current(client, routes, scope, peer, command.target.route).await
    else {
        return Outcome::NotStarted;
    };
    let Some(review) = posting_authority(routes, &scope, &peer, &metadata, own, until_ns) else {
        return Outcome::NotStarted;
    };
    if review.revision != command.revision || metadata.is_announcement == admins_only {
        return Outcome::ChangedElsewhere;
    }
    if !connected(client, routes, scope) || !member_review_live(until_ns) {
        return Outcome::NotStarted;
    }
    match store.group_posting_pending(review.item) {
        Ok(false) => (),
        Ok(true) => return Outcome::Unknown,
        Err(_) => return Outcome::NotStarted,
    }
    let Ok(fence) = store.reserve_group_posting(scope, review.item, admins_only, command.revision)
    else {
        return Outcome::NotStarted;
    };
    if !connected(client, routes, scope) || !member_review_live(until_ns) {
        let _ = fence.release();
        return Outcome::NotStarted;
    }
    let groups = client.groups();
    match tokio::time::timeout(
        Duration::from_secs(12),
        groups.set_announce(chat, admins_only),
    )
    .await
    {
        Ok(Ok(())) if connected(client, routes, scope) => {
            let _ = fence.release();
            Outcome::Acknowledged
        }
        _ => Outcome::Unknown,
    }
}

pub(crate) async fn change_property(
    client: Arc<Client>,
    routes: Arc<Routes>,
    scope: Scope,
    command: GroupPropertyRequest,
    store: Option<Arc<WorkerStore>>,
) -> GroupPropertyOutcome {
    use GroupPropertyOutcome as Outcome;
    match command.change.kind() {
        GroupPropertyKind::Posting => {
            return match store {
                Some(store) => change_posting(&client, &routes, &store, scope, command).await,
                None => Outcome::NotStarted,
            };
        }
        GroupPropertyKind::Editing => {
            return match store {
                Some(store) => {
                    group_editing::submit(&client, &routes, &store, scope, command).await
                }
                None => Outcome::NotStarted,
            };
        }
        GroupPropertyKind::MemberAdd => {
            return match store {
                Some(store) => {
                    group_add_mode::submit(&client, &routes, &store, scope, command).await
                }
                None => Outcome::NotStarted,
            };
        }
        GroupPropertyKind::Name => {
            return match store {
                Some(store) => group_name::submit(&client, &routes, &store, scope, command).await,
                None => Outcome::NotStarted,
            };
        }
        GroupPropertyKind::Description => (),
    }
    let GroupPropertyRequest {
        target,
        revision,
        change,
    } = command;
    // Deliberate Confirm covers one exact current-membership check. No
    // background refresh and no SDK Resolve branch that could rebase a write.
    let Some((chat, metadata, own)) =
        current(&client, &routes, scope, target.peer, target.route).await
    else {
        return Outcome::NotStarted;
    };
    let Some(current_revision) =
        description_revision(&routes, &scope, &target.peer, &metadata, own)
    else {
        return Outcome::NotStarted;
    };
    if current_revision != revision {
        return Outcome::ChangedElsewhere;
    }
    let description = match change {
        GroupPropertyChange::SetDescription(body)
            if valid_group_description(&body) && metadata.description.as_ref() != Some(&body) =>
        {
            match GroupDescription::new(body) {
                Ok(text) => Some(text),
                Err(_) => return Outcome::NotStarted,
            }
        }
        GroupPropertyChange::ClearDescription if metadata.description.is_some() => None,
        _ => return Outcome::NotStarted,
    };
    if !connected(&client, &routes, scope) {
        return Outcome::NotStarted;
    }
    let previous = PreviousDescription::from(metadata.description_id.as_deref());
    let groups = client.groups();
    match tokio::time::timeout(
        Duration::from_secs(12),
        groups.set_description(chat, description, previous),
    )
    .await
    {
        Ok(Ok(())) if connected(&client, &routes, scope) => Outcome::Acknowledged,
        Ok(Err(GroupError::DescriptionConflict)) => Outcome::ChangedElsewhere,
        // No replay: a transport failure is not proof that WhatsApp did not
        // apply the user's one reviewed operation.
        _ => Outcome::Unknown,
    }
}
