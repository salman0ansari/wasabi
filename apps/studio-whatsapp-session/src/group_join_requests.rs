//! Transient, explicit admin read of pending requests for one saved group.
//! No contact lookup/enrichment, request decisions, or applicant IDs on IPC.
use std::{collections::HashSet, fmt, sync::Arc, time::Duration};

use whatsapp_rust::{
    Jid,
    features::GroupMetadata,
    prelude::Client,
    request::InfoQuery,
    wacore::iq::{
        groups::{GetMembershipRequestsIq, GroupMetadataOutcome, GroupQueryIq, MembershipRequest},
        spec::IqSpec,
    },
    wacore_binary::{NodeRef, node::ValueRef},
};

use crate::{
    group_details::{connected, role},
    relations::local,
    text::{Routes, direct, display_name, group_jid},
    wire::{
        GroupJoinRequestsOffer, GroupJoinRequestsOutcome, GroupJoinRequestsQuery,
        MAX_JOIN_REQUESTS, MEMBER_REVIEW_NS, Scope, boot_ns, join_requests_expiry,
    },
};

const TIMEOUT: Duration = Duration::from_secs(12);

fn epoch(value: Option<&str>) -> Option<&str> {
    match value {
        Some(value)
            if (1..=128).contains(&value.len())
                && value.bytes().all(|byte| byte.is_ascii_graphic()) =>
        {
            Some(value)
        }
        None => Some(""),
        _ => None,
    }
}

fn authority(
    routes: &Routes,
    account: Scope,
    peer: Scope,
    metadata: &GroupMetadata,
    own: usize,
    until_ns: u64,
) -> Option<Scope> {
    let own = metadata.participants.get(own)?;
    let role = role(own);
    if !role.can_edit_group()
        || !metadata.membership_approval
        || metadata.is_parent_group
        || metadata.parent_group_jid.is_some()
        || metadata.is_default_sub_group
        || metadata.is_general_chat
        || metadata.is_hidden_group
        || metadata.is_incognito
        || metadata.is_suspended
        || metadata.is_support_group
        || metadata.has_missing_participant_identification
        || metadata
            .participant_count
            .is_some_and(|count| count as usize != metadata.participants.len())
    {
        return None;
    }
    let creation = metadata.creation_time.filter(|value| *value != 0)?;
    let subject = metadata.subject.as_deref()?;
    if subject.is_empty() || display_name(subject) != subject {
        return None;
    }
    let actor = direct(&own.jid)?.to_string();
    let admins = epoch(metadata.admin_version_id.as_deref())?;
    let roster = epoch(metadata.participant_version_id.as_deref())?;
    Some(routes.digest(
        b"ordinary-group-pending-join-requests/v1",
        &[
            &account,
            &peer,
            &creation.to_be_bytes(),
            subject.as_bytes(),
            &metadata.subject_time.unwrap_or_default().to_be_bytes(),
            actor.as_bytes(),
            &[role as u8],
            admins.as_bytes(),
            roster.as_bytes(),
            &until_ns.to_be_bytes(),
        ],
    ))
}

pub(crate) fn offer(
    routes: &Routes,
    account: Scope,
    peer: Scope,
    metadata: &GroupMetadata,
    own: usize,
) -> Option<GroupJoinRequestsOffer> {
    let until_ns = boot_ns()?.checked_add(MEMBER_REVIEW_NS)?;
    let proof = authority(routes, account, peer, metadata, own, until_ns)?;
    Some(GroupJoinRequestsOffer { proof, until_ns })
}

// Use the pinned full query directly, with no phash, cache, LID/PN discovery,
// or reuse of a metadata request already in flight before this check.
async fn fresh_metadata(
    client: &Client,
    routes: &Routes,
    scope: Scope,
    chat: &Jid,
) -> Option<(GroupMetadata, usize)> {
    if !connected(client, routes, scope) {
        return None;
    }
    let GroupMetadataOutcome::Full(raw) =
        tokio::time::timeout(TIMEOUT, client.execute(GroupQueryIq::new(chat)))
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

struct BoundedPending(GetMembershipRequestsIq);

enum Pending {
    Rows(Vec<MembershipRequest>),
    TooMany,
}

#[derive(Debug)]
struct InvalidReply;

impl fmt::Display for InvalidReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid group join requests reply")
    }
}

impl std::error::Error for InvalidReply {}

fn string_attr<'a>(node: &'a NodeRef<'_>, key: &str) -> Option<&'a str> {
    match node.get_attr(key)? {
        ValueRef::String(value) => Some(value.as_ref()),
        ValueRef::Jid(_) => None,
    }
}

fn address_bounded(value: &ValueRef<'_>) -> bool {
    match value {
        ValueRef::String(raw) => (3..=64).contains(&raw.len()),
        ValueRef::Jid(jid) => (1..=48).contains(&jid.user.len()),
    }
}

fn exact_group_attr(node: &NodeRef<'_>, key: &str, group: &Jid) -> bool {
    node.get_attr(key)
        .filter(|value| address_bounded(value))
        .and_then(ValueRef::to_jid)
        .as_ref()
        == Some(group)
}

fn request_row(node: &NodeRef<'_>) -> bool {
    if node.tag() != "membership_approval_request" || node.content.is_some() {
        return false;
    }
    let mut address = false;
    let mut time = false;
    for (key, value) in node.attrs_iter() {
        match key.as_ref() {
            "jid" if !address && address_bounded(value) => address = true,
            "request_time"
                if !time
                    && matches!(value, ValueRef::String(raw)
                if (1..=20).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_digit())
                    && raw.parse::<u64>().is_ok()) =>
            {
                time = true
            }
            _ => return false,
        }
    }
    address
}

impl IqSpec for BoundedPending {
    type Response = Pending;
    type Error = InvalidReply;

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
        let id = string_attr(request, "id").ok_or(InvalidReply)?;
        if !(1..=128).contains(&id.len())
            || request.tag() != "iq"
            || string_attr(request, "type") != Some("get")
            || !exact_group_attr(request, "to", &self.0.group_jid)
            || string_attr(response, "id") != Some(id)
        {
            return Err(InvalidReply);
        }
        self.parse_response(response)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        if response.tag() != "iq"
            || string_attr(response, "type") != Some("result")
            || !exact_group_attr(response, "from", &self.0.group_jid)
        {
            return Err(InvalidReply);
        }
        let [list] = response.children().ok_or(InvalidReply)? else {
            return Err(InvalidReply);
        };
        if list.tag() != "membership_approval_requests"
            || (list.content.is_some() && list.children().is_none())
        {
            return Err(InvalidReply);
        }
        let rows = list.children().unwrap_or_default();
        // The SDK decodes the ordinary IQ envelope. Bound the application
        // and typed-list allocations before invoking the pinned list parser.
        if rows.len() > MAX_JOIN_REQUESTS {
            return Ok(Pending::TooMany);
        }
        if rows.iter().any(|row| !request_row(row)) {
            return Err(InvalidReply);
        }
        self.0
            .parse_response(response)
            .map(Pending::Rows)
            .map_err(|_| InvalidReply)
    }
}

fn is_current_member(client: &Client, metadata: &GroupMetadata, candidate: &Jid) -> bool {
    local(client, candidate)
        || metadata.participants.iter().any(|row| {
            std::iter::once(&row.jid)
                .chain(row.phone_number.as_ref())
                .chain(row.lid.as_ref())
                .any(|address| direct(address).as_ref() == Some(candidate))
        })
}

pub(crate) async fn read(
    client: Arc<Client>,
    routes: Arc<Routes>,
    command: GroupJoinRequestsQuery,
) -> GroupJoinRequestsOutcome {
    read_snapshot(&client, &routes, command)
        .await
        .unwrap_or(GroupJoinRequestsOutcome::Unavailable)
}

async fn read_snapshot(
    client: &Client,
    routes: &Routes,
    command: GroupJoinRequestsQuery,
) -> Option<GroupJoinRequestsOutcome> {
    let GroupJoinRequestsQuery {
        target,
        scope,
        offer,
    } = command;
    if !offer.live() || !connected(client, routes, scope) {
        return None;
    }
    let chat = routes.open_chat_route(&scope, &target.peer, true, target.route)?;
    let (before, own) = fresh_metadata(client, routes, scope, &chat).await?;
    let exact = |metadata: &GroupMetadata, own| {
        authority(routes, scope, target.peer, metadata, own, offer.until_ns) == Some(offer.proof)
    };
    if !offer.live() || !exact(&before, own) || !connected(client, routes, scope) {
        return None;
    }
    let requests = tokio::time::timeout(
        TIMEOUT,
        client.execute(BoundedPending(GetMembershipRequestsIq::new(&chat))),
    )
    .await
    .ok()?
    .ok()?;
    let (after, own) = fresh_metadata(client, routes, scope, &chat).await?;
    if !offer.live() || !exact(&after, own) || !connected(client, routes, scope) {
        return None;
    }
    let Pending::Rows(rows) = requests else {
        return Some(GroupJoinRequestsOutcome::TooMany);
    };
    let until_ns = join_requests_expiry(offer)?;
    let mut seen = HashSet::with_capacity(rows.len());
    let mut peers = Vec::with_capacity(rows.len());
    for row in rows {
        let applicant = direct(&row.jid).filter(|jid| *jid == row.jid)?;
        if is_current_member(client, &before, &applicant)
            || is_current_member(client, &after, &applicant)
        {
            return None;
        }
        let peer = routes.peer(&scope, &applicant.to_string());
        if peer == [0; 32] || !seen.insert(peer) {
            return None;
        }
        peers.push(peer);
    }
    Some(GroupJoinRequestsOutcome::Snapshot { until_ns, peers })
}
