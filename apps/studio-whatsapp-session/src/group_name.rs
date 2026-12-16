//! One deliberate exact ordinary-group subject change. A fresh read checks
//! authority; the pinned subject setter does not offer server-side CAS.
use std::time::Duration;

use whatsapp_rust::{
    features::{GroupMetadata, GroupSubject},
    prelude::Client,
};

use crate::{
    group_details::{connected, current, role},
    protocol_store::WorkerStore,
    text::{Routes, direct, display_name},
    wire::{
        GroupNameEdit, GroupPropertyChange, GroupPropertyOutcome, GroupPropertyRequest,
        MEMBER_REVIEW_NS, Scope, boot_ns, member_review_live, new_group_name_valid,
    },
};

struct Authority {
    item: Scope,
    review: Scope,
}

fn authority(
    routes: &Routes,
    account: Scope,
    peer: Scope,
    meta: &GroupMetadata,
    own: usize,
    until_ns: u64,
) -> Option<Authority> {
    let member = meta.participants.get(own)?;
    let role = role(member);
    if !role.can_edit_group()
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
            .is_some_and(|n| n as usize != meta.participants.len())
    {
        return None;
    }

    // Bind the provider's exact full title, not the trimmed/normalized
    // display fallback, and require a real observed subject version.
    let name = meta.subject.as_deref()?;
    if name.is_empty() || display_name(name) != name {
        return None;
    }
    let creation = meta
        .creation_time
        .filter(|seconds| *seconds > 0)?
        .to_be_bytes();
    let written = meta
        .subject_time
        .filter(|seconds| (1..=(i64::MAX as u64 / 1000)).contains(seconds))?
        .to_be_bytes();
    let owner = match &meta.subject_owner {
        Some(owner) => direct(owner)?.to_string(),
        None => String::new(),
    };
    let version = |value: &str| {
        (1..=128).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_graphic())
    };
    let admins = meta
        .admin_version_id
        .as_deref()
        .filter(|value| version(value))?;
    let roster = meta
        .participant_version_id
        .as_deref()
        .filter(|value| version(value))?;
    let actor = direct(&member.jid)?.to_string();
    let item = routes.digest(
        b"ordinary-group-name-in-flight/v1",
        &[&account, &peer, &creation],
    );
    let review = routes.digest(
        b"ordinary-group-name-review/v1",
        &[
            &item,
            name.as_bytes(),
            &written,
            owner.as_bytes(),
            actor.as_bytes(),
            &[role as u8, u8::from(meta.is_locked)],
            admins.as_bytes(),
            roster.as_bytes(),
            &until_ns.to_be_bytes(),
        ],
    );
    Some(Authority { item, review })
}

pub(crate) fn offer(
    routes: &Routes,
    store: &WorkerStore,
    account: Scope,
    peer: Scope,
    meta: &GroupMetadata,
    own: usize,
) -> Option<GroupNameEdit> {
    let until_ns = boot_ns()?.checked_add(MEMBER_REVIEW_NS)?;
    let proof = authority(routes, account, peer, meta, own, until_ns)?;
    if store.group_name_pending(proof.item).ok()? {
        Some(GroupNameEdit::Pending)
    } else {
        Some(GroupNameEdit::Review {
            revision: proof.review,
            until_ns,
        })
    }
}

pub(crate) async fn submit(
    client: &Client,
    routes: &Routes,
    store: &WorkerStore,
    account: Scope,
    command: GroupPropertyRequest,
) -> GroupPropertyOutcome {
    use GroupPropertyOutcome as Outcome;
    let Some(until_ns) = command
        .change
        .expires()
        .filter(|until| member_review_live(*until))
    else {
        return Outcome::NotStarted;
    };
    let GroupPropertyChange::SetName { name, .. } = command.change else {
        return Outcome::NotStarted;
    };
    if !new_group_name_valid(&name) {
        return Outcome::NotStarted;
    }
    let Ok(subject) = GroupSubject::new(name) else {
        return Outcome::NotStarted;
    };

    let peer = command.target.peer;
    let Some((chat, metadata, own)) =
        current(client, routes, account, peer, command.target.route).await
    else {
        return Outcome::NotStarted;
    };
    let Some(authority) = authority(routes, account, peer, &metadata, own, until_ns) else {
        return Outcome::NotStarted;
    };
    if authority.review != command.revision || metadata.subject.as_deref() == Some(subject.as_str())
    {
        return Outcome::ChangedElsewhere;
    }
    if !connected(client, routes, account) || !member_review_live(until_ns) {
        return Outcome::NotStarted;
    }

    match store.group_name_pending(authority.item) {
        Ok(false) => (),
        Ok(true) => return Outcome::Unknown,
        Err(_) => return Outcome::NotStarted,
    }
    let Ok(hold) = store.reserve_group_name(account, authority.item, authority.review) else {
        return Outcome::NotStarted;
    };
    if !connected(client, routes, account) || !member_review_live(until_ns) {
        let _ = hold.release();
        return Outcome::NotStarted;
    }

    let api = client.groups();
    match tokio::time::timeout(Duration::from_secs(12), api.set_subject(chat, subject)).await {
        Ok(Ok(())) if connected(client, routes, account) => {
            let _ = hold.release();
            Outcome::Acknowledged
        }
        // After handoff no failure is a license to repeat/undo the request.
        _ => Outcome::Unknown,
    }
}
