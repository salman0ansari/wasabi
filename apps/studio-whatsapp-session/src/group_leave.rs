//! The standard, exact single-group Leave verb. A correlated IQ response
//! is only acknowledgement; actual removal needs an authenticated self event.
use crate::{
    group_details::current,
    groups::Membership,
    protocol_store::WorkerStore,
    text::{Routes, direct, display_name},
    wire::{GroupLeaveOutcome, GroupLeaveRequest, Scope},
};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;
use whatsapp_rust::{features::GroupMetadata, prelude::Client};

pub(crate) fn revision(
    routes: &Routes,
    scope: &Scope,
    peer: &Scope,
    metadata: &GroupMetadata,
    own: usize,
) -> Option<Scope> {
    // Community or linked-group side effects are outside the reviewed
    // standalone group action. Missing identities are not a roster proof.
    if metadata.is_parent_group
        || metadata.parent_group_jid.is_some()
        || metadata.is_default_sub_group
        || metadata.is_general_chat
        || metadata.is_suspended
        || metadata.is_hidden_group
        || metadata.is_incognito
        || metadata.has_missing_participant_identification
    {
        return None;
    }
    let subject = display_name(metadata.subject.as_deref()?);
    if subject.is_empty() {
        return None;
    }
    let created = metadata.creation_time.filter(|t| *t > 0)?.to_be_bytes();
    let subject_time = metadata.subject_time.unwrap_or(0).to_be_bytes();
    let me = direct(&metadata.participants.get(own)?.jid)?.to_string();
    Some(routes.digest(
        b"reviewed-standalone-group-leave/v1",
        &[
            scope,
            peer,
            &created,
            &subject_time,
            subject.as_bytes(),
            me.as_bytes(),
        ],
    ))
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    scope: Scope,
    command: GroupLeaveRequest,
    store: Arc<WorkerStore>,
    mut seen: watch::Receiver<Option<Membership>>,
) -> GroupLeaveOutcome {
    use GroupLeaveOutcome as Outcome;
    let peer = command.target.peer;
    let Some((chat, metadata, own)) =
        current(&client, &routes, scope, peer, command.target.route).await
    else {
        return Outcome::NotStarted;
    };
    if revision(&routes, &scope, &peer, &metadata, own) != Some(command.revision) {
        return Outcome::NotStarted;
    }
    let still_linked = || {
        client.is_logged_in()
            && client.is_socket_connected()
            && routes.account_scope(&client) == Some(scope)
    };
    if !still_linked() {
        return Outcome::NotStarted;
    }
    let Some(now) = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .filter(|n| *n > 0)
    else {
        return Outcome::NotStarted;
    };
    if store
        .reserve_group_leave(scope, peer, command.revision)
        .is_err()
        || !still_linked()
    {
        return Outcome::NotStarted;
    }
    // Do not let an old already-observed event count. Only a subsequent
    // exact account+group notification can speak to actual membership.
    let _ = seen.borrow_and_update();
    let groups = client.groups();
    let acknowledged = matches!(
        tokio::time::timeout(Duration::from_secs(12), groups.leave(chat)).await,
        Ok(Ok(()))
    );
    let observed = async {
        loop {
            seen.changed().await.ok()?;
            let latest = *seen.borrow_and_update();
            if let Some(event) = latest
                && event.scope == scope
                && event.peer == peer
                && !event.joined
                && event.at_ms >= now.saturating_sub(1_000)
                && event.at_ms <= now.saturating_add(60_000)
            {
                return Some(event.at_ms);
            }
        }
    };
    if let Ok(Some(at)) = tokio::time::timeout(Duration::from_secs(4), observed).await
        && still_linked()
    {
        Outcome::ObservedRemoved(at)
    } else if acknowledged {
        Outcome::Acknowledged
    } else {
        Outcome::Unknown
    }
}
