//! One explicitly reviewed ordinary group membership change. Exact roster
//! addresses, typed aliases and invite tokens stay inside this worker.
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
        GroupMemberChange, GroupMemberOutcome, GroupMemberRequest, MAX_GROUP_ROSTER, RosterRole,
        Scope, member_review_live,
    },
};

struct Member {
    address: Jid,
    phone: Option<Jid>,
    lid: Option<Jid>,
    role: RosterRole,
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
        role: role(row),
        eligible: false,
    })
}

pub(crate) struct RosterProof {
    scope: Scope,
    peer: Scope,
    created: u64,
    revision: Scope,
    roles_reviewable: bool,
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
            || !(1..=MAX_GROUP_ROSTER).contains(&meta.participants.len())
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
            if index == own {
                // The primary row was already matched to the logged-in
                // account. Use only its locally authenticated own PN.
                let own_phone = direct(&client.pn()?).filter(Jid::is_pn)?;
                if member
                    .phone
                    .as_ref()
                    .is_some_and(|phone| phone != &own_phone)
                {
                    return None;
                }
                member.phone = Some(own_phone);
            }
            let identities = || member.phone.iter().chain(member.lid.iter());
            if identities().any(|jid| !unique.insert(jid.clone()))
                || (index == own) != identities().any(|jid| local(client, jid))
            {
                return None;
            }
            member.eligible = index != own
                && member.phone.is_some()
                && !identities().any(|jid| creators.contains(jid));
            members.push(member);
        }
        // Role changes require an explicit admin generation and a complete
        // creator identity on one live row. Previously supported add/remove
        // keep their original roster constraints.
        let creator_bound = !creators.is_empty()
            && members
                .iter()
                .filter(|member| {
                    creators.iter().all(|id| {
                        member.phone.as_ref() == Some(id) || member.lid.as_ref() == Some(id)
                    })
                })
                .count()
                == 1;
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
            roles_reviewable: creator_bound && !admin_version.is_empty(),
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
        let intent = self.intent(routes, contact, GroupMemberChange::Remove);
        matches!(store.group_removal_attempted(intent), Ok(false)).then_some(proof)
    }

    fn proof(
        &self,
        routes: &Routes,
        member: &Member,
        contact: Scope,
        until_ns: u64,
    ) -> Option<Scope> {
        (member.eligible && member.role == RosterRole::Member).then(|| {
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

    pub(crate) fn role_offer(
        &self,
        routes: &Routes,
        store: &WorkerStore,
        index: usize,
        until_ns: u64,
    ) -> Option<Scope> {
        let member = self.members.get(index)?;
        let contact = self.contact_peer(routes, index)?;
        let change = GroupMemberChange::for_role(member.role)?;
        let proof = self.role_proof(routes, member, contact, change, until_ns)?;
        let key = self.intent(routes, contact, change);
        matches!(store.group_role_pending(key), Ok(false)).then_some(proof)
    }

    fn role_proof(
        &self,
        routes: &Routes,
        member: &Member,
        contact: Scope,
        change: GroupMemberChange,
        until_ns: u64,
    ) -> Option<Scope> {
        (self.roles_reviewable
            && member.eligible
            && GroupMemberChange::for_role(member.role) == Some(change))
        .then(|| {
            routes.digest(
                b"reviewed-group-member-role/v1",
                &[
                    &self.revision,
                    &contact,
                    member.address.to_string().as_bytes(),
                    &[change as u8],
                    &until_ns.to_be_bytes(),
                ],
            )
        })
    }

    pub(crate) fn add_offer(&self, routes: &Routes, until_ns: u64) -> Option<Scope> {
        // Absence is only actionable if every roster row has a proven PN.
        // No LID discovery or cross-group cache alias is consulted.
        let mut numbers: Vec<_> = self
            .members
            .iter()
            .map(|member| member.phone.as_ref().map(ToString::to_string))
            .collect::<Option<_>>()?;
        numbers.sort_unstable();
        let aliases = numbers.join("\n");
        Some(routes.digest(
            b"reviewed-group-member-add/v1",
            &[&self.revision, aliases.as_bytes(), &until_ns.to_be_bytes()],
        ))
    }

    fn intent(&self, routes: &Routes, contact: Scope, change: GroupMemberChange) -> Scope {
        // Stable across fresh reviews, role/title changes and reconnection.
        // A newer roster must not make an uncertain removal replayable.
        let domain: &[u8] = match change {
            GroupMemberChange::Remove => b"single-group-member-removal/v1",
            GroupMemberChange::Add => b"single-group-member-add/v1",
            // One pending fence also blocks the inverse command if the
            // outcome is lost. It does not expire with a new review.
            GroupMemberChange::Promote | GroupMemberChange::Demote => {
                b"single-group-member-role-in-flight/v1"
            }
        };
        routes.digest(
            domain,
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
    request: GroupMemberRequest,
    store: Arc<WorkerStore>,
    contacts_gap: watch::Receiver<bool>,
) -> GroupMemberOutcome {
    use GroupMemberOutcome as Outcome;
    if *contacts_gap.borrow()
        || !member_review_live(request.until_ns)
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
    // The one explicit confirmation authorizes this live pre-write read.
    // The SDK membership actions have no server-side roster CAS; the server
    // remains the final authority.
    let Some((chat, meta, own)) =
        current(&client, &routes, scope, peer, request.target.route).await
    else {
        return Outcome::NotStarted;
    };
    let Some(roster) = RosterProof::new(&client, &routes, scope, peer, &meta, own) else {
        return Outcome::NotStarted;
    };
    let found = roster
        .members
        .iter()
        .find(|row| row.phone.as_ref() == Some(&phone));
    let (address, fresh_proof) = match request.change {
        GroupMemberChange::Promote | GroupMemberChange::Demote => {
            let Some(member) = found else {
                return Outcome::NotStarted;
            };
            (
                &member.address,
                roster.role_proof(
                    &routes,
                    member,
                    request.member,
                    request.change,
                    request.until_ns,
                ),
            )
        }
        GroupMemberChange::Remove => {
            let Some(member) = found else {
                return Outcome::NotStarted;
            };
            (
                &member.address,
                roster.proof(&routes, member, request.member, request.until_ns),
            )
        }
        GroupMemberChange::Add => {
            let proof = roster.add_offer(&routes, request.until_ns);
            if proof == Some(request.proof)
                && found.is_some()
                && member_review_live(request.until_ns)
            {
                return Outcome::AlreadyPresent;
            }
            (&phone, proof)
        }
    };
    if fresh_proof != Some(request.proof) || !member_review_live(request.until_ns) {
        return Outcome::NotStarted;
    }
    let intent = roster.intent(&routes, request.member, request.change);
    let attempted = match request.change {
        GroupMemberChange::Remove => store.group_removal_attempted(intent),
        GroupMemberChange::Add => store.group_add_attempted(intent),
        GroupMemberChange::Promote | GroupMemberChange::Demote => store.group_role_pending(intent),
    };
    match attempted {
        Ok(false) => (),
        Ok(true) => return Outcome::PreviouslyAttempted,
        Err(_) => return Outcome::NotStarted,
    }
    if *contacts_gap.borrow() || !connected(&client, &routes, scope) {
        return Outcome::NotStarted;
    }
    let reserved = match request.change {
        GroupMemberChange::Remove => store
            .reserve_group_removal(scope, intent, request.proof)
            .map(|()| None),
        GroupMemberChange::Add => store
            .reserve_group_add(scope, intent, request.proof)
            .map(|()| None),
        GroupMemberChange::Promote | GroupMemberChange::Demote => store
            .reserve_group_role(scope, intent, request.change, request.proof)
            .map(Some),
    };
    let Ok(role_fence) = reserved else {
        return Outcome::NotStarted;
    };
    if !member_review_live(request.until_ns)
        || *contacts_gap.borrow()
        || !connected(&client, &routes, scope)
    {
        if let Some(fence) = role_fence {
            let _ = fence.release(); // definitely didn't call the SDK
        }
        return Outcome::NotStarted;
    }
    let groups = client.groups();
    let result = tokio::time::timeout(Duration::from_secs(12), async {
        let exact = std::slice::from_ref(address);
        match request.change {
            GroupMemberChange::Remove => groups.remove_participants(chat, exact).await,
            GroupMemberChange::Promote => groups.promote_participants(chat, exact).await,
            GroupMemberChange::Demote => groups.demote_participants(chat, exact).await,
            // This pin's normal Add uses only cached privacy information and
            // makes one typed request. Never call its invite or history APIs.
            GroupMemberChange::Add => groups.add_participants(chat, exact).await,
        }
    })
    .await;
    let Ok(Ok(results)) = result else {
        return Outcome::Unknown;
    };
    let [item] = results.as_slice() else {
        return Outcome::Unknown;
    };
    if !connected(&client, &routes, scope)
        || item.phone_number.as_ref().is_some_and(|pn| pn != &phone)
    {
        return Outcome::Unknown;
    }
    match request.change {
        GroupMemberChange::Promote | GroupMemberChange::Demote => {
            let Some(fence) = role_fence else {
                return Outcome::Unknown;
            };
            if &item.jid != address || item.add_request.is_some() {
                return Outcome::Unknown;
            }
            if item.is_ok() {
                let expected = if request.change == GroupMemberChange::Promote {
                    "admin"
                } else {
                    "member"
                };
                if item.status.as_deref().is_some_and(|role| role != expected) {
                    return Outcome::Unknown;
                }
                let _ = fence.release();
                // Positive acknowledgement for the exact row, not a roster.
                Outcome::RoleAcknowledged
            } else if matches!(item.error.as_deref(), Some("403" | "404")) {
                let _ = fence.release();
                Outcome::Rejected
            } else {
                Outcome::Unknown
            }
        }
        GroupMemberChange::Remove => {
            if &item.jid != address || item.add_request.is_some() {
                Outcome::Unknown
            } else if item.is_ok() {
                Outcome::Removed
            } else {
                Outcome::Rejected
            }
        }
        GroupMemberChange::Add => {
            // An LID result speaks for this exact PN only if this same
            // typed result explicitly supplies the reviewed PN. A code or
            // an unmatched participant row doesn't identify the target.
            let exact = item.jid == phone
                || (item.phone_number.as_ref() == Some(&phone)
                    && bare(&item.jid).is_some_and(|jid| jid.is_lid() && !local(&client, &jid)));
            if !exact {
                return Outcome::Unknown;
            }
            match (item.error.as_deref(), item.add_request.is_some()) {
                (None, false) => Outcome::Added,
                (Some("403"), true) => Outcome::InviteRequired,
                (Some(_), false) => Outcome::Rejected,
                _ => Outcome::Unknown,
            }
        }
    }
}
