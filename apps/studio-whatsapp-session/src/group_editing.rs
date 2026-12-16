//! One reviewed ordinary-group permission change. This controls editing
//! group info, not posting. The SDK does not provide server compare-and-set.
use std::{fmt, time::Duration};

use whatsapp_rust::{
    features::GroupMetadata,
    prelude::Client,
    request::InfoQuery,
    wacore::iq::{groups::SetGroupLockedIq, spec::IqSpec},
    wacore_binary::NodeRef,
};

use crate::{
    group_details::{connected, exact_group_attr, fresh_metadata, role, string_attr},
    protocol_store::WorkerStore,
    text::{Routes, direct, display_name},
    wire::{
        GroupEditingReview, GroupPropertyChange, GroupPropertyOutcome, GroupPropertyRequest,
        MEMBER_REVIEW_NS, Scope, boot_ns, member_review_live,
    },
};

struct Authority {
    item: Scope,
    revision: Scope,
}

fn authority(
    routes: &Routes,
    account: Scope,
    peer: Scope,
    meta: &GroupMetadata,
    own: usize,
    until_ns: u64,
) -> Option<Authority> {
    let actor = meta.participants.get(own)?;
    let role = role(actor);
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
            .is_some_and(|reported| reported as usize != meta.participants.len())
    {
        return None;
    }
    let creation = meta.creation_time.filter(|value| *value > 0)?;
    let subject = meta.subject.as_deref()?;
    if subject.is_empty() || display_name(subject) != subject {
        return None;
    }
    let valid_version = |value: &str| {
        (1..=128).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_graphic())
    };
    let admins = meta
        .admin_version_id
        .as_deref()
        .filter(|value| valid_version(value))?;
    let roster = meta
        .participant_version_id
        .as_deref()
        .filter(|value| valid_version(value))?;
    let actor = direct(&actor.jid)?.to_string();
    let item = routes.digest(
        b"ordinary-group-editing-in-flight/v1",
        &[&account, &peer, &creation.to_be_bytes()],
    );
    let revision = routes.digest(
        b"ordinary-group-editing-review/v1",
        &[
            &item,
            subject.as_bytes(),
            &meta.subject_time.unwrap_or_default().to_be_bytes(),
            actor.as_bytes(),
            &[role as u8, u8::from(meta.is_locked)],
            admins.as_bytes(),
            roster.as_bytes(),
            &until_ns.to_be_bytes(),
        ],
    );
    Some(Authority { item, revision })
}

pub(crate) fn offer(
    routes: &Routes,
    store: &WorkerStore,
    scope: Scope,
    peer: Scope,
    meta: &GroupMetadata,
    own: usize,
) -> Option<GroupEditingReview> {
    let until_ns = boot_ns()?.checked_add(MEMBER_REVIEW_NS)?;
    let proof = authority(routes, scope, peer, meta, own, until_ns)?;
    if store.group_editing_pending(proof.item).ok()? {
        Some(GroupEditingReview::Pending)
    } else {
        Some(GroupEditingReview::Review {
            revision: proof.revision,
            until_ns,
        })
    }
}

// The request body exactly matches the public Groups::set_locked helper.
// Require the active IQ ID and exact group sender before releasing a hold;
// a correlated acknowledgment is not proof of the current group policy.
struct ExactLock(SetGroupLockedIq);

#[derive(Debug)]
struct InvalidAcknowledgment;

impl fmt::Display for InvalidAcknowledgment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid group editing permission acknowledgment")
    }
}

impl std::error::Error for InvalidAcknowledgment {}

impl IqSpec for ExactLock {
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
    ) -> Result<Self::Response, Self::Error> {
        let id = string_attr(request, "id").ok_or(InvalidAcknowledgment)?;
        if !(1..=128).contains(&id.len())
            || request.tag() != "iq"
            || string_attr(request, "type") != Some("set")
            || !exact_group_attr(request, "to", &self.0.group_jid)
            || string_attr(response, "id") != Some(id)
        {
            return Err(InvalidAcknowledgment);
        }
        self.parse_response(response)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        if response.tag() != "iq"
            || string_attr(response, "type") != Some("result")
            || !exact_group_attr(response, "from", &self.0.group_jid)
            || response.get_attr("error").is_some()
            || response.get_optional_child("error").is_some()
        {
            Err(InvalidAcknowledgment)
        } else {
            self.0
                .parse_response(response)
                .map_err(|_| InvalidAcknowledgment)
        }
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
    let GroupPropertyChange::SetEditing {
        admins_only,
        until_ns,
    } = command.change
    else {
        return Outcome::NotStarted;
    };
    if !member_review_live(until_ns) || !connected(client, routes, scope) {
        return Outcome::NotStarted;
    }
    let peer = command.target.peer;
    let Some(chat) = routes.open_chat_route(&scope, &peer, true, command.target.route) else {
        return Outcome::NotStarted;
    };
    let Some((metadata, own)) = fresh_metadata(client, routes, scope, &chat).await else {
        return Outcome::NotStarted;
    };
    let Some(proof) = authority(routes, scope, peer, &metadata, own, until_ns) else {
        return Outcome::NotStarted;
    };
    if proof.revision != command.revision || metadata.is_locked == admins_only {
        return Outcome::ChangedElsewhere;
    }
    if !member_review_live(until_ns) || !connected(client, routes, scope) {
        return Outcome::NotStarted;
    }
    match store.group_editing_pending(proof.item) {
        Ok(false) => (),
        Ok(true) => return Outcome::Unknown,
        Err(_) => return Outcome::NotStarted,
    }
    let Ok(fence) = store.reserve_group_editing(scope, proof.item, admins_only, command.revision)
    else {
        return Outcome::NotStarted;
    };
    if !member_review_live(until_ns) || !connected(client, routes, scope) {
        let _ = fence.release();
        return Outcome::NotStarted;
    }
    let operation = if admins_only {
        SetGroupLockedIq::lock(&chat)
    } else {
        SetGroupLockedIq::unlock(&chat)
    };
    let result = tokio::time::timeout(
        Duration::from_secs(12),
        client.execute(ExactLock(operation)),
    )
    .await;
    if matches!(result, Ok(Ok(()))) && connected(client, routes, scope) && fence.release().is_ok() {
        Outcome::Acknowledged
    } else {
        Outcome::Unknown
    }
}
