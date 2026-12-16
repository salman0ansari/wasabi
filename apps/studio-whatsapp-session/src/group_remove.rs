//! One explicitly reviewed ordinary group member. The SDK's exact roster
//! address and any typed companion address stay inside this worker.
use std::{collections::HashSet, sync::Arc, time::Duration};

use tokio::sync::watch;

use whatsapp_rust::{
    Jid,
    features::{GroupMetadata, GroupParticipant},
    prelude::Client,
};

use crate::{
    group_details::{connected, current, role},
    protocol_store::WorkerStore,
    relations::local,
    text::{Routes, direct, display_name},
    wire::{
        GroupRemoveOutcome, GroupRemoveRequest, MAX_GROUP_ROSTER, RosterRole, Scope,
        removal_review_live,
    },
};

struct Member {
    address: Jid,
    phone: Option<Jid>,
    lid: Option<Jid>,
    eligible: bool,
}

fn bare(jid: &Jid) -> Option<Jid> {
    direct(jid).filter(|plain| plain == jid)
}

fn identity(row: &GroupParticipant) -> Option<Member> {
    let address = bare(&row.jid)?;
    // Use only aliases actually returned on the same row. A contradictory
    // phone/LID field never licenses routing to another member.
    let mut phone = match &row.phone_number {
        Some(jid) => Some(bare(jid).filter(Jid::is_pn)?),
        None => None,
    };
    let mut lid = match &row.lid {
        Some(jid) => Some(bare(jid).filter(Jid::is_lid)?),
        None => None,
    };
    let primary = if address.is_pn() {
        &mut phone
    } else {
        &mut lid
    };
    if primary.as_ref().is_some_and(|known| known != &address) {
        return None;
    }
    *primary = Some(address.clone());
    Some(Member {
        address,
        phone,
        lid,
        eligible: false,
    })
}

pub(crate) struct RosterProof {
    scope: Scope,
    peer: Scope,
    created: u64,
    revision: Scope,
    members: Vec<Member>,
}

fn version(value: &str) -> Option<&str> {
    ((1..=128).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic()))
        .then_some(value)
}

impl RosterProof {
    pub(crate) fn new(
        client: &Client,
        routes: &Routes,
        scope: Scope,
        peer: Scope,
        meta: &GroupMetadata,
        own: usize,
    ) -> Option<Self> {
        let own_role = role(meta.participants.get(own)?);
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
            || !(2..=MAX_GROUP_ROSTER).contains(&meta.participants.len())
            || meta
                .participant_count
                .is_some_and(|total| total as usize != meta.participants.len())
        {
            return None;
        }
        let subject = display_name(meta.subject.as_deref()?);
        if subject.is_empty() {
            return None;
        }
        let created = meta.creation_time.filter(|time| *time > 0)?;
        // Without a participant generation, a leave/rejoin can look like
        // the exact old roster. No controls for ambiguous snapshots.
        let members_version = version(meta.participant_version_id.as_deref()?)?;
        let admin_version = match meta.admin_version_id.as_deref() {
            Some(raw) => version(raw)?,
            None => "",
        };
        let creators: Vec<_> = meta
            .creator
            .iter()
            .chain(meta.creator_pn.iter())
            .filter_map(direct)
            .collect();
        let mut unique = HashSet::new();
        let mut members = Vec::with_capacity(meta.participants.len());
        for (index, row) in meta.participants.iter().enumerate() {
            let mut member = identity(row)?;
            let identities = || member.phone.iter().chain(member.lid.iter());
            if identities().any(|jid| !unique.insert(jid.clone()))
                || (index == own) != identities().any(|jid| local(client, jid))
            {
                return None;
            }
            member.eligible = index != own
                && role(row) == RosterRole::Member
                && member.phone.is_some()
                && !identities().any(|jid| creators.contains(jid));
            members.push(member);
        }
        let mut canonical_roster: Vec<_> = members
            .iter()
            .zip(&meta.participants)
            .map(|(member, row)| (member.address.to_string(), role(row) as u8))
            .collect();
        canonical_roster.sort_unstable();
        let mut roster_bytes = Vec::with_capacity(canonical_roster.len() * 37);
        for (address, role) in canonical_roster {
            roster_bytes.extend_from_slice(address.as_bytes());
            roster_bytes.extend_from_slice(&[0, role]);
        }
        let revision = routes.digest(
            b"reviewed-ordinary-group-membership/v1",
            &[
                &scope,
                &peer,
                &created.to_be_bytes(),
                subject.as_bytes(),
                &meta.subject_time.unwrap_or(0).to_be_bytes(),
                members_version.as_bytes(),
                admin_version.as_bytes(),
                members.get(own)?.address.to_string().as_bytes(),
                &[own_role as u8],
                &roster_bytes,
            ],
        );
        Some(Self {
            scope,
            peer,
            created,
            revision,
            members,
        })
    }

    pub(crate) fn contact_peer(&self, routes: &Routes, index: usize) -> Option<Scope> {
        let phone = self.members.get(index)?.phone.as_ref()?;
        Some(routes.peer(&self.scope, &phone.to_string()))
    }

    pub(crate) fn offer(
        &self,
        routes: &Routes,
        store: &WorkerStore,
        index: usize,
        until_ns: u64,
    ) -> Option<Scope> {
        let member = self.members.get(index)?;
        let contact = self.contact_peer(routes, index)?;
        let proof = self.proof(routes, member, contact, until_ns)?;
        let intent = self.intent(routes, contact);
        matches!(store.group_removal_attempted(intent), Ok(false)).then_some(proof)
    }

    fn proof(
        &self,
        routes: &Routes,
        member: &Member,
        contact: Scope,
        until_ns: u64,
    ) -> Option<Scope> {
        member.eligible.then(|| {
            routes.digest(
                b"reviewed-group-member-removal/v1",
                &[
                    &self.revision,
                    &contact,
                    member.address.to_string().as_bytes(),
                    &until_ns.to_be_bytes(),
                ],
            )
        })
    }

    fn intent(&self, routes: &Routes, contact: Scope) -> Scope {
        // Stable across fresh reviews, role/title changes and reconnection.
        // A newer roster must not make an uncertain removal replayable.
        routes.digest(
            b"single-group-member-removal/v1",
            &[
                &self.scope,
                &self.peer,
                &self.created.to_be_bytes(),
                &contact,
            ],
        )
    }
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    scope: Scope,
    request: GroupRemoveRequest,
    store: Arc<WorkerStore>,
    contacts_gap: watch::Receiver<bool>,
) -> GroupRemoveOutcome {
    use GroupRemoveOutcome as Outcome;
    if *contacts_gap.borrow()
        || !removal_review_live(request.until_ns)
        || !connected(&client, &routes, scope)
    {
        return Outcome::NotStarted;
    }
    let Some(phone) = routes.open_chat_route(&scope, &request.member, false, request.member_route)
    else {
        return Outcome::NotStarted;
    };
    if !phone.is_pn() || bare(&phone).is_none() || local(&client, &phone) {
        return Outcome::NotStarted;
    }
    let peer = request.target.peer;
    // The one explicit confirmation authorizes this live pre-write read. The
    // pin's Remove has no server-side roster CAS; the server is final authority.
    let Some((chat, meta, own)) =
        current(&client, &routes, scope, peer, request.target.route).await
    else {
        return Outcome::NotStarted;
    };
    let Some(roster) = RosterProof::new(&client, &routes, scope, peer, &meta, own) else {
        return Outcome::NotStarted;
    };
    let Some(member) = roster
        .members
        .iter()
        .find(|row| row.phone.as_ref() == Some(&phone))
    else {
        return Outcome::NotStarted;
    };
    if roster.proof(&routes, member, request.member, request.until_ns) != Some(request.proof)
        || !removal_review_live(request.until_ns)
    {
        return Outcome::NotStarted;
    }
    let intent = roster.intent(&routes, request.member);
    match store.group_removal_attempted(intent) {
        Ok(false) => (),
        Ok(true) => return Outcome::PreviouslyAttempted,
        Err(_) => return Outcome::NotStarted,
    }
    if *contacts_gap.borrow()
        || !connected(&client, &routes, scope)
        || store
            .reserve_group_removal(scope, intent, request.proof)
            .is_err()
        || !removal_review_live(request.until_ns)
        || *contacts_gap.borrow()
        || !connected(&client, &routes, scope)
    {
        return Outcome::NotStarted;
    }
    let groups = client.groups();
    let Ok(Ok(results)) = tokio::time::timeout(
        Duration::from_secs(12),
        groups.remove_participants(chat, std::slice::from_ref(&member.address)),
    )
    .await
    else {
        return Outcome::Unknown;
    };
    let [item] = results.as_slice() else {
        return Outcome::Unknown;
    };
    // One exactly correlated typed row only. No alias or partial response
    // guesses, optimistic roster change, fallback, or local history mutation.
    if !connected(&client, &routes, scope)
        || item.jid != member.address
        || item.phone_number.as_ref().is_some_and(|pn| pn != &phone)
        || item.add_request.is_some()
    {
        return Outcome::Unknown;
    }
    if item.is_ok() {
        Outcome::Removed
    } else {
        Outcome::Rejected
    }
}
