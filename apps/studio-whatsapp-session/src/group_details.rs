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
};

use crate::{
    group_leave,
    group_member::RosterProof,
    protocol_store::WorkerStore,
    relations::local,
    text::{Routes, direct, display_name, group_jid},
    wire::{
        GroupDescriptionChange, GroupDescriptionOutcome, GroupDescriptionRequest, GroupInfoData,
        GroupInfoRequest, MAX_GROUP_DESCRIPTION, MAX_GROUP_ROSTER, MEMBER_REVIEW_NS, RosterMember,
        RosterRole, Scope, boot_ns, valid_group_description,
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
) -> Option<GroupInfoData> {
    let (_, metadata, own) = current(&client, &routes, scope, command.peer, command.route).await?;
    let description_revision = description_revision(&routes, &scope, &command.peer, &metadata, own);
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
    Some(GroupInfoData {
        fetched_ms,
        subject,
        subject_version_ms,
        description,
        description_revision,
        leave_revision,
        leave_attempted,
        member_until_ns,
        add_proof,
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

pub(crate) async fn change_description(
    client: Arc<Client>,
    routes: Arc<Routes>,
    scope: Scope,
    command: GroupDescriptionRequest,
) -> GroupDescriptionOutcome {
    use GroupDescriptionOutcome as Outcome;
    let GroupDescriptionRequest {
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
        GroupDescriptionChange::Set(body)
            if valid_group_description(&body) && metadata.description.as_ref() != Some(&body) =>
        {
            match GroupDescription::new(body) {
                Ok(text) => Some(text),
                Err(_) => return Outcome::NotStarted,
            }
        }
        GroupDescriptionChange::Clear if metadata.description.is_some() => None,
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
