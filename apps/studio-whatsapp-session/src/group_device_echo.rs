//! Live own-device group text, only after an existing explicit Group Details
//! read attests this exact ordinary roster. Never query the SDK's routing cache
//! here: a cache miss can dial and its reduced roster is not a privacy proof.
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use whatsapp_rust::{
    Client, Jid,
    features::GroupMetadata,
    prelude::InboundMessage,
    types::message::{AddressingMode, MessageCategory, MessageSource},
};

use crate::{
    group_details::connected,
    group_voice,
    relations::message_id,
    self_chat::ordinary_text,
    text::{Routes, direct, group_can_post, group_jid},
    wire::{GroupDeviceEcho, Scope, Text},
};

const CAPACITY: usize = 32;
const REVIEW_LIFE: Duration = Duration::from_secs(600);
const FUTURE_MS: i64 = 5_000;

fn now_ms() -> Option<i64> {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

#[derive(Clone, Copy)]
pub(crate) struct Review {
    account: Scope,
    peer: Scope,
    serial: u64,
    voice_generation: u64,
}

struct Proof {
    review: Review,
    authority: Scope,
    after: i64,
    until: Instant,
    voice: Option<group_voice::Roster>,
}

#[derive(Default)]
struct State {
    serial: u64,
    rows: VecDeque<Proof>,
    voice_generation: u64,
}

#[derive(Default)]
pub(crate) struct Book(Mutex<State>);

impl Book {
    // Local read barrier only. Group notifications, dirty aggregates and
    // explicit authority changes must not race a reviewed group send.
    pub(crate) fn observation_stamp(&self) -> Option<(u64, u64)> {
        let state = self.0.lock().ok()?;
        (state.serial < u64::MAX && state.voice_generation < u64::MAX)
            .then_some((state.serial, state.voice_generation))
    }

    pub(crate) fn invalidate(&self, account: Scope, peer: Scope) {
        if let Ok(mut state) = self.0.lock() {
            // The same counter fences any reply already in flight. Change
            // events revoke the exact entry before any lossy UI projection.
            state.serial = state.serial.saturating_add(1);
            state
                .rows
                .retain(|view| view.review.account != account || view.review.peer != peer);
        }
    }

    pub(crate) fn begin(&self, account: Scope, peer: Scope) -> Option<Review> {
        let mut state = self.0.lock().ok()?;
        state
            .rows
            .retain(|view| view.review.account != account || view.review.peer != peer);
        state.serial = state.serial.checked_add(1)?;
        Some(Review {
            account,
            peer,
            serial: state.serial,
            voice_generation: state.voice_generation,
        })
    }

    pub(crate) fn observe(
        &self,
        client: &Client,
        routes: &Routes,
        review: Review,
        chat: &Jid,
        metadata: &GroupMetadata,
        own: usize,
    ) {
        if !connected(client, routes, review.account)
            || routes.peer(&review.account, &chat.to_string()) != review.peer
            || !group_can_post(metadata, chat, None, true)
        {
            return;
        }
        let Some(member) = metadata.participants.get(own).map(|member| &member.jid) else {
            return;
        };
        let Some((author, device)) = own_primary(client, member, Some(metadata.addressing_mode))
            .filter(|(bare, device)| bare == member && device.device != 0)
        else {
            return;
        };
        let (Some(after), Some(until), Ok(mut state)) = (
            now_ms(),
            Instant::now().checked_add(REVIEW_LIFE),
            self.0.lock(),
        ) else {
            return;
        };
        if state.serial != review.serial || state.serial == u64::MAX {
            return;
        }
        if state.rows.len() == CAPACITY {
            let _ = state.rows.pop_front();
        }
        let voice = if review.voice_generation == state.voice_generation
            && state.voice_generation < u64::MAX
        {
            group_voice::Roster::from_review(routes, review.account, chat, metadata)
        } else {
            None
        };
        state.rows.push_back(Proof {
            review,
            authority: authority_key(routes, &review.account, &review.peer, &author, &device),
            after,
            until,
            voice,
        });
    }

    pub(crate) fn allows(
        &self,
        account: Scope,
        peer: Scope,
        echo: GroupDeviceEcho,
        at_ms: i64,
    ) -> bool {
        self.live_serial(account, peer, echo.authority, at_ms)
            .is_some()
    }

    // A scoped or group-wide ambiguity retires only voice authority. Fence
    // any Group Details response which was in flight when it occurred.
    pub(crate) fn withhold_voice(&self, target: Option<(Scope, Scope)>) {
        if let Ok(mut state) = self.0.lock() {
            state.voice_generation = state.voice_generation.saturating_add(1);
            for proof in &mut state.rows {
                if target.is_none_or(|(account, peer)| {
                    proof.review.account == account && proof.review.peer == peer
                }) {
                    proof.voice = None;
                }
            }
        }
    }

    pub(crate) fn voice_stamp(
        &self,
        account: Scope,
        peer: Scope,
        authority: Scope,
        mode: AddressingMode,
        actor: Scope,
        at_ms: i64,
    ) -> Option<(u64, u64)> {
        let now = now_ms()?;
        let state = self.0.lock().ok()?;
        state.rows.iter().find_map(|proof| {
            let voice = proof.voice.as_ref()?;
            (proof.review.account == account
                && proof.review.peer == peer
                && proof.authority == authority
                && voice.mode == mode
                && voice.authors.contains(&actor)
                && group_voice::review_live(voice.until_ns)
                && at_ms > proof.after
                && at_ms <= now.saturating_add(FUTURE_MS)
                && Instant::now() < proof.until)
                .then_some((proof.review.serial, voice.until_ns))
        })
    }

    pub(crate) fn live_serial(
        &self,
        account: Scope,
        peer: Scope,
        authority: Scope,
        at_ms: i64,
    ) -> Option<u64> {
        let now = now_ms()?;
        let state = self.0.lock().ok()?;
        state
            .rows
            .iter()
            .find(|proof| {
                proof.review.account == account
                    && proof.review.peer == peer
                    && proof.authority == authority
                    && at_ms > proof.after
                    && at_ms <= now.saturating_add(FUTURE_MS)
                    && Instant::now() < proof.until
            })
            .map(|proof| proof.review.serial)
    }
}

fn authority_key(
    routes: &Routes,
    account: &Scope,
    peer: &Scope,
    actor: &Jid,
    device: &Jid,
) -> Scope {
    routes.digest(
        b"group-device-local-review/v1",
        &[
            account,
            peer,
            actor.to_string().as_bytes(),
            device.to_string().as_bytes(),
        ],
    )
}

fn authored_key(routes: &Routes, account: &Scope, peer: &Scope, actor: &Jid, id: &str) -> Scope {
    routes.digest(
        b"group-device-authored-stanza/v1",
        &[account, peer, actor.to_string().as_bytes(), id.as_bytes()],
    )
}

fn own_primary(client: &Client, address: &Jid, mode: Option<AddressingMode>) -> Option<(Jid, Jid)> {
    let actor = direct(address)?;
    if address.agent != 0
        || mode.is_some_and(|mode| match mode {
            AddressingMode::Pn => !actor.is_pn(),
            AddressingMode::Lid => !actor.is_lid(),
        })
    {
        return None;
    }
    let snapshot = client.persistence_manager().get_device_snapshot();
    let same = if actor.is_pn() {
        snapshot.pn.as_ref()?
    } else {
        snapshot.lid.as_ref()?
    };
    if same.agent != 0 || direct(same).as_ref() != Some(&actor) {
        return None;
    }
    Some((actor, same.clone()))
}

// Read only the held account's exact primary in the group's namespace.
// In particular, a mention cannot ask the routing cache to resolve an alias.
pub(crate) fn held_member(
    client: &Client,
    routes: &Routes,
    account: &Scope,
    peer: &Scope,
    mode: AddressingMode,
) -> Option<(Jid, Scope)> {
    if !connected(client, routes, *account) {
        return None;
    }
    let snapshot = client.persistence_manager().get_device_snapshot();
    let address = match mode {
        AddressingMode::Pn => snapshot.pn.as_ref()?,
        AddressingMode::Lid => snapshot.lid.as_ref()?,
    };
    let (bare, held) = own_primary(client, address, Some(mode))?;
    if &held != address || held.device == 0 || !connected(client, routes, *account) {
        return None;
    }
    let authority = authority_key(routes, account, peer, &bare, &held);
    Some((bare, authority))
}

fn own_group(client: &Client, source: &MessageSource) -> Option<(Jid, Jid)> {
    if !source.is_from_me
        || !source.is_group
        || source.broadcast_list_owner.is_some()
        || source.recipient.is_some()
        || source.recipient_alt.is_some()
    {
        return None;
    }
    let (actor, device) = own_primary(client, &source.sender, source.addressing_mode)?;
    if source.sender_alt.as_ref().is_some_and(|alt| {
        own_primary(client, alt, None).is_none_or(|(bare, _)| bare.is_pn() == actor.is_pn())
    }) {
        return None;
    }
    Some((actor, device))
}

// The existing authenticated sender-revoke route still handles ordinary
// Studio sends itself. This narrower, different key can only redact a
// previously mirrored row by the exact primary group author.
pub(crate) fn revoke_target(
    client: &Client,
    routes: &Routes,
    account: &Scope,
    peer: &Scope,
    incoming: &InboundMessage,
    id: &str,
) -> Option<(Scope, bool)> {
    if incoming.info.bot_info.is_some()
        || incoming.info.device_sent_meta.is_some()
        || incoming.info.peer_recipient_pn.is_some()
    {
        return None;
    }
    let (actor, device) = own_group(client, &incoming.info.source)?;
    let echo = GroupDeviceEcho {
        authority: authority_key(routes, account, peer, &actor, &device),
        authored_key: authored_key(routes, account, peer, &actor, id),
    };
    let may_hold = !incoming.info.is_offline
        && routes
            .group_echo
            .allows(*account, *peer, echo, incoming.info.timestamp.as_millis());
    Some((echo.authored_key, may_hold))
}

impl Routes {
    pub(crate) fn project_group_device_echo(
        &self,
        client: &Client,
        account: &Scope,
        incoming: &InboundMessage,
    ) -> Option<Text> {
        let info = &incoming.info;
        if info.is_offline
            || info.bot_info.is_some()
            || info.device_sent_meta.is_some()
            || info.peer_recipient_pn.is_some()
            || !matches!(info.category, MessageCategory::Empty)
            || info.meta_info.as_ref().is_some_and(|meta| {
                meta.is_group_status
                    || meta.scheduled.is_some()
                    || meta.session_scope.is_some()
                    || meta.thread_message_id.is_some()
                    || meta.target_id.is_some()
                    || meta.target_chat.is_some()
                    || meta.target_sender.is_some()
            })
        {
            return None;
        }
        let (actor, receiver) = own_group(client, &info.source)?;
        // Pinned group decryption keys by the original group and participant
        // device, not by a looked-up LID/PN recipient. Our own companion's
        // reflection cannot create a row.
        if receiver.device == 0 || info.source.sender.device == receiver.device {
            return None;
        }
        let group = group_jid(&info.source.chat)?;
        let peer = self.peer(account, &group.to_string());
        let id = info.id.as_str();
        let at_ms = info.timestamp.as_millis();
        if !message_id(id) || at_ms <= 0 || !connected(client, self, *account) {
            return None;
        }
        let echo = GroupDeviceEcho {
            authority: authority_key(self, account, &peer, &actor, &receiver),
            authored_key: authored_key(self, account, &peer, &actor, id),
        };
        if !self.group_echo.allows(*account, peer, echo, at_ms) {
            return None;
        }
        let body = ordinary_text(&incoming.message)?;
        Some(Text {
            peer,
            event: self.receipt_key(account, &peer, id),
            route: Vec::new(),
            label: String::new(),
            group_author: None,
            mentioned_you: false,
            attachment: None,
            poll: None,
            location: None,
            link_preview: None,
            reference: None,
            direct_echo: None,
            group_echo: Some(echo),
            at_ms,
            body: body.to_owned(),
        })
    }
}
