//! Exact explicitly reviewed contacts, one normal SDK create, only a
//! correlated typed group identity. No fallback invites or member guessing.
use crate::{
    protocol_store::WorkerStore,
    relations::local,
    text::{Routes, direct, display_name, group_jid},
    wire::{
        CreateGroupRequest, CreatedGroupRoute, GroupCreateOutcome, Scope, new_group_name_valid,
    },
};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use whatsapp_rust::{
    features::{GroupCreateOptions, GroupParticipantOptions, GroupSubject},
    prelude::Client,
};

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    store: Arc<WorkerStore>,
    request: CreateGroupRequest,
) -> GroupCreateOutcome {
    use GroupCreateOutcome as Outcome;
    let live = || {
        client.is_logged_in()
            && client.is_socket_connected()
            && routes.account_scope(&client) == Some(request.scope)
    };
    if !live() || !new_group_name_valid(&request.title) {
        return Outcome::NotStarted;
    }
    let Ok(subject) = GroupSubject::new(request.title.as_str()) else {
        return Outcome::NotStarted;
    };
    let mut sorted = BTreeSet::new();
    let mut members = Vec::with_capacity(request.members.len());
    for selected in request.members {
        let Some(jid) =
            routes.open_chat_route(&request.scope, &selected.peer, false, selected.route)
        else {
            return Outcome::NotStarted;
        };
        // These picks are exact PN address-book entries. Do not resolve LIDs
        // from an address-book display label or add anything not reviewed.
        if !jid.is_pn()
            || direct(&jid).as_ref() != Some(&jid)
            || local(&client, &jid)
            || !sorted.insert(selected.peer)
        {
            return Outcome::NotStarted;
        }
        members.push(GroupParticipantOptions::new(jid));
    }
    if members.is_empty() {
        return Outcome::NotStarted;
    }
    let mut values = Vec::with_capacity(sorted.len() * 32);
    for peer in sorted {
        values.extend_from_slice(&peer);
    }
    let intent = routes.digest(
        b"ordinary-group-create/v1",
        &[&request.scope, subject.as_str().as_bytes(), &values],
    );
    match store.group_create_attempted(intent) {
        Ok(false) => (),
        Ok(true) => return Outcome::PreviouslyAttempted,
        Err(_) => return Outcome::NotStarted,
    }
    if store.reserve_group_create(request.scope, intent).is_err() || !live() {
        return Outcome::NotStarted;
    }
    let options = GroupCreateOptions::new(subject.into_string()).with_participants(members);
    let groups = client.groups();
    let Ok(Ok(result)) =
        tokio::time::timeout(Duration::from_secs(18), groups.create_group(options)).await
    else {
        return Outcome::Unknown;
    };
    let group = result.metadata;
    if !live()
        || group.is_parent_group
        || group.parent_group_jid.is_some()
        || group.is_default_sub_group
        || group.is_general_chat
        || group.is_hidden_group
        || group.is_suspended
        || group.is_incognito
        || !(group
            .creator
            .iter()
            .chain(group.creator_pn.iter())
            .any(|jid| direct(jid).is_some_and(|jid| local(&client, &jid)))
            || group
                .participants
                .iter()
                .filter(|p| {
                    p.is_super_admin() && direct(&p.jid).is_some_and(|jid| local(&client, &jid))
                })
                .take(2)
                .count()
                == 1)
    {
        return Outcome::Unknown;
    }
    let Some(jid) = group_jid(&group.id) else {
        return Outcome::Unknown;
    };
    let address = jid.to_string();
    let peer = routes.peer(&request.scope, &address);
    let Ok(route) = routes.seal(&request.scope, &peer, &address) else {
        return Outcome::Unknown;
    };
    let subject = group
        .subject
        .as_deref()
        .map(display_name)
        .filter(|s| !s.is_empty())
        .zip(
            group
                .subject_time
                .or(group.creation_time)
                .and_then(|seconds| seconds.checked_mul(1000))
                .and_then(|ms| i64::try_from(ms).ok())
                .filter(|ms| *ms > 0),
        );
    // The create reply returns a group. We don't infer whether any contact
    // was added, send an invitation or do a follow-up provider lookup.
    Outcome::Created(CreatedGroupRoute {
        peer,
        route,
        subject,
    })
}
