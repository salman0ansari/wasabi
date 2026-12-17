//! One explicitly started Linux companion session. Workspace commits cross
//! its private pipe; the worker cannot open the Studio database.
#![forbid(unsafe_code)]

mod about;
mod activity;
mod blocked_contacts;
mod call_observations;
mod chat_settings;
mod contact_about;
mod contact_block;
mod contact_card;
mod contacts;
mod content_share;
mod delete_for_me;
mod device_echo;
mod device_inventory;
mod device_removal;
mod direct_timer;
mod group_add_mode;
mod group_create;
mod group_details;
mod group_device_echo;
mod group_editing;
mod group_join_requests;
mod group_leave;
mod group_member;
mod group_mentions;
mod group_name;
mod group_receipts;
mod group_voice;
mod groups;
mod inbox_settings;
mod lifecycle;
mod link_end;
mod link_preview;
mod media;
mod message_action_send;
mod message_star;
mod own_display_name;
mod own_forward;
mod own_send;
mod phone_lookup;
mod pin_observations;
mod poll_vote;
mod polls;
#[path = "../../studio/src/whatsapp_link/protocol_store.rs"]
mod protocol_store;
mod read_privacy;
mod read_receipt;
mod receipts;
mod relations;
mod self_chat;
mod shared_wallpaper;
mod stars;
mod text;
mod unlink;
#[path = "../../studio/src/whatsapp_link/wire.rs"]
mod wire;

use qrcode::{Color, QrCode};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use std::{
    io::{self, BufReader, BufWriter, IsTerminal},
    process::ExitCode,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU8, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, watch};
use whatsapp_rust::{
    ConnectAdmission, Jid,
    bot::{Bot, BotRunOutcome},
    features::PresencePolicy,
    pair_code::{PairCodeOptions, PairCodeRejection},
    prelude::{Client, Event, EventHandler, EventInterest, EventKind},
    store::{SqliteDatabase, SqliteDatabaseConfig},
};

use protocol_store::WorkerStore;
use wire::{Control, Frame, LinkIntent, LinkMode, OwnPhone, PhoneCode, PhonePairEnd, Start};

const DATABASE_URI: &str = "file:protocol.sqlite3?mode=rw";
const LINK_TIMEOUT: Duration = Duration::from_secs(180);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(4);
const TERMINAL_OBSERVATION_LIMIT: Duration = Duration::from_secs(2);
const PAIR_READY: u8 = 1;
const PAIR_ACTIVE: u8 = 2;
const APPROVED: u8 = 3;
const REAUTH: u8 = 4;
const RESUME_READY: u8 = 5;
const RESUME: u8 = 6;
const LINKED: u8 = 7;

struct PollSubmission {
    sequence: u64,
    peer: wire::Scope,
    group: bool,
    task: tokio::task::JoinHandle<wire::SendOutcome>,
}

struct DialGate(AtomicU8, AtomicBool);

impl DialGate {
    fn new(mode: LinkMode) -> Self {
        let next = match mode {
            LinkMode::Qr | LinkMode::Phone => PAIR_READY,
            LinkMode::Reconnect => RESUME_READY,
        };
        Self(AtomicU8::new(next), AtomicBool::new(false))
    }

    fn advance(&self, from: u8, to: u8) -> bool {
        self.0.compare_exchange(from, to, SeqCst, SeqCst).is_ok()
    }
}

impl ConnectAdmission for DialGate {
    fn delay(&self) -> Duration {
        let allowed = match self.0.load(SeqCst) {
            PAIR_READY => self.advance(PAIR_READY, PAIR_ACTIVE),
            APPROVED => self.advance(APPROVED, REAUTH),
            RESUME_READY => self.advance(RESUME_READY, RESUME),
            _ => false,
        };
        self.1.store(allowed, SeqCst);
        self.recheck()
    }

    fn recheck(&self) -> Duration {
        if self.1.load(SeqCst) {
            Duration::ZERO
        } else {
            // This doesn't make a new reservation. Only the exact
            // PairSuccess transition may authorize the standard 515 handoff.
            LINK_TIMEOUT
        }
    }
}

#[derive(Clone)]
enum Update {
    Starting,
    Authenticating,
    Qr {
        side: u16,
        deadline: Instant,
        pixels: Vec<u8>,
    },
    PhoneCode(PhoneCode),
    PhonePairEnded(PhonePairEnd),
    Linked,
    ReconnectRefused,
    Failed,
}

impl Update {
    fn frame(&self) -> Option<Frame> {
        match self {
            Self::Starting => None,
            Self::Authenticating => Some(Frame::Authenticating),
            Self::Linked => None, // Emitted only after the saved identity check.
            Self::ReconnectRefused => Some(Frame::ReconnectRefused),
            Self::PhoneCode(code) => code.remaining().map(|_| Frame::PhoneCode(code.clone())),
            Self::PhonePairEnded(end) => Some(Frame::PhonePairEnded(*end)),
            Self::Qr {
                side,
                deadline,
                pixels,
            } => {
                let left = deadline.checked_duration_since(Instant::now())?;
                let valid_ms =
                    u32::try_from(left.as_millis().min(u128::from(wire::MAX_QR_MS))).ok()?;
                (valid_ms > 0).then(|| Frame::Qr {
                    side: *side,
                    valid_ms,
                    pixels: pixels.clone(),
                })
            }
            Self::Failed => Some(Frame::Failed),
        }
    }
}

#[derive(Clone, Copy)]
struct Ending {
    hint: Option<wire::LinkEnd>,
    resuming: bool,
}

fn terminal_frame(
    update: &Update,
    linked: bool,
    ending: Option<Ending>,
    outcome: Option<&BotRunOutcome>,
) -> Option<Frame> {
    if let Update::PhonePairEnded(end) = update {
        return Some(Frame::PhonePairEnded(*end));
    }
    if let Some(end) = link_end::observed(outcome, ending.and_then(|ending| ending.hint)) {
        return Some(Frame::LinkEnded(end));
    }
    if linked {
        // Without exact evidence, the already connected session simply ended.
        return None;
    }
    Some(
        if matches!(update, Update::ReconnectRefused)
            || ending.is_some_and(|ending| ending.resuming)
        {
            Frame::ReconnectRefused
        } else {
            Frame::Failed
        },
    )
}

struct PhonePair {
    verifier: hmac::Key,
    expected: hmac::Tag,
    until_ns: u64,
}

impl PhonePair {
    fn new(number: &OwnPhone) -> io::Result<Self> {
        let until_ns = wire::boot_ns()
            .and_then(|now| now.checked_add(u64::try_from(LINK_TIMEOUT.as_nanos()).ok()?))
            .ok_or_else(|| io::Error::other("phone link clock unavailable"))?;
        let mut key = [0; 32];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| io::Error::other("phone link verifier unavailable"))?;
        let verifier = hmac::Key::new(hmac::HMAC_SHA256, &key);
        let expected = hmac::sign(&verifier, number.digits().as_bytes());
        Ok(Self {
            verifier,
            expected,
            until_ns,
        })
    }

    fn matches(&self, jid: &Jid) -> bool {
        text::direct(jid).is_some_and(|pn| {
            pn.is_pn()
                && hmac::verify(
                    &self.verifier,
                    pn.user.as_str().as_bytes(),
                    self.expected.as_ref(),
                )
                .is_ok()
        })
    }
}

struct Lifecycle {
    gate: Arc<DialGate>,
    client: Weak<Client>,
    updates: watch::Sender<Update>,
    ending: watch::Sender<Option<Ending>>,
    phone: Option<Arc<PhonePair>>,
}

impl Lifecycle {
    fn finish_connection(&self, client: &Client, hint: Option<wire::LinkEnd>) {
        let Ok(stage) = self.gate.0.fetch_update(SeqCst, SeqCst, |stage| {
            matches!(stage, PAIR_ACTIVE | APPROVED | REAUTH | RESUME | LINKED).then_some(0)
        }) else {
            return;
        };
        // No new action or dial once the current socket reaches a terminal
        // transition. Keep any strong typed result until BotHandle has exited.
        self.gate.1.store(false, SeqCst);
        client.set_auto_reconnect(false);
        self.ending.send_replace(Some(Ending {
            hint,
            resuming: stage == RESUME,
        }));
    }

    fn finish_phone(&self, client: &Client, end: PhonePairEnd) {
        if self.gate.advance(PAIR_ACTIVE, 0) {
            self.gate.1.store(false, SeqCst);
            client.set_auto_reconnect(false);
            self.updates.send_replace(Update::PhonePairEnded(end));
        }
    }
}

impl EventHandler for Lifecycle {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[
            EventKind::PairSuccess,
            EventKind::PairError,
            EventKind::PairingCode,
            EventKind::PairingCodeError,
            EventKind::PairingCodeRefresh,
            EventKind::Connected,
            EventKind::LoggedOut,
            EventKind::StreamReplaced,
            EventKind::TemporaryBan,
            EventKind::ClientOutdated,
            EventKind::ConnectFailure,
            EventKind::StreamError,
            EventKind::Disconnected,
        ])
    }

    fn handle_event(&self, event: Arc<Event>) {
        let Some(client) = self.client.upgrade() else {
            return;
        };
        match &*event {
            Event::PairSuccess(success) if self.gate.0.load(SeqCst) == PAIR_ACTIVE => {
                if self
                    .phone
                    .as_ref()
                    .is_some_and(|phone| !phone.matches(&success.id))
                {
                    self.finish_phone(&client, PhonePairEnd::AccountMismatch);
                } else if self.gate.advance(PAIR_ACTIVE, APPROVED) {
                    self.updates.send_replace(Update::Authenticating);
                }
            }
            Event::PairingCode(event) => {
                let Some(phone) = &self.phone else {
                    return;
                };
                let Some(code) = PhoneCode::issued(&event.code, event.timeout, phone.until_ns)
                else {
                    self.finish_phone(&client, PhonePairEnd::Unavailable);
                    return;
                };
                self.updates.send_if_modified(|slot| {
                    if self.gate.0.load(SeqCst) == PAIR_ACTIVE && matches!(slot, Update::Starting) {
                        *slot = Update::PhoneCode(code);
                        true
                    } else {
                        false
                    }
                });
            }
            Event::PairingCodeError(error) if self.phone.is_some() => {
                // Forward only the typed cooldown, never the SDK's error text.
                let end = if let Some(backoff) = error.backoff {
                    let seconds = backoff
                        .as_secs()
                        .saturating_add(if backoff.subsec_nanos() == 0 { 0 } else { 1 });
                    PhonePairEnd::BackOff(seconds.max(1))
                } else if error.rejection.is_some_and(PairCodeRejection::is_throttled) {
                    PhonePairEnd::BackOff(LINK_TIMEOUT.as_secs())
                } else {
                    PhonePairEnd::Unavailable
                };
                self.finish_phone(&client, end);
            }
            Event::PairingCodeRefresh(_) if self.phone.is_some() => {
                // The server or SDK retired this code. Never regenerate from an event.
                self.finish_phone(&client, PhonePairEnd::Expired);
            }
            Event::Connected(_) if client.is_logged_in() && client.is_socket_connected() => {
                if self.gate.advance(REAUTH, LINKED)
                    || self.gate.advance(RESUME, LINKED)
                    || self.gate.advance(APPROVED, LINKED)
                {
                    client.set_auto_reconnect(false);
                    self.updates.send_replace(Update::Linked);
                }
            }
            Event::LoggedOut(event) => {
                // On an active stream this event conflates device removal,
                // unauthorized access and unknown conflicts. Await the SDK
                // run verdict instead of parsing its private raw stanza.
                let hint = if event.on_connect {
                    link_end::connect_failure(event.reason)
                } else {
                    None
                };
                self.finish_connection(&client, hint);
            }
            Event::TemporaryBan(event) => {
                self.finish_connection(&client, Some(wire::LinkEnd::temporary(event.expire)));
            }
            Event::StreamReplaced(_) => {
                self.finish_connection(&client, Some(wire::LinkEnd::SessionReplaced));
            }
            Event::ClientOutdated(_) => {
                self.finish_connection(&client, Some(wire::LinkEnd::ClientOutdated));
            }
            Event::ConnectFailure(event) => {
                if let Some(end) = link_end::connect_failure(event.reason) {
                    self.finish_connection(&client, Some(end));
                }
            }
            Event::StreamError(event) if event.code == "429" => {
                // The pin exposes the exact rate-limit signal, but not a
                // provider retry deadline. Its own penalty isn't a timer.
                self.finish_connection(&client, Some(wire::LinkEnd::RateLimited));
            }
            Event::Disconnected(event) => {
                if let Some(end) = link_end::transport(&event.reason) {
                    self.finish_connection(&client, Some(end));
                }
            }
            Event::PairError(_) => {
                let stage = self.gate.0.swap(0, SeqCst);
                if stage == 0 {
                    return; // Preserve the already accepted terminal outcome.
                }
                let second = stage == RESUME;
                self.gate.1.store(false, SeqCst);
                client.set_auto_reconnect(false);
                self.updates.send_replace(if second {
                    Update::ReconnectRefused
                } else {
                    Update::Failed
                });
            }
            _ => {}
        }
    }
}

fn qr(payload: &str, timeout: Duration) -> Option<Update> {
    if !(1..=4096).contains(&payload.len()) {
        return None;
    }
    let code = QrCode::new(payload.as_bytes()).ok()?;
    let side = u16::try_from(code.width()).ok()?;
    if !(21..=177).contains(&side) || timeout.is_zero() {
        return None;
    }
    let deadline = Instant::now()
        .checked_add(timeout.min(Duration::from_millis(u64::from(wire::MAX_QR_MS))))?;
    let pixels = code
        .to_colors()
        .iter()
        .map(|color| u8::from(*color == Color::Dark))
        .collect();
    Some(Update::Qr {
        side,
        deadline,
        pixels,
    })
}

#[derive(Clone)]
struct SelectedStore {
    database: SqliteDatabase,
    id: i32,
}

async fn saved_link(
    store: &SelectedStore,
    client: &Client,
    phone: Option<&PhonePair>,
) -> Result<Option<Jid>, Box<dyn std::error::Error>> {
    let devices = store.database.list_devices().await?;
    let own = client.pn().and_then(|jid| text::direct(&jid));
    let [saved] = devices.as_slice() else {
        return Ok(None);
    };
    if saved.id != store.id
        || !saved.linked
        || own.is_none()
        || saved.pn.as_ref().and_then(text::direct) != own
        || !phone.is_none_or(|expected| own.as_ref().is_some_and(|pn| expected.matches(pn)))
    {
        return Ok(None);
    }
    Ok(saved.pn.clone())
}

async fn run(
    held: &WorkerStore,
    intent: LinkIntent,
    mut closed: oneshot::Receiver<()>,
    mut controls: mpsc::Receiver<Control>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mode = intent.mode();
    let number = match intent {
        LinkIntent::PairPhone(number) => Some(number),
        _ => None,
    };
    // The remaining connection keeps an ephemeral match proof, not another
    // copy of the reviewed number after handing it to the SDK.
    let phone = number
        .as_ref()
        .map(PhonePair::new)
        .transpose()?
        .map(Arc::new);
    let gate = Arc::new(DialGate::new(mode));
    let (updates, mut events) = watch::channel(Update::Starting);
    let (terminal_update, mut endings) = watch::channel(None);
    let key = held.text_key(|bytes| {
        SystemRandom::new()
            .fill(bytes)
            .map_err(|_| io::Error::other("routing key unavailable"))
    })?;
    let routes = Arc::new(text::Routes::new(key)?);
    let mut account_scope = None;
    let (batches, mut intake) = mpsc::channel(1);
    let hook = text::Intake::new(routes.clone(), batches);
    let building = async {
        held.verify_cwd()?;
        let config = SqliteDatabaseConfig {
            pool_size: 1,
            read_pool_size: 0,
            synchronous: whatsapp_rust::store::Synchronous::Full,
            ..Default::default()
        };
        let database = SqliteDatabase::open(DATABASE_URI, config).await?;
        let devices = database.list_devices().await?;
        let backend = match (mode, devices.as_slice()) {
            (LinkMode::Qr | LinkMode::Phone, []) => database.create_device().await?,
            (LinkMode::Qr | LinkMode::Phone, [row])
                if !row.linked && row.pn.is_none() && row.lid.is_none() =>
            {
                database.store(row.id)
            }
            (LinkMode::Reconnect, [row])
                if row.linked && row.pn.as_ref().and_then(text::direct).is_some() =>
            {
                database.store(row.id)
            }
            (LinkMode::Reconnect, []) => return Ok(Err(Frame::NoSavedLink)),
            (LinkMode::Reconnect, [row]) if !row.linked && row.pn.is_none() => {
                return Ok(Err(Frame::NoSavedLink));
            }
            (LinkMode::Qr | LinkMode::Phone, [_]) => return Ok(Err(Frame::SavedLinkExists)),
            _ => return Err(io::Error::other("ambiguous protocol store").into()),
        };
        let store = SelectedStore {
            database,
            id: backend.device_id(),
        };
        let resumed_device = match (mode, devices.as_slice()) {
            (LinkMode::Reconnect, [saved]) if saved.id == store.id && saved.linked => {
                saved.pn.clone()
            }
            _ => None,
        };
        let gate_for_qr = gate.clone();
        let qr_updates = updates.clone();
        let builder = Bot::builder()
            .with_backend(backend)
            .with_connect_admission_arc(gate.clone())
            .with_event_delivery(whatsapp_rust::bot::EventDelivery::Ordered { capacity: 4 })
            .skip_history_sync()
            .with_presence_policy(PresencePolicy::Manual)
            .with_inbound_durability_hook(hook)
            .on_qr_code(move |payload, timeout| {
                let gate = gate_for_qr.clone();
                let updates = qr_updates.clone();
                async move {
                    match gate.0.load(SeqCst) {
                        PAIR_ACTIVE if mode == LinkMode::Qr => {
                            if let Some(update) = qr(&payload, timeout) {
                                // PairSuccess may have won while constructing the bitmap.
                                updates.send_if_modified(|slot| {
                                    if gate.0.load(SeqCst) == PAIR_ACTIVE {
                                        *slot = update;
                                        true
                                    } else {
                                        false
                                    }
                                });
                            }
                        }
                        RESUME => {
                            if gate.advance(RESUME, 0) {
                                gate.1.store(false, SeqCst);
                                updates.send_replace(Update::ReconnectRefused);
                            }
                        }
                        _ => {}
                    }
                }
            });
        // Only this confirmed start configures the documented one-code SDK
        // flow. No override of its generated code, platform, or rate policy.
        let builder = if let Some(number) = number {
            builder.with_pair_code(PairCodeOptions {
                phone_number: number.into_digits(),
                show_push_notification: false,
                ..Default::default()
            })
        } else {
            builder
        };
        let bot = builder.build().await?;
        Ok::<_, Box<dyn std::error::Error>>(Ok((bot, store, resumed_device)))
    };
    let deadline = tokio::time::sleep(LINK_TIMEOUT);
    tokio::pin!(deadline);
    let prepared = tokio::select! {
        biased;
        _ = &mut closed => return Ok(()),
        _ = &mut deadline => return Ok(Frame::TimedOut.write(&mut io::stdout().lock())?),
        found = building => found?,
    };
    let (bot, store, resumed_device) = match prepared {
        Ok(pair) => pair,
        Err(message) => return Ok(message.write(&mut io::stdout().lock())?),
    };
    held.verify_cwd()?;
    let client = bot.client();
    let mut removal_witness = resumed_device
        .and_then(|device| device_removal::Witness::capture(&client, &routes, store.id, device));
    let mut removal_proof = None;
    let leave_store = held.share_group_action().ok().map(Arc::new);
    // Pairing alone can authorize the standard transition to an authenticated
    // socket. Resume has one attempt; the admission gate denies any extra dial.
    client.set_auto_reconnect(mode != LinkMode::Reconnect);
    let _lifecycle = client.subscribe_handler(Arc::new(Lifecycle {
        gate: gate.clone(),
        client: Arc::downgrade(&client),
        updates,
        ending: terminal_update,
        phone: phone.clone(),
    }));

    let (changes, mut contacts) = mpsc::channel(contacts::CAPACITY);
    let (gap, mut contact_gap) = watch::channel(false);
    let _observe_contacts = client.subscribe_handler(Arc::new(contacts::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        changes,
        gap,
    }));

    let (group_updates, mut observations) = mpsc::channel(256);
    let (membership, observed_membership) = watch::channel(None);
    let _observe_groups = client.subscribe_handler(Arc::new(groups::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        updates: group_updates,
        membership,
    }));

    let (receipt_updates, mut receipts) = mpsc::channel(256);
    let group_receipts = Arc::new(group_receipts::Book::default());
    let _observe_receipts = client.subscribe_handler(Arc::new(receipts::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        updates: receipt_updates.clone(),
        group_receipts: group_receipts.clone(),
    }));

    let (inbox_changes, mut inbox_observations) = mpsc::channel(256);
    let (gap, mut inbox_gap) = watch::channel(false);
    let _observe_inbox = client.subscribe_handler(Arc::new(inbox_settings::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        changes: inbox_changes,
        gap,
    }));

    let (removals, mut private_removals) = mpsc::channel(64);
    let (gap, mut removal_gap) = watch::channel(false);
    let _observe_private_removals = client.subscribe_handler(Arc::new(delete_for_me::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        changes: removals,
        gap,
    }));

    let (names, display_names) = watch::channel(own_display_name::Observation::default());
    let _observe_display_name = client.subscribe_handler(Arc::new(own_display_name::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        gate: gate.clone(),
        latest: names,
    }));

    let (calls, mut call_observations) = mpsc::channel(wire::CALL_MAILBOX);
    let (call_ready, verified_call_session) = watch::channel(None);
    let _observe_calls = client.subscribe_handler(Arc::new(call_observations::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        ready: verified_call_session,
        updates: calls,
    }));

    let (pin_ready, verified_pin_session) = watch::channel(None);
    let (pins, mut pin_updates) = watch::channel(pin_observations::Snapshot::default());
    let _observe_pins = client.subscribe_handler(Arc::new(pin_observations::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        ready: verified_pin_session,
        latest: pins,
    }));

    let (wallpaper_ready, verified_wallpaper_session) = watch::channel(None);
    let (wallpapers, mut wallpaper_updates) = watch::channel(shared_wallpaper::Snapshot::default());
    let _observe_wallpapers = client.subscribe_handler(Arc::new(shared_wallpaper::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        ready: verified_wallpaper_session,
        latest: wallpapers,
    }));

    let (timer_ready, verified_timer_session) = watch::channel(None);
    let (timers, mut timer_updates) = watch::channel(direct_timer::Snapshot::default());
    let _observe_direct_timer = client.subscribe_handler(Arc::new(direct_timer::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        ready: verified_timer_session,
        latest: timers,
    }));

    let (star_changes, mut star_observations) = mpsc::channel(256);
    let (gap, mut star_gap) = watch::channel(false);
    let _observe_stars = client.subscribe_handler(Arc::new(stars::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        changes: star_changes,
        gap,
    }));

    let (activity, mut chat_activity) = watch::channel(activity::Snapshot::default());
    let _observe_chat_activity = client.subscribe_handler(Arc::new(activity::Observer {
        client: Arc::downgrade(&client),
        routes: routes.clone(),
        latest: activity,
    }));
    let mut activity_tick = tokio::time::interval(Duration::from_millis(100));
    activity_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // No path, account credentials, local chat database or endpoint is accepted
    // on this pipe. The phone mode carries only its explicitly reviewed number.
    if !matches!(
        closed.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ) {
        return Ok(());
    }
    let mut worker = bot.spawn();
    let mut linked = false;
    let mut unlink_offer = None;
    let mut batch_number = 0_u64;
    let mut send_sequence = 0_u64;
    let mut setting_sequence = 0_u64;
    let mut modifying_setting: Option<(u64, tokio::task::JoinHandle<wire::SettingOutcome>)> = None;
    let mut star_action_sequence = 0_u64;
    let mut modifying_own_direct_star = false;
    let mut modifying_star: Option<(u64, bool, tokio::task::JoinHandle<wire::SettingOutcome>)> =
        None;
    let mut phone_sequence = 0_u64;
    let mut looking_up_phone: Option<(
        u64,
        wire::Scope,
        tokio::task::JoinHandle<wire::PhoneOutcome>,
    )> = None;
    let mut receipt_sequence = 0_u64;
    let mut shared_reads = std::collections::BTreeSet::new();
    let mut private_removal_sequence = 0_u64;
    let mut private_removal_disabled = false;
    // One retirement slot; the direction flag keeps the old received
    // request independent of own-action / own-forward exclusivity.
    let mut removing_for_me: Option<(u64, bool, tokio::task::JoinHandle<wire::SendOutcome>)> = None;
    let mut sharing_read: Option<(u64, tokio::task::JoinHandle<wire::SendOutcome>)> = None;
    let mut message_action_sequence = 0_u64;
    let mut reaction_actor_sequence = 0_u64;
    let mut pinning_own_direct = false;
    let mut outbound_message_action: Option<(u64, tokio::task::JoinHandle<wire::SendOutcome>)> =
        None;
    let mut group_info_sequence = 0_u64;
    let mut group_invite_sequence = 0_u64;
    let mut group_join_requests_sequence = 0_u64;
    let mut poll_publish_sequence = 0_u64;
    let mut content_share_sequence = 0_u64;
    struct ShareSubmission {
        ticket: wire::ContentShareTicket,
        forwarding: bool,
        task: tokio::task::JoinHandle<wire::SendOutcome>,
    }
    let mut sharing_content: Option<ShareSubmission> = None;
    let mut vote_sequence = 0_u64;
    let mut reviewed_vote = None;
    let mut voting: Option<(
        wire::PollVoteReply,
        tokio::task::JoinHandle<wire::PollVoteOutcome>,
    )> = None;
    let mut sending_poll: Option<PollSubmission> = None;
    let mut about_sequence = 0_u64;
    let mut display_name_sequence = 0_u64;
    let mut display_name_offer: Option<own_display_name::Offer> = None;
    let mut changing_display_name: Option<(
        wire::DisplayNameTicket,
        tokio::task::JoinHandle<wire::DisplayNameOutcome>,
    )> = None;
    let mut read_privacy_sequence = 0_u64;
    let mut change_read_privacy_sequence = 0_u64;
    let mut read_privacy_offer: Option<(wire::ReadPrivacyQuery, wire::ReadPrivacyObservation)> =
        None;
    let mut changing_read_privacy: Option<(
        wire::ReadPrivacyChange,
        tokio::task::JoinHandle<wire::ReadPrivacyChangeOutcome>,
    )> = None;
    let mut reading_privacy: Option<(
        wire::ReadPrivacyQuery,
        tokio::task::JoinHandle<Option<read_privacy::Checked>>,
    )> = None;
    let mut changing_about: Option<(
        u64,
        wire::Scope,
        wire::AboutKind,
        tokio::task::JoinHandle<wire::AboutOutcome>,
    )> = None;
    let mut block_sequence = 0_u64;
    let mut blocked_contacts_sequence = 0_u64;
    let mut contact_about_sequence = 0_u64;
    let mut reading_contact_about: Option<(
        wire::ContactAboutTicket,
        tokio::task::JoinHandle<Option<wire::ContactAboutSnapshot>>,
    )> = None;
    let mut device_inventory_sequence = 0_u64;
    type InventoryRead = (
        wire::DeviceInventoryQuery,
        Jid,
        tokio::task::JoinHandle<Option<wire::DeviceSnapshot>>,
    );
    let mut reading_device_inventory: Option<InventoryRead> = None;
    let mut echo_blocks = device_echo::BlockVeto::default();
    let mut reading_blocked_contacts: Option<(
        wire::BlockedContactsQuery,
        tokio::task::JoinHandle<wire::BlockedContactsOutcome>,
    )> = None;
    let mut blocking_contact: Option<(
        u64,
        wire::Scope,
        wire::ContactBlockAction,
        tokio::task::JoinHandle<wire::ContactBlockOutcome>,
    )> = None;
    let mut group_receipt_sequence = 0_u64;
    let mut group_create_sequence = 0_u64;
    let mut creating_group: Option<(
        u64,
        wire::Scope,
        tokio::task::JoinHandle<wire::GroupCreateOutcome>,
    )> = None;
    let mut group_leave_sequence = 0_u64;
    let mut leaving_group: Option<(
        u64,
        wire::Scope,
        tokio::task::JoinHandle<wire::GroupLeaveOutcome>,
    )> = None;
    let mut group_member_sequence = 0_u64;
    let mut changing_member: Option<(
        u64,
        wire::Scope,
        wire::Scope,
        wire::GroupMemberChange,
        tokio::task::JoinHandle<wire::GroupMemberOutcome>,
    )> = None;
    let mut reading_group: Option<(
        u64,
        wire::Scope,
        tokio::task::JoinHandle<Option<wire::GroupInfoData>>,
    )> = None;
    type InviteJob = (
        u64,
        wire::Scope,
        wire::Scope,
        tokio::task::JoinHandle<Option<wire::InviteLink>>,
    );
    let mut reading_group_invite: Option<InviteJob> = None;
    type JoinRequestsJob = (
        u64,
        wire::Scope,
        wire::Scope,
        tokio::task::JoinHandle<wire::GroupJoinRequestsOutcome>,
    );
    let mut reading_group_join_requests: Option<JoinRequestsJob> = None;
    let mut group_property_sequence = 0_u64;
    let mut reviewed_group_properties = std::collections::BTreeSet::new();
    let mut changing_group_property: Option<(
        u64,
        wire::Scope,
        tokio::task::JoinHandle<wire::GroupPropertyOutcome>,
    )> = None;
    let mut own_sequence = 0_u64;
    let mut mutating_own: Option<(u64, bool, tokio::task::JoinHandle<wire::SendOutcome>)> = None;
    let mut prepared_text: Option<text::PreparedText> = None;
    let mut contact_sequence = 0_u64;
    let mut contacts_waiting = None;
    let mut groups_waiting = None;
    let mut group_facts_disabled = false;
    let mut groups_sequence = 0_u64;
    let mut contacts_disabled = false;
    let mut stars_waiting: Option<(u64, wire::Scope, Vec<wire::StarChange>)> = None;
    let mut star_cleanup: Vec<(wire::Scope, wire::StarChange)> = Vec::new();
    let mut stars_sequence = 0_u64;
    let mut stars_disabled = false;
    let mut inbox_waiting = None;
    let mut inbox_sequence = 0_u64;
    let mut inbox_disabled = false;
    let mut sending: Option<(wire::Attempt, tokio::task::JoinHandle<wire::SendOutcome>)> = None;
    let mut awaiting_store = None;
    let mut media_cache = media::Cache::default();
    let mut vote_cache = poll_vote::Cache::default();
    let mut contact_cards = contact_card::Book::default();
    let mut contact_card_sequence = 0_u64;
    let mut media_prune = tokio::time::interval(Duration::from_secs(30));
    media_prune.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut media_request = 0_u64;
    let mut reviewed_media = None;
    type MediaJob = (
        u64,
        Option<media::MemoryScope>,
        tokio::task::JoinHandle<Option<Vec<u8>>>,
    );
    let mut fetching: Option<MediaJob> = None;
    struct GroupVoice {
        request: u64,
        scope: media::MemoryScope,
        output_until: Option<u64>,
    }
    let mut group_voice: Option<GroupVoice> = None;
    let mut voice_tick = tokio::time::interval(Duration::from_millis(40));
    voice_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let output = io::stdout();
    let mut output = BufWriter::new(output);
    let (finished, terminal) = loop {
        tokio::select! {
            biased;
            _ = &mut closed => break (false, None),
            outcome = &mut worker => {
                removal_proof = device_removal::TerminalRemoval::observed(Some(&outcome));
                break (true, terminal_frame(&events.borrow(), linked, *endings.borrow(), Some(&outcome)));
            },
            changed = endings.changed() => {
                if changed.is_err() { break (false, terminal_frame(&events.borrow(), linked, None, None)); }
                let ending = *endings.borrow_and_update();
                let Some(ending) = ending else { continue; };
                // The SDK is already closing this socket. Give its typed
                // supervisor verdict a bounded chance to outrank the event,
                // without accepting further controls or losing local Stop.
                let outcome = tokio::select! {
                    biased;
                    _ = &mut closed => break (false, None),
                    result = &mut worker => Some(result),
                    _ = tokio::time::sleep(TERMINAL_OBSERVATION_LIMIT) => None,
                };
                removal_proof = device_removal::TerminalRemoval::observed(outcome.as_ref());
                break (outcome.is_some(), terminal_frame(&events.borrow(), linked, Some(ending), outcome.as_ref()));
            },
            _ = &mut deadline, if !linked => break (false, Some(Frame::TimedOut)),
            _ = voice_tick.tick(), if group_voice.is_some() || fetching.as_ref()
                .is_some_and(|(_,scope,_)|scope.is_some_and(|scope|scope.group_voice().is_some())) => {
                // Observe the synchronous SDK veto and exact held roster even
                // if the UI-facing group-facts mailbox coalesces or drops.
                let live=|scope| gate.0.load(SeqCst)==LINKED && !private_removal_disabled
                    && !*removal_gap.borrow() && media_cache.protected_live(scope,&client,&routes);
                if let Some((_,Some(scope),fetch))=fetching.as_ref()
                    && scope.group_voice().is_some() && !live(*scope)
                {
                    fetch.abort();
                }
                if group_voice.as_ref().is_some_and(|grant|!live(grant.scope)
                    || grant.output_until.is_some_and(|until| !wire::group_voice_output_live(until)))
                {
                    let request=group_voice.take().expect("expired group media authority").request;
                    if (Frame::GroupVoiceVerdict{request,until_ns:None}).write(&mut output).is_err(){
                        break(false,None);
                    }
                } else if let Some(grant)=group_voice.as_mut()
                    && let Some(prior)=grant.output_until
                    && let Some(now)=wire::boot_ns()
                    && let Some(claim)=grant.scope.group_voice()
                    && prior.saturating_sub(now) <= wire::GROUP_VOICE_OUTPUT_NS / 2
                    && let Some(until)=now.checked_add(wire::GROUP_VOICE_OUTPUT_NS)
                        .map(|until|until.min(claim.until_ns)).filter(|until|*until>prior)
                {
                    // A small, renewable local lease: loss of this worker
                    // or a stalled pipe cannot leave output authorized.
                    grant.output_until=Some(until);
                    if (Frame::GroupVoiceVerdict{request:grant.request,until_ns:Some(until)})
                        .write(&mut output).is_err()
                    {
                        break(false,None);
                    }
                }
            },
            control = controls.recv() => match control {
                Some(Control::LookupPhone(request))=>{
                    if !linked || account_scope!=Some(request.scope) || looking_up_phone.is_some()
                        || phone_sequence.checked_add(1)!=Some(request.sequence){
                        break(false,None);
                    }
                    phone_sequence=request.sequence;
                    looking_up_phone=Some((request.sequence,request.scope,
                        tokio::spawn(phone_lookup::find(client.clone(),routes.clone(),request))));
                }
                Some(Control::Unlink {scope,ticket})=>{
                    if !linked || account_scope!=Some(scope) || gate.0.load(SeqCst)!=LINKED {
                        break(false,Some(Frame::UnlinkResult{ticket,outcome:wire::UnlinkOutcome::NotStarted}));
                    }
                    let Some(offer)=unlink_offer.take().filter(|offer:&unlink::Offer|offer.ticket==ticket)
                    else {break(false,None);};
                    // Do not start an account operation over another admitted
                    // action or an unacknowledged local inbound commit.
                    if sending.is_some() || sending_poll.is_some() || sharing_content.is_some()
                        || voting.is_some() || prepared_text.is_some() || awaiting_store.is_some()
                        || modifying_setting.is_some() || modifying_star.is_some()
                        || mutating_own.is_some() || outbound_message_action.is_some() || sharing_read.is_some()
                        || changing_group_property.is_some() || reading_group.is_some() || fetching.is_some() || removing_for_me.is_some()
                        || looking_up_phone.is_some() || leaving_group.is_some() || creating_group.is_some()
                        || reading_group_join_requests.is_some() || changing_member.is_some()
                        || blocking_contact.is_some() || reading_blocked_contacts.is_some()
                        || reading_device_inventory.is_some() || reading_contact_about.is_some()
                        || changing_about.is_some() || reading_privacy.is_some()
                        || changing_read_privacy.is_some() || changing_display_name.is_some()
                        || held.verify_cwd().is_err() {
                        break(false,Some(Frame::UnlinkResult{ticket,outcome:wire::UnlinkOutcome::NotStarted}));
                    }
                    gate.0.store(0,SeqCst);
                    gate.1.store(false,SeqCst);
                    client.set_auto_reconnect(false);
                    // Wait for the typed logout result, not the SDK's
                    // unconditional LoggedOut event or end of its run loop.
                    let outcome=tokio::select!{
                        biased;
                        _=&mut closed=>wire::UnlinkOutcome::Unknown,
                        result=offer.request(&client,&routes,scope,&store,held)=>result,
                    };
                    break(false,Some(Frame::UnlinkResult{ticket,outcome}));
                }
                Some(Control::Committed { batch, stored, new_media, new_vote_polls }) => {
                    let Some((expected, reply, candidates, vote_candidates, cards)) = awaiting_store.take() else {
                        break (false, None);
                    };
                    if batch != expected {
                        break (false, None);
                    }
                    if stored {
                        media_cache.commit(candidates, &new_media);
                        vote_cache.commit(vote_candidates, &new_vote_polls);
                        if linked && contact_cards.publish(cards,&mut output).is_err() {
                            break(false,None);
                        }
                    }
                    if let Some(reply)=reply {
                        let reply:oneshot::Sender<bool>=reply;
                        let _=reply.send(stored);
                    }
                    if !stored {
                        break (false, Some(Frame::StoragePaused));
                    }
                }
                Some(Control::SavedContacts { batch, stored }) => {
                    if contacts_waiting.take() != Some(batch) || !linked {
                        break (false,None);
                    }
                    if !stored && !contacts_disabled {
                        contacts_disabled = true;
                        if Frame::ContactsIncomplete.write(&mut output).is_err() {
                            break (false,None);
                        }
                    }
                }
                Some(Control::SavedInboxObservation { batch, stored }) => {
                    if inbox_waiting.take() != Some(batch) || !linked {
                        break (false, None);
                    }
                    if !stored && !inbox_disabled {
                        inbox_disabled = true;
                        if Frame::ObservedInboxIncomplete.write(&mut output).is_err() {
                            break (false, None);
                        }
                    }
                }
                Some(Control::SavedStars { batch, stored, committed_own }) => {
                    let Some((wait, scope, rows)) = stars_waiting.take() else { break (false, None); };
                    let eligible = rows.iter().enumerate().fold(0_u64, |mask, (i, row)| {
                        mask | (u64::from(row.target.outgoing) << i)
                    });
                    if wait != batch || !linked || account_scope != Some(scope) || committed_own & !eligible != 0 {
                        break (false, None);
                    }
                    if stored && !stars_disabled && !*star_gap.borrow()
                        && let Some(store) = leave_store.as_deref()
                    {
                        for (i, row) in rows.into_iter().enumerate() {
                            if (committed_own >> i) & 1 == 0 { continue; }
                            if modifying_own_direct_star || modifying_star.as_ref().is_some_and(|(_, group, _)| *group) {
                                // Don't remove a hold while its worker future
                                // could still hand off the reviewed action.
                                star_cleanup.retain(|(prior_scope, prior)|
                                    *prior_scope != scope || prior.peer != row.peer ||
                                        prior.target.key != row.target.key);
                                if star_cleanup.len() < wire::MAX_STAR_CHANGES {
                                    star_cleanup.push((scope, row));
                                }
                            } else {
                                message_star::committed(store, &routes, scope, row);
                            }
                        }
                    }
                    if !stored && !stars_disabled {
                        stars_disabled = true;
                        routes.group_stars.pause();
                        if Frame::StarsIncomplete.write(&mut output).is_err() {
                            break (false, None);
                        }
                    }
                }
                Some(Control::SavedGroups{batch,stored})=>{
                    if groups_waiting.take()!=Some(batch)||!linked {break(false,None);}
                    if !stored {group_facts_disabled=true;}
                }
                Some(Control::ChangeGroupMember(request)) => {
                    let Some(scope)=account_scope else{break(false,None);};
                    if !linked || changing_member.is_some()
                        || group_member_sequence.checked_add(1)!=Some(request.target.sequence){
                        break(false,None);
                    }
                    group_member_sequence=request.target.sequence;
                    let (sequence,peer,change)=(request.target.sequence,request.target.peer,request.change);
                    if let Some(store)=leave_store.clone().filter(|_| reading_group.is_none()
                        && changing_group_property.is_none() && leaving_group.is_none() && creating_group.is_none()
                        && !contacts_disabled && !*contact_gap.borrow()
                        && !sending_poll.as_ref().is_some_and(|op|op.group)
                        && !sharing_content.as_ref().is_some_and(|op|op.ticket.group)
                        && !voting.as_ref().is_some_and(|(reply,_)|reply.target.is_group())
                        && sending.is_none() && prepared_text.is_none() && outbound_message_action.is_none()
                        && !mutating_own.as_ref().is_some_and(|(_, group, _)| *group)
                        && !modifying_star.as_ref().is_some_and(|(_, group, _)| *group)){
                        routes.group_echo.withhold_voice(Some((scope,peer)));
                        changing_member=Some((sequence,scope,peer,change,tokio::spawn(group_member::submit(
                            client.clone(),routes.clone(),scope,request,store,contact_gap.clone()))));
                    }else if (Frame::GroupMemberResult{sequence,scope,peer,change,outcome:wire::GroupMemberOutcome::NotStarted})
                        .write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::ReadOwnReadPrivacy(query)) => {
                    if !linked || account_scope != Some(query.scope) || reading_privacy.is_some()
                        || read_privacy_sequence.checked_add(1) != Some(query.sequence)
                    {
                        break(false,None);
                    }
                    read_privacy_sequence = query.sequence;
                    read_privacy_offer = None;
                    if changing_read_privacy.is_none() && held.verify_cwd().is_ok()
                        && group_details::connected(&client,&routes,query.scope) {

                        reading_privacy=Some((query,tokio::spawn(
                            read_privacy::read(client.clone(),routes.clone(),query))));
                    } else if Frame::OwnReadPrivacy(wire::ReadPrivacyReply {
                        query,result:wire::ReadPrivacyResult::Unavailable,
                    })
                        .write(&mut output).is_err() {
                        break(false,None);
                    }
                }
                Some(Control::ChangeOwnReadPrivacy(command)) => {
                    if !linked || account_scope != Some(command.scope) || changing_read_privacy.is_some()
                        || change_read_privacy_sequence.checked_add(1) != Some(command.sequence)
                    {
                        break(false,None);
                    }
                    change_read_privacy_sequence = command.sequence;
                    // Consume only this active worker's last authoritative read;
                    // an observation from a former account or older query is not an offer.
                    let review=read_privacy_offer.take().filter(|(query, observation)|{
                        query.kind == wire::ReadPrivacyKind::Receipts
                            && query.scope==command.scope && query.sequence==command.reviewed_sequence
                            && observation.remaining().is_some() && observation.value!=command.value
                    });
                    if let (Some((_, reviewed)),Some(store))=(review,leave_store.clone())
                        && reading_privacy.is_none()
                        && sharing_read.is_none()
                        && held.verify_cwd().is_ok()
                        && group_details::connected(&client,&routes,command.scope) {
                        changing_read_privacy=Some((command,tokio::spawn(read_privacy::submit(
                            client.clone(),routes.clone(),store,command,reviewed))));
                    } else if Frame::OwnReadPrivacyChanged(wire::ReadPrivacyChangeReply{
                        command,outcome:wire::ReadPrivacyChangeOutcome::NotStarted,
                    }).write(&mut output).is_err() {
                        break(false,None);
                    }
                }
                Some(Control::MatchReactionActors(request))=>{
                    let ticket: wire::ReactionActorTicket = request.ticket;
                    if !linked || account_scope!=Some(ticket.account)
                        || reaction_actor_sequence.checked_add(1)!=Some(ticket.sequence){
                        break(false,None);
                    }
                    reaction_actor_sequence=ticket.sequence;
                    let bindings=if gate.0.load(SeqCst)==LINKED && held.verify_cwd().is_ok()
                        && (ticket.group || (!private_removal_disabled && !*removal_gap.borrow())) {
                        routes.match_saved_reaction_actors(
                            &client,request,!contacts_disabled && !*contact_gap.borrow() && contacts_waiting.is_none())
                    }else{None};
                    if Frame::ReactionActors(wire::ReactionActorReply{ticket,bindings})
                        .write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::OwnDisplayName(request)) => {
                    use wire::{DisplayNameAction, DisplayNameOutcome, DisplayNameReply};
                    let ticket=request.ticket;
                    if !linked || account_scope!=Some(ticket.scope) || changing_display_name.is_some()
                        || display_name_sequence.checked_add(1)!=Some(ticket.sequence) {
                        break(false,None);
                    }
                    display_name_sequence=ticket.sequence;
                    let live=gate.0.load(SeqCst)==LINKED && held.verify_cwd().is_ok()
                        && group_details::connected(&client,&routes,ticket.scope);
                    let prior=display_name_offer.take();
                    let outcome=match request.action {
                        DisplayNameAction::Read if live => {
                            let (outcome,offer)=own_display_name::review(
                                &routes,leave_store.as_deref(),ticket,&display_names);
                            display_name_offer=offer;
                            outcome
                        }
                        DisplayNameAction::Read => DisplayNameOutcome::NotStarted,
                        DisplayNameAction::Replace{reviewed,name} if live && changing_about.is_none() => {
                            if let Some(offer)=prior.filter(|offer|{
                                offer.ticket.scope==ticket.scope && offer.ticket.sequence==reviewed
                            }) && let Some(store)=leave_store.clone() {
                                changing_display_name=Some((ticket,tokio::spawn(own_display_name::submit(
                                    client.clone(),routes.clone(),store,offer,name,display_names.clone()))));
                                continue;
                            }
                            DisplayNameOutcome::Stale
                        }
                        DisplayNameAction::Replace{..} => DisplayNameOutcome::NotStarted,
                    };
                    if Frame::OwnDisplayName(DisplayNameReply{ticket,outcome}).write(&mut output).is_err(){
                        break(false,None);
                    }
                }
                Some(Control::ChangeOwnAbout(command))=>{
                    if !linked || account_scope!=Some(command.scope) || changing_about.is_some()
                        || about_sequence.checked_add(1)!=Some(command.sequence) {break(false,None);}
                    about_sequence=command.sequence;
                    let (sequence,scope,kind)=(command.sequence,command.scope,command.action.kind());
                    if let Some(store)=leave_store.clone().filter(|_|changing_display_name.is_none()){
                        changing_about=Some((sequence,scope,kind,tokio::spawn(
                            about::submit(client.clone(),routes.clone(),store,command))));
                    }else if (Frame::AboutResult{sequence,scope,kind,outcome:wire::AboutOutcome::NotStarted})
                        .write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::ReadContactAbout(request)) => {
                    let ticket = request.ticket;
                    if !linked || account_scope != Some(ticket.account) || reading_contact_about.is_some()
                        || contact_about_sequence.checked_add(1) != Some(ticket.sequence) {
                        break(false,None);
                    }
                    contact_about_sequence = ticket.sequence;
                    if gate.0.load(SeqCst) == LINKED && held.verify_cwd().is_ok()
                        && group_details::connected(&client, &routes, ticket.account) {
                        reading_contact_about = Some((ticket, tokio::spawn(
                            contact_about::read(client.clone(), routes.clone(), request))));
                    } else if Frame::ContactAbout(wire::ContactAboutReply { ticket, snapshot: None })
                        .write(&mut output).is_err() {
                        break(false,None);
                    }
                }
                Some(Control::ReadDeviceInventory(query)) => {
                    if !linked || account_scope != Some(query.scope) || reading_device_inventory.is_some()
                        || device_inventory_sequence.checked_add(1) != Some(query.sequence) {
                        break(false,None);
                    }
                    device_inventory_sequence = query.sequence;
                    if gate.0.load(SeqCst) == LINKED && held.verify_cwd().is_ok()
                        && let Some(device) = device_inventory::current(&client, &routes, query.scope)
                    {
                        let task = tokio::spawn(device_inventory::read(
                            client.clone(), routes.clone(), query.scope, device.clone(), store.clone()));
                        reading_device_inventory = Some((query, device, task));
                    } else if Frame::DeviceInventory(wire::DeviceInventoryReply { query, snapshot:None })
                        .write(&mut output).is_err() {
                        break(false,None);
                    }
                }
                Some(Control::ReadBlockedContacts(query)) => {
                    if !linked || account_scope!=Some(query.scope) || reading_blocked_contacts.is_some()
                        || blocked_contacts_sequence.checked_add(1)!=Some(query.sequence) {
                        break(false,None);
                    }
                    blocked_contacts_sequence=query.sequence;
                    // A linked worker cannot dial a replacement socket. Keep
                    // this one GET and its display on that authenticated worker.
                    if gate.0.load(SeqCst)==LINKED && blocking_contact.is_none()
                        && !contacts_disabled && !*contact_gap.borrow() && held.verify_cwd().is_ok()
                        && group_details::connected(&client,&routes,query.scope) {
                        reading_blocked_contacts=Some((query,tokio::spawn(
                            blocked_contacts::read(client.clone(),routes.clone(),query.scope))));
                    } else if Frame::BlockedContacts(wire::BlockedContactsReply{
                        query,outcome:wire::BlockedContactsOutcome::Unavailable,
                    }).write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::ChangeContactBlock(command)) => {
                    let Some(scope)=account_scope else {break(false,None);};
                    if !linked || blocking_contact.is_some()
                        || block_sequence.checked_add(1)!=Some(command.sequence) {break(false,None);}
                    block_sequence=command.sequence;
                    let (sequence,peer,action)=(command.sequence,command.peer,command.action);
                    if let Some(store)=leave_store.clone().filter(|_|!contacts_disabled && !*contact_gap.borrow()) {
                        // An independent confirmed mutation wins over a passive view.
                        if let Some((query, task))=reading_blocked_contacts.take() {
                            task.abort();
                            if Frame::BlockedContacts(wire::BlockedContactsReply{
                                query,outcome:wire::BlockedContactsOutcome::Unavailable,
                            }).write(&mut output).is_err(){break(false,None);}
                        }
                        blocking_contact=Some((sequence,peer,action,tokio::spawn(contact_block::submit(
                            client.clone(),routes.clone(),scope,command,store,contact_gap.clone()))));
                    }else if (Frame::ContactBlockResult{sequence,peer,action,outcome:wire::ContactBlockOutcome::NotStarted})
                        .write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::ReadGroupReceipts(request)) => {
                    let Some(account)=account_scope else {break(false,None);};
                    if !linked || group_receipt_sequence.checked_add(1)!=Some(request.sequence) {
                        break(false,None);
                    }
                    group_receipt_sequence=request.sequence;
                    let counts=group_details::connected(&client,&routes,account)
                        .then(|| group_receipts.counts(account,request)).flatten();
                    if (Frame::GroupReceiptInfo{request,counts}).write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::ReadGroupInvite(command)) => {
                    if !linked || account_scope!=Some(command.scope) || reading_group_invite.is_some()
                        || group_invite_sequence.checked_add(1)!=Some(command.target.sequence){
                        break(false,None);
                    }
                    group_invite_sequence=command.target.sequence;
                    let (sequence,scope,peer)=(command.target.sequence,command.scope,command.target.peer);
                    if reading_group.is_none() && changing_group_property.is_none()
                        && leaving_group.is_none() && changing_member.is_none() && creating_group.is_none(){
                        reading_group_invite=Some((sequence,scope,peer,tokio::spawn(
                            group_details::read_invite(client.clone(),routes.clone(),command))));
                    }else if (Frame::GroupInvite{sequence,scope,peer,invite:None}).write(&mut output).is_err(){
                        break (false,None);
                    }
                }
                Some(Control::ReadGroupJoinRequests(command)) => {
                    if !linked || account_scope != Some(command.scope) || reading_group_join_requests.is_some()
                        || group_join_requests_sequence.checked_add(1) != Some(command.target.sequence) {
                        break (false,None);
                    }
                    let (sequence,scope,peer)=(command.target.sequence, command.scope, command.target.peer);
                    group_join_requests_sequence=sequence;
                    if command.offer.live() && reading_group.is_none() && reading_group_invite.is_none()
                        && changing_group_property.is_none() && leaving_group.is_none()
                        && changing_member.is_none() && creating_group.is_none() {
                        reading_group_join_requests=Some((sequence,scope,peer,tokio::spawn(
                            group_join_requests::read(client.clone(),routes.clone(),command))));
                    } else if Frame::GroupJoinRequests(wire::GroupJoinRequestsReply{
                        sequence,scope,peer,outcome:wire::GroupJoinRequestsOutcome::Unavailable,
                    }).write(&mut output).is_err(){
                        break(false,None);
                    }
                }
                Some(Control::ReadGroupInfo(command)) => {
                    let Some(account)=account_scope else {break(false,None);};
                    if !linked || reading_group.is_some() || changing_group_property.is_some() || leaving_group.is_some()
                        || changing_member.is_some() || group_info_sequence.checked_add(1)!=Some(command.sequence) {
                        break(false,None);
                    }
                    group_info_sequence=command.sequence;
                    let review=routes.group_echo.begin(account,command.peer);
                    reading_group=Some((command.sequence,command.peer,
                        tokio::spawn(group_details::load(
                            client.clone(),routes.clone(),account,command,leave_store.clone(),review))));
                }
                Some(Control::CreateGroup(request))=>{
                    if !linked || account_scope!=Some(request.scope) || creating_group.is_some()
                        || group_create_sequence.checked_add(1)!=Some(request.sequence){
                        break(false,None);
                    }
                    group_create_sequence=request.sequence;
                    let (sequence,scope)=(request.sequence,request.scope);
                    if let Some(store)=leave_store.clone().filter(|_| leaving_group.is_none()
                        && changing_group_property.is_none() && changing_member.is_none()
                        && sending.is_none() && prepared_text.is_none()){
                        creating_group=Some((sequence,scope,tokio::spawn(group_create::submit(
                            client.clone(),routes.clone(),store,request))));
                    }else if (Frame::GroupCreateResult{sequence,scope,outcome:wire::GroupCreateOutcome::NotStarted})
                        .write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::LeaveGroup(command))=>{
                    let Some(account)=account_scope else{break(false,None);};
                    if !linked || reading_group.is_some() || changing_group_property.is_some()
                        || leaving_group.is_some() || group_leave_sequence.checked_add(1)!=Some(command.target.sequence) {
                        break(false,None);
                    }
                    group_leave_sequence=command.target.sequence;
                    let (sequence,peer)=(command.target.sequence,command.target.peer);
                    if let Some(store)=leave_store.clone().filter(|_|sending.is_none()&&prepared_text.is_none()
                        &&!sending_poll.as_ref().is_some_and(|op|op.group)
                        &&!sharing_content.as_ref().is_some_and(|op|op.ticket.group)
                        &&!voting.as_ref().is_some_and(|(reply,_)|reply.target.is_group())
                        &&creating_group.is_none()&&changing_member.is_none()&&outbound_message_action.is_none()
                        &&!mutating_own.as_ref().is_some_and(|(_, group, _)| *group)
                        &&!modifying_star.as_ref().is_some_and(|(_, group, _)| *group)) {
                        routes.group_echo.invalidate(account,peer);
                        leaving_group=Some((sequence,peer,tokio::spawn(group_leave::submit(
                            client.clone(),routes.clone(),account,command,store,observed_membership.clone()))));
                    }else if (Frame::GroupLeaveResult{sequence,peer,outcome:wire::GroupLeaveOutcome::NotStarted})
                        .write(&mut output).is_err(){
                        break(false,None);
                    }
                }
                Some(Control::ChangeGroupProperty(command)) => {
                    let Some(account)=account_scope else {break(false,None);};
                    if !linked || changing_group_property.is_some() || reading_group.is_some() || leaving_group.is_some()
                        || changing_member.is_some() || group_property_sequence.checked_add(1)!=Some(command.target.sequence) {
                        break(false,None);
                    }
                    group_property_sequence=command.target.sequence;
                    // A transport-unknown request never opens a retry path for
                    // that reviewed revision on this worker.
                    if sharing_content.as_ref().is_some_and(|op|op.ticket.group)
                        || modifying_star.as_ref().is_some_and(|(_, group, _)| *group)
                        || reviewed_group_properties.len()>=64
                        || (matches!(command.change.kind(), wire::GroupPropertyKind::Editing | wire::GroupPropertyKind::MemberAdd)
                            && reading_group_join_requests.is_some())
                        || (command.change.kind()!=wire::GroupPropertyKind::Description && (sending.is_some() || prepared_text.is_some()
                            || sending_poll.as_ref().is_some_and(|op|op.group)
                            || voting.as_ref().is_some_and(|(reply,_)|reply.target.is_group())
                            || creating_group.is_some() || outbound_message_action.is_some()
                            || mutating_own.as_ref().is_some_and(|(_, group, _)| *group)))
                        || !reviewed_group_properties.insert((command.target.peer,command.revision)) {
                        if (Frame::GroupPropertyResult{
                            sequence:command.target.sequence,peer:command.target.peer,
                            outcome:wire::GroupPropertyOutcome::NotStarted
                        }).write(&mut output).is_err(){break(false,None);}
                        continue;
                    }
                    routes.group_echo.invalidate(account,command.target.peer);
                    changing_group_property=Some((command.target.sequence,command.target.peer,
                        tokio::spawn(group_details::change_property(client.clone(),routes.clone(),account,command,leave_store.clone()))));
                }
                Some(Control::MutateOwnMessage(command)) => {
                    let Some(account) = account_scope else { break (false,None); };
                    if !linked || mutating_own.is_some()
                        || own_sequence.checked_add(1) != Some(command.sequence) {
                        break (false,None);
                    }
                    own_sequence = command.sequence;
                    let group = command.group.is_some();
                    if sharing_content.as_ref().is_some_and(|op|op.forwarding)
                        || (!group && (removing_for_me.as_ref().is_some_and(|(_,own,_)|*own)
                             || modifying_own_direct_star || pinning_own_direct))
                        || (group && (leaving_group.is_some() || changing_member.is_some()
                            || modifying_star.as_ref().is_some_and(|(_, group, _)| *group)))
                    {
                        if (Frame::OwnMutationResult { sequence:command.sequence, outcome:wire::SendOutcome::NotStarted })
                            .write(&mut output).is_err(){break(false,None);}
                        continue;
                    }
                    mutating_own = Some((command.sequence, group, tokio::spawn(
                        own_send::submit(client.clone(), routes.clone(), account, command),
                    )));
                }
                Some(Control::RemoveDirectForMe(command)) => {
                    let Some(account)=account_scope else {break(false,None);};
                    if !linked || removing_for_me.is_some()
                        || private_removal_sequence.checked_add(1)!=Some(command.sequence) {
                        break(false,None);
                    }
                    private_removal_sequence=command.sequence;
                    if let Some(store)=leave_store.clone().filter(|_|!private_removal_disabled && !*removal_gap.borrow()) {
                        removing_for_me=Some((command.sequence,false,tokio::spawn(delete_for_me::submit(
                            client.clone(),routes.clone(),account,command,store,removal_gap.clone()))));
                    }else if (Frame::DirectRemovalResult{sequence:command.sequence,outcome:wire::SendOutcome::NotStarted})
                        .write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::RemoveOwnDirectForMe(command)) => {
                    let Some(account)=account_scope else {break(false,None);};
                    if !linked || removing_for_me.is_some()
                        || private_removal_sequence.checked_add(1)!=Some(command.sequence) {
                        break(false,None);
                    }
                    private_removal_sequence=command.sequence;
                    if let Some(store)=leave_store.clone().filter(|_|gate.0.load(SeqCst)==LINKED
                        && !private_removal_disabled && !*removal_gap.borrow()
                        && mutating_own.is_none() && !sharing_content.as_ref().is_some_and(|op|op.forwarding)
                        && !modifying_own_direct_star && !pinning_own_direct
                        && intake.is_empty() && awaiting_store.is_none() && private_removals.is_empty())
                    {
                        removing_for_me=Some((command.sequence,true,tokio::spawn(delete_for_me::submit_own(
                            client.clone(),routes.clone(),account,command,store,removal_gap.clone()))));
                    }else if (Frame::DirectRemovalResult{sequence:command.sequence,outcome:wire::SendOutcome::NotStarted})
                        .write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::SendReadReceipt(command)) => {
                    let Some(account) = account_scope else { break(false,None); };
                    if !linked || sharing_read.is_some()
                        || receipt_sequence.checked_add(1)!=Some(command.sequence) {
                        break(false,None);
                    }
                    receipt_sequence=command.sequence;
                    if changing_read_privacy.is_some()
                        || shared_reads.len()>=128 || !shared_reads.insert((command.peer,command.proof.identity)) {
                        if (Frame::ReadReceiptResult{sequence:command.sequence,outcome:wire::SendOutcome::NotStarted})
                            .write(&mut output).is_err(){
                            break(false,None);
                        }
                        continue;
                    }
                    sharing_read=Some((command.sequence,tokio::spawn(
                        read_receipt::submit(client.clone(),routes.clone(),account,command))));
                }
                Some(Control::ApplyMessageAction(command)) => {
                    let Some(account) = account_scope else { break (false,None); };
                    if !linked || outbound_message_action.is_some()
                        || message_action_sequence.checked_add(1) != Some(command.sequence)
                    {
                        break (false,None);
                    }
                    message_action_sequence = command.sequence;
                    let own_pin = command.own_pin();
                    let own_pin_blocked = own_pin
                        && (gate.0.load(SeqCst)!=LINKED || private_removal_disabled || *removal_gap.borrow()
                            || !private_removals.is_empty() || !intake.is_empty() || awaiting_store.is_some()
                            || removing_for_me.as_ref().is_some_and(|(_,own,_)|*own)
                            || mutating_own.as_ref().is_some_and(|(_, group, _)| !*group)
                            || modifying_own_direct_star);
                    if own_pin_blocked || (command.group.is_some() && (leaving_group.is_some()||changing_member.is_some()))
                        || (command.direct_removal.is_some()
                            && (awaiting_store.is_some() || !intake.is_empty() || gate.0.load(SeqCst)!=LINKED)) {
                        if (Frame::MessageActionResult{sequence:command.sequence,outcome:wire::SendOutcome::NotStarted})
                            .write(&mut output).is_err(){break(false,None);}
                        continue;
                    }
                    pinning_own_direct = own_pin;
                    outbound_message_action = Some((
                        command.sequence,
                        tokio::spawn(message_action_send::submit(
                            client.clone(),routes.clone(),account,command,leave_store.clone(),removal_gap.clone())),
                    ));
                }
                Some(Control::SetMessageStar(command)) => {
                    let Some(account) = account_scope else { break (false,None); };
                    if !linked || modifying_star.is_some()
                        || star_action_sequence.checked_add(1) != Some(command.sequence)
                    {
                        break (false,None);
                    }
                    star_action_sequence = command.sequence;
                    let group = command.group();
                    let own_direct = matches!(&command.proof, wire::StarTarget::OwnDirect(_));
                     let own_direct_blocked = own_direct
                         && (gate.0.load(SeqCst)!=LINKED || private_removal_disabled || *removal_gap.borrow()
                             || !private_removals.is_empty() || !intake.is_empty() || awaiting_store.is_some()
                             || removing_for_me.as_ref().is_some_and(|(_,own,_)|*own)
                             || mutating_own.as_ref().is_some_and(|(_, group, _)| !*group)
                             || pinning_own_direct);
                     let group_blocked = group && (leaving_group.is_some()
                         || changing_member.is_some() || changing_group_property.is_some()
                         || mutating_own.as_ref().is_some_and(|(_, group, _)| *group));
                     if ((group || own_direct) && (stars_disabled || *star_gap.borrow()))
                         || group_blocked || own_direct_blocked
                     {
                        if (Frame::MessageStarResult { sequence: command.sequence,
                            outcome: wire::SettingOutcome::NotStarted }).write(&mut output).is_err() {
                            break (false, None);
                        }
                        continue;
                    }
                    modifying_own_direct_star = own_direct;
                    modifying_star = Some((
                        command.sequence, group,
                        tokio::spawn(message_star::submit(client.clone(), routes.clone(), account,
                            command, leave_store.clone(), star_gap.clone(), removal_gap.clone())),
                    ));
                }
                Some(Control::SetChat(command)) => {
                    let Some(account) = account_scope else { break (false,None); };
                    if !linked || modifying_setting.is_some()
                        || setting_sequence.checked_add(1) != Some(command.sequence)
                    {
                        break (false,None);
                    }
                    setting_sequence = command.sequence;
                    modifying_setting = Some((
                        command.sequence,
                        tokio::spawn(chat_settings::submit(client.clone(), routes.clone(), account, command)),
                    ));
                }
                Some(Control::VotePoll(command)) => {
                    use wire::PollVoteOutcome::{Available, Unavailable};
                    if !linked || account_scope!=Some(command.target.account) || voting.is_some()
                        || vote_sequence.checked_add(1)!=Some(command.sequence){break(false,None);}
                    vote_sequence=command.sequence;
                    let mut reply=wire::PollVoteReply{sequence:command.sequence,target:command.target,outcome:Unavailable};
                    if command.choices==0 {
                        reviewed_vote=None;
                        if awaiting_store.is_none() && intake.is_empty()
                            && let Some(store)=leave_store.as_ref()
                            && vote_cache.available(&client,&routes,store,&command)
                        {
                            reviewed_vote=Some((command.target,command.group_subject));
                            reply.outcome=Available;
                        }
                    } else if reviewed_vote.take().is_some_and(|(target,subject)|{
                            target==command.target && subject==command.group_subject
                        })
                        && awaiting_store.is_none() && intake.is_empty()
                        && sending.is_none() && sending_poll.is_none() && sharing_content.is_none()
                        && prepared_text.is_none() && outbound_message_action.is_none() && mutating_own.is_none()
                        && (!command.target.is_group() || (gate.0.load(SeqCst)==LINKED
                            && held.verify_cwd().is_ok() && wire::member_review_live(command.group_until_ns)
                            && leaving_group.is_none() && changing_member.is_none() && changing_group_property.is_none()))
                        && let Some(store)=leave_store.clone()
                        && let Some(capability)=vote_cache.take(&command)
                    {
                        voting=Some((reply,tokio::spawn(capability.submit(client.clone(),routes.clone(),store,command))));
                        continue;
                    }
                    if Frame::PollVoteResult(reply).write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::SendDirectPoll(command))=>{
                    let Some(scope)=account_scope else{break(false,None);};
                    if !linked || sending_poll.is_some()
                        || poll_publish_sequence.checked_add(1)!=Some(command.sequence){break(false,None);}
                    poll_publish_sequence=command.sequence;
                    let (sequence,peer)=(command.sequence,command.peer);
                    if let Some(store)=leave_store.clone().filter(|_|sending.is_none() && prepared_text.is_none() && voting.is_none()
                        && sharing_content.is_none()){
                        sending_poll=Some(PollSubmission{
                            sequence,peer,group:false,task:tokio::spawn(
                                polls::send_direct(client.clone(),routes.clone(),scope,store,command)),
                        });
                    }else if (Frame::PollPublishResult{sequence,peer,outcome:wire::SendOutcome::NotStarted})
                        .write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::SendGroupPoll(command))=>{
                    let (sequence,peer)=(command.publish.sequence,command.publish.peer);
                    if !linked || account_scope!=Some(command.account) || sending_poll.is_some()
                        || poll_publish_sequence.checked_add(1)!=Some(sequence) {break(false,None);}
                    poll_publish_sequence=sequence;
                    if gate.0.load(SeqCst)==LINKED && held.verify_cwd().is_ok()
                        && wire::member_review_live(command.until_ns)
                        && sending.is_none() && prepared_text.is_none() && voting.is_none()
                        && sharing_content.is_none() && leaving_group.is_none()
                        && changing_member.is_none() && changing_group_property.is_none()
                        && outbound_message_action.is_none() && mutating_own.is_none()
                        && let Some(store)=leave_store.clone()
                    {
                        sending_poll=Some(PollSubmission{
                            sequence,peer,group:true,task:tokio::spawn(
                                polls::send_group(client.clone(),routes.clone(),store,command)),
                        });
                    }else if (Frame::PollPublishResult{sequence,peer,outcome:wire::SendOutcome::NotStarted})
                        .write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::SendContentShare(command))=>{
                    let ticket=command.ticket;
                    if !linked || account_scope!=Some(ticket.account) || sharing_content.is_some()
                        || content_share_sequence.checked_add(1)!=Some(ticket.sequence) {
                        break(false,None);
                    }
                    content_share_sequence=ticket.sequence;
                    let forwarding=matches!(&command.body, wire::ContentShareBody::Forward(_));
                    if gate.0.load(SeqCst)==LINKED && held.verify_cwd().is_ok()
                        && sending.is_none() && prepared_text.is_none() && sending_poll.is_none()
                        && voting.is_none() && outbound_message_action.is_none() && mutating_own.is_none()
                        && changing_member.is_none()
                        && (!ticket.group || (leaving_group.is_none()
                            && changing_group_property.is_none() && intake.is_empty()
                            && awaiting_store.is_none()))
                        && (!forwarding || (intake.is_empty() && awaiting_store.is_none()
                            && !private_removal_disabled && !*removal_gap.borrow()
                            && !removing_for_me.as_ref().is_some_and(|(_,own,_)|*own)))
                        && let Some(store)=leave_store.clone()
                    {
                        sharing_content=Some(ShareSubmission {
                            ticket,forwarding,task:tokio::spawn(content_share::submit(
                                client.clone(),routes.clone(),store,command,removal_gap.clone())),
                        });
                    }else if Frame::ContentShareResult(wire::ContentShareReply{
                        ticket,outcome:wire::SendOutcome::NotStarted,
                    }).write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::Send(send)) => {
                    let Some(account)=account_scope else{break(false,None);};
                    if !linked||sending.is_some()||prepared_text.is_some()
                        ||send_sequence.checked_add(1)!=Some(send.sequence) {break(false,None);}
                    send_sequence=send.sequence;
                    let attempt=send.attempt;
                    if sending_poll.is_none() && sharing_content.is_none() && voting.is_none()
                        && changing_member.is_none() && let Some(proof)=routes.prepare(account,&client,send) {
                        let frame=Frame::SendPrepared{attempt,peer:proof.peer,key:proof.key,capsule:proof.capsule.clone()};
                        if frame.write(&mut output).is_err(){break(false,None);}
                        prepared_text=Some(proof);
                    } else if (Frame::SendResult{attempt,outcome:wire::SendOutcome::NotStarted})
                        .write(&mut output).is_err(){break(false,None);}
                }
                Some(Control::Dispatch{attempt,key})=>{
                    let Some(proof)=prepared_text.take() else{break(false,None);};
                    if !linked||sending.is_some()||attempt!=proof.attempt||key!=proof.key{
                        break(false,None);
                    }
                    let routes=routes.clone();
                    let client=client.clone();
                    let receipts = receipt_updates.clone();
                    let book = group_receipts.clone();
                    sending=Some((attempt,tokio::spawn(async move{routes.submit(client,proof,&receipts,&book).await})));
                }
                Some(Control::Discard{attempt})=>{
                    if prepared_text.as_ref().is_some_and(|held|held.attempt==attempt) {
                        prepared_text=None;
                    }
                }
                Some(Control::ReadContactCard(query)) => {
                    if !linked || account_scope!=Some(query.notice.account)
                        || contact_card_sequence.checked_add(1)!=Some(query.sequence) {
                        break(false,None);
                    }
                    contact_card_sequence=query.sequence;
                    let details=(awaiting_store.is_none() && intake.is_empty()
                        && group_details::connected(&client,&routes,query.notice.account))
                        .then(||contact_cards.reveal(query.notice)).flatten();
                    if Frame::ContactCardResult(wire::ContactCardReply{query,details}).write(&mut output).is_err() {
                        break(false,None);
                    }
                }
                Some(Control::ReviewMedia {request, media, purpose, group_author}) => {
                    let Some(account) = account_scope else { break (false,None); };
                    if !linked || media_request.checked_add(1) != Some(request) {
                        break (false,None);
                    }
                    media_request = request;
                    if let Some(old)=group_voice.take()
                        && (Frame::GroupVoiceVerdict{request:old.request,until_ns:None})
                            .write(&mut output).is_err()
                    {
                        break(false,None);
                    }
                    let removal_clear = !private_removal_disabled && !*removal_gap.borrow()
                        && private_removals.is_empty() && awaiting_store.is_none() && intake.is_empty();
                    let available = fetching.is_none() && client.is_logged_in()
                        && client.is_socket_connected() && routes.account_scope(&client) == Some(account)
                        && (purpose==wire::MediaPurpose::Save || (awaiting_store.is_none() && intake.is_empty()))
                        && media_cache.find(account,media,purpose,group_author).is_some_and(|capability| {
                            capability.scope_for(purpose).is_none_or(|scope| scope.current(&client,&routes)
                                && (!scope.tracks_private_removal() || removal_clear))
                        });
                    reviewed_media = available.then_some((request, account, media, purpose, group_author));
                    if (Frame::MediaReady{request,available}).write(&mut output).is_err() {
                        break (false,None);
                    }
                }
                Some(Control::FetchMedia {request}) => {
                    let Some((expected, account, media, purpose, group_author)) = reviewed_media.take() else {
                        break (false,None);
                    };
                    if !linked || request != expected || fetching.is_some() {
                        break (false,None);
                    }
                    let removal_clear = !private_removal_disabled && !*removal_gap.borrow()
                        && private_removals.is_empty() && awaiting_store.is_none() && intake.is_empty();
                    if (purpose==wire::MediaPurpose::Save || (awaiting_store.is_none() && intake.is_empty()))
                        && media_cache.find(account,media,purpose,group_author).is_some_and(|candidate| {
                            candidate.scope_for(purpose).is_none_or(|scope| scope.current(&client,&routes)
                                && (!scope.tracks_private_removal() || removal_clear))
                        })
                        && let Some(capability)=media_cache.take(account,media,purpose,group_author)
                    {
                        let scope=capability.scope_for(purpose);
                        fetching=Some((request,scope,tokio::spawn(capability.fetch(client.clone(),routes.clone(),scope))));
                    } else if (Frame::MediaData{request,data:None}).write(&mut output).is_err() {
                        break (false,None);
                    }
                }
                Some(Control::RetireGroupVoice{request}) => {
                    if group_voice.as_ref().is_some_and(|grant|grant.request==request) {
                        group_voice=None;
                    }
                    if let Some((running,Some(scope),fetch))=fetching.as_ref()
                        && *running==request && scope.group_voice().is_some()
                    {
                        fetch.abort();
                    }
                }
                Some(Control::AuthorizeGroupVoice{request}) => {
                    let until_ns=if linked && gate.0.load(SeqCst)==LINKED
                        && !private_removal_disabled && !*removal_gap.borrow()
                        && private_removals.is_empty() && intake.is_empty() && awaiting_store.is_none()
                        && let Some(grant)=group_voice.as_mut()
                        && grant.request==request && grant.output_until.is_none()
                        && media_cache.protected_live(grant.scope,&client,&routes)
                        && let Some(claim)=grant.scope.group_voice()
                        && let Some(until)=wire::boot_ns().and_then(|n| n.checked_add(wire::GROUP_VOICE_OUTPUT_NS))
                    {
                        let until=until.min(claim.until_ns);
                        grant.output_until=Some(until);
                        Some(until)
                    } else {
                        if group_voice.as_ref().is_some_and(|grant|grant.request==request) {
                            group_voice=None;
                        }
                        None
                    };
                    if (Frame::GroupVoiceVerdict{request,until_ns}).write(&mut output).is_err() {
                        break(false,None);
                    }
                }
                None => break (false, None),
            },
            done=async{(&mut changing_member.as_mut().expect("armed membership change").4).await},
                if changing_member.is_some()=>{
                let (sequence,scope,peer,change,_)=changing_member.take().expect("completed membership change");
                let outcome=done.unwrap_or(wire::GroupMemberOutcome::Unknown);
                if (Frame::GroupMemberResult{sequence,scope,peer,change,outcome}).write(&mut output).is_err(){break(false,None);}
            },
            done=async{(&mut creating_group.as_mut().expect("armed group create").2).await},
                if creating_group.is_some()=>{
                let (sequence,scope,_)=creating_group.take().expect("completed group creation");
                let outcome=done.unwrap_or(wire::GroupCreateOutcome::Unknown);
                if (Frame::GroupCreateResult{sequence,scope,outcome}).write(&mut output).is_err(){break(false,None);}
            },
            done=async{(&mut leaving_group.as_mut().expect("armed group leave").2).await},
                if leaving_group.is_some()=>{
                let (sequence,peer,_)=leaving_group.take().expect("completed group leave");
                let outcome=done.unwrap_or(wire::GroupLeaveOutcome::Unknown);
                if (Frame::GroupLeaveResult{sequence,peer,outcome}).write(&mut output).is_err(){break(false,None);}
            },
            done=async{(&mut removing_for_me.as_mut().expect("armed private removal").2).await},
                if removing_for_me.is_some()=>{
                let (sequence,_,_)=removing_for_me.take().expect("completed private removal");
                let outcome=done.unwrap_or(wire::SendOutcome::Unknown);
                if (Frame::DirectRemovalResult{sequence,outcome}).write(&mut output).is_err(){break(false,None);}
            },
            done = async { (&mut changing_group_property.as_mut().expect("armed group property").2).await }, if changing_group_property.is_some() => {
                let (sequence,peer,_)=changing_group_property.take().expect("completed group property");
                let outcome=done.unwrap_or(wire::GroupPropertyOutcome::Unknown);
                if (Frame::GroupPropertyResult{sequence,peer,outcome}).write(&mut output).is_err(){break(false,None);}
            },
            done=async{(&mut reading_group_invite.as_mut().expect("armed group invite read").3).await},
                if reading_group_invite.is_some()=>{
                let (sequence,scope,peer,_)=reading_group_invite.take().expect("completed group invite read");
                let invite=done.ok().flatten().filter(|invite| invite.live()
                    && group_details::connected(&client,&routes,scope));
                if (Frame::GroupInvite{sequence,scope,peer,invite}).write(&mut output).is_err(){break(false,None);}
            },
            done=async{(&mut reading_group_join_requests.as_mut().expect("armed join requests read").3).await},
                if reading_group_join_requests.is_some()=>{
                let (sequence,scope,peer,_)=reading_group_join_requests.take().expect("completed join requests read");
                let mut outcome=done.unwrap_or(wire::GroupJoinRequestsOutcome::Unavailable);
                if !group_details::connected(&client,&routes,scope)
                    || matches!(&outcome,wire::GroupJoinRequestsOutcome::Snapshot{until_ns,..}
                        if wire::join_requests_remaining(*until_ns).is_none()) {
                    outcome=wire::GroupJoinRequestsOutcome::Unavailable;
                }
                if Frame::GroupJoinRequests(wire::GroupJoinRequestsReply{sequence,scope,peer,outcome})
                    .write(&mut output).is_err(){break(false,None);}
            },
            done = async { (&mut reading_group.as_mut().expect("armed group detail").2).await }, if reading_group.is_some() => {
                let (sequence,peer,_)=reading_group.take().expect("completed group detail");
                let view=done.ok().flatten();
                if (Frame::GroupInfo{sequence,peer,view}).write(&mut output).is_err(){break(false,None);}
            },
            done=async{(&mut reading_privacy.as_mut().expect("armed account privacy read").1).await},
                if reading_privacy.is_some()=>{
                let (query,_)=reading_privacy.take().expect("completed account privacy read");
                let checked=done.ok().flatten().filter(|_| {
                    group_details::connected(&client,&routes,query.scope)
                });
                let result=match (query.kind,checked) {
                    (wire::ReadPrivacyKind::Receipts,Some(read_privacy::Checked::Receipts(observed)))
                        if observed.remaining().is_some() => {
                        let access=read_privacy::edit_access(&routes,leave_store.as_deref(),query.scope);
                        if access==wire::ReadPrivacyAccess::Available {
                            read_privacy_offer=Some((query,observed));
                        }
                        wire::ReadPrivacyResult::Receipts {observed,access}
                    }
                    (wire::ReadPrivacyKind::LastSeenOnline,Some(read_privacy::Checked::Visibility(observed)))
                        if gate.0.load(SeqCst)==LINKED && account_scope==Some(query.scope)
                            && held.verify_cwd().is_ok() && observed.remaining().is_some() => {
                        // Read-only projection: no receipt edit offer or store write.
                        wire::ReadPrivacyResult::Visibility(observed)
                    }
                    _=>wire::ReadPrivacyResult::Unavailable,
                };
                if Frame::OwnReadPrivacy(wire::ReadPrivacyReply {query,result})
                    .write(&mut output).is_err() { break(false,None); }
            },
            done=async{(&mut changing_read_privacy.as_mut().expect("armed account privacy change").1).await},
                if changing_read_privacy.is_some()=>{
                let (command,_)=changing_read_privacy.take().expect("completed account privacy change");
                let mut outcome=done.unwrap_or(wire::ReadPrivacyChangeOutcome::Unknown);
                if matches!(&outcome,wire::ReadPrivacyChangeOutcome::Observed(observed)
                    if observed.remaining().is_none() || !group_details::connected(&client,&routes,command.scope))
                {
                    outcome=wire::ReadPrivacyChangeOutcome::Unknown;
                }
                if Frame::OwnReadPrivacyChanged(wire::ReadPrivacyChangeReply{command,outcome})
                    .write(&mut output).is_err() {break(false,None);}
            },
            done=async{(&mut sharing_content.as_mut().expect("armed content share").task).await},
                if sharing_content.is_some()=>{
                let ShareSubmission{ticket,..}=sharing_content.take().expect("completed content share");
                let outcome=done.unwrap_or(wire::SendOutcome::Unknown);
                if Frame::ContentShareResult(wire::ContentShareReply{ticket,outcome})
                    .write(&mut output).is_err(){break(false,None);}
            },
            done=async{(&mut changing_display_name.as_mut().expect("armed display-name request").1).await},
                if changing_display_name.is_some()=>{
                let (ticket,_)=changing_display_name.take().expect("completed display-name request");
                let outcome=if gate.0.load(SeqCst)==LINKED
                    && group_details::connected(&client,&routes,ticket.scope) {
                    done.unwrap_or(wire::DisplayNameOutcome::Unknown)
                } else {
                    wire::DisplayNameOutcome::Unknown
                };
                if Frame::OwnDisplayName(wire::DisplayNameReply{ticket,outcome}).write(&mut output).is_err(){
                    break(false,None);
                }
            },
            done=async{(&mut changing_about.as_mut().expect("armed About request").3).await},
                if changing_about.is_some()=>{
                let (sequence,scope,kind,_)=changing_about.take().expect("completed About request");
                let outcome=done.unwrap_or(wire::AboutOutcome::Unknown);
                if (Frame::AboutResult{sequence,scope,kind,outcome}).write(&mut output).is_err(){break(false,None);}
            },
            done = async { (&mut reading_contact_about.as_mut().expect("armed contact About read").1).await },
                if reading_contact_about.is_some() => {
                let (ticket, _) = reading_contact_about.take().expect("completed contact About read");
                let snapshot = done.ok().flatten().filter(|result|
                    gate.0.load(SeqCst) == LINKED && account_scope == Some(ticket.account)
                        && held.verify_cwd().is_ok()
                        && group_details::connected(&client, &routes, ticket.account)
                        && result.remaining().is_some());
                if Frame::ContactAbout(wire::ContactAboutReply { ticket, snapshot })
                    .write(&mut output).is_err() {
                    break(false,None);
                }
            },
            done = async { (&mut reading_device_inventory.as_mut().expect("armed inventory read").2).await },
                if reading_device_inventory.is_some()=>{
                let (query,device,_)=reading_device_inventory.take().expect("completed inventory read");
                let snapshot = done.ok().flatten().filter(|snapshot|
                    gate.0.load(SeqCst)==LINKED && account_scope==Some(query.scope)
                        && held.verify_cwd().is_ok()
                        && device_inventory::current(&client,&routes,query.scope).as_ref()==Some(&device)
                        && snapshot.remaining().is_some());
                if Frame::DeviceInventory(wire::DeviceInventoryReply { query, snapshot })
                    .write(&mut output).is_err() {break(false,None);}
            },
            done=async{(&mut reading_blocked_contacts.as_mut().expect("armed blocked contacts read").1).await},
                if reading_blocked_contacts.is_some()=>{
                let (query,_)=reading_blocked_contacts.take().expect("completed blocked contacts read");
                let mut outcome=done.unwrap_or(wire::BlockedContactsOutcome::Unavailable);
                if gate.0.load(SeqCst)!=LINKED || contacts_disabled || *contact_gap.borrow()
                    || held.verify_cwd().is_err() || !group_details::connected(&client,&routes,query.scope)
                    || matches!(&outcome,wire::BlockedContactsOutcome::Observed(view)
                        if wire::blocked_contacts_remaining(view.until_ns).is_none()) {
                    outcome=wire::BlockedContactsOutcome::Unavailable;
                }
                echo_blocks.observe(&outcome);
                if Frame::BlockedContacts(wire::BlockedContactsReply{query,outcome})
                    .write(&mut output).is_err(){break(false,None);}
            },
            done = async { (&mut blocking_contact.as_mut().expect("armed contact privacy request").3).await },
                if blocking_contact.is_some()=>{
                let (sequence,peer,action,_)=blocking_contact.take().expect("completed contact privacy request");
                let outcome=done.unwrap_or(wire::ContactBlockOutcome::Unknown);
                if matches!(action, wire::ContactBlockAction::Block)
                    && matches!(outcome, wire::ContactBlockOutcome::Acknowledged) {
                    echo_blocks.remember(peer);
                }
                if (Frame::ContactBlockResult{sequence,peer,action,outcome}).write(&mut output).is_err(){
                    break(false,None);
                }
            },
            done = async { (&mut mutating_own.as_mut().expect("armed mutation").2).await },
                if mutating_own.is_some() => {
                let (sequence, _, _) = mutating_own.take().expect("completed mutation");
                let outcome = done.unwrap_or(wire::SendOutcome::Unknown);
                if (Frame::OwnMutationResult { sequence, outcome }).write(&mut output).is_err() {
                    break (false,None);
                }
            },
            done=async{(&mut looking_up_phone.as_mut().expect("armed phone lookup").2).await},
                if looking_up_phone.is_some()=>{
                let (sequence,scope,_)=looking_up_phone.take().expect("completed phone lookup");
                let outcome=done.unwrap_or(wire::PhoneOutcome::Unavailable);
                if (Frame::PhoneLookup{sequence,scope,outcome}).write(&mut output).is_err(){
                    break(false,None);
                }
            },
            done=async { (&mut sharing_read.as_mut().expect("armed read receipt").1).await },
                if sharing_read.is_some() => {
                let (sequence,_)=sharing_read.take().expect("completed read receipt");
                let outcome=done.unwrap_or(wire::SendOutcome::Unknown);
                if (Frame::ReadReceiptResult{sequence,outcome}).write(&mut output).is_err(){
                    break(false,None);
                }
            },
            done = async { (&mut outbound_message_action.as_mut().expect("armed message action").1).await },
                if outbound_message_action.is_some() => {
                let (sequence, _) = outbound_message_action.take().expect("completed message action");
                pinning_own_direct = false;
                let outcome = done.unwrap_or(wire::SendOutcome::Unknown);
                if (Frame::MessageActionResult { sequence, outcome }).write(&mut output).is_err() {
                    break (false,None);
                }
            },
            done = async { (&mut modifying_star.as_mut().expect("armed star").2).await },
                if modifying_star.is_some() => {
                let (sequence, _, _) = modifying_star.take().expect("completed star");
                modifying_own_direct_star = false;
                let outcome = done.unwrap_or(wire::SettingOutcome::Unknown);
                for (scope, row) in star_cleanup.drain(..) {
                    if Some(scope) == account_scope && !stars_disabled && !*star_gap.borrow()
                        && let Some(store) = leave_store.as_deref()
                    {
                        message_star::committed(store, &routes, scope, row);
                    }
                }
                if (Frame::MessageStarResult { sequence, outcome }).write(&mut output).is_err() {
                    break (false,None);
                }
            },
            done = async { (&mut modifying_setting.as_mut().expect("armed setting").1).await },
                if modifying_setting.is_some() => {
                let (sequence, _) = modifying_setting.take().expect("completed setting");
                let outcome = done.unwrap_or(wire::SettingOutcome::Unknown);
                if (Frame::SettingResult { sequence, outcome }).write(&mut output).is_err() {
                    break (false,None);
                }
            },
            done=async{(&mut sending_poll.as_mut().expect("armed poll").task).await},
                if sending_poll.is_some()=>{
                let PollSubmission{sequence,peer,..}=sending_poll.take().expect("completed poll");
                let outcome=done.unwrap_or(wire::SendOutcome::Unknown);
                if (Frame::PollPublishResult{sequence,peer,outcome}).write(&mut output).is_err(){break(false,None);}
            },
            done = async { (&mut sending.as_mut().expect("armed send").1).await }, if sending.is_some() => {
                let (attempt, _) = sending.take().expect("completed send");
                let outcome = done.unwrap_or(wire::SendOutcome::Unknown);
                if (Frame::SendResult { attempt, outcome }).write(&mut output).is_err() {
                    break (false, None);
                }
            },
            done = async { (&mut fetching.as_mut().expect("armed download").2).await }, if fetching.is_some() => {
                let (request, preview, _) = fetching.take().expect("completed download");
                let data = done.ok().flatten().filter(|_| preview.is_none_or(|scope|
                    !scope.tracks_private_removal() || (media_cache.protected_live(scope,&client,&routes)
                        && !private_removal_disabled && !*removal_gap.borrow()
                        && private_removals.is_empty() && intake.is_empty() && awaiting_store.is_none())));
                if data.is_some() && let Some(scope)=preview && scope.group_voice().is_some() {
                    group_voice=Some(GroupVoice{request,scope,output_until:None});
                }
                if (Frame::MediaData{request,data}).write(&mut output).is_err() {
                    break (false,None);
                }
            },
            done=async{(&mut voting.as_mut().expect("armed poll vote").1).await},
                if voting.is_some()=>{
                let (mut reply,_)=voting.take().expect("completed poll vote");
                reply.outcome=done.unwrap_or(wire::PollVoteOutcome::Unknown);
                if Frame::PollVoteResult(reply).write(&mut output).is_err(){break(false,None);}
            },
            _ = media_prune.tick() => {
                media_cache.prune();
                vote_cache.prune();
                contact_cards.prune();
            },
            _ = activity_tick.tick(), if linked => {
                if matches!(chat_activity.has_changed(), Ok(true))
                    && let Some(scope) = account_scope
                    && let Some(now) = wire::boot_ns()
                {
                    let rows = chat_activity.borrow_and_update().live(scope,now);
                    if (Frame::Activity{scope,rows}).write(&mut output).is_err() { break (false,None); }
                }
            },
            changed = contact_gap.changed(), if linked && !contacts_disabled => {
                if changed.is_err() || *contact_gap.borrow_and_update() {
                    contacts_disabled = true;
                    if Frame::ContactsIncomplete.write(&mut output).is_err() {
                        break (false,None);
                    }
                }
            },
            next = contacts.recv(), if linked && !contacts_disabled && contacts_waiting.is_none() => {
                let Some(scope) = account_scope else { break (false,None); };
                let Some(next) = next else { break (false,None); };
                if next.scope != scope {
                    contacts_disabled = true;
                    if Frame::ContactsIncomplete.write(&mut output).is_err() { break (false,None); }
                    continue;
                }
                let mut rows = vec![next.contact];
                while rows.len() < wire::MAX_CONTACT_CHANGES {
                    let Ok(next) = contacts.try_recv() else { break; };
                    if next.scope != scope {
                        contacts_disabled = true;
                        break;
                    }
                    rows.push(next.contact);
                }
                if contacts_disabled {
                    if Frame::ContactsIncomplete.write(&mut output).is_err() { break (false,None); }
                    continue;
                }
                let Some(batch) = contact_sequence.checked_add(1) else { break (false,None); };
                contact_sequence = batch;
                if (Frame::ContactBatch { batch, rows }).write(&mut output).is_err() {
                    break (false,None);
                }
                contacts_waiting = Some(batch);
            },
            changed = inbox_gap.changed(), if linked && !inbox_disabled => {
                if changed.is_err() || *inbox_gap.borrow_and_update() {
                    inbox_disabled = true;
                    if Frame::ObservedInboxIncomplete.write(&mut output).is_err() {
                        break (false, None);
                    }
                }
            },
            next = inbox_observations.recv(), if linked && !inbox_disabled && inbox_waiting.is_none() => {
                let Some(scope) = account_scope else { break (false, None); };
                let Some(first) = next else { break (false, None); };
                let mut rows = vec![first.change];
                inbox_disabled = first.scope != scope;
                while !inbox_disabled && rows.len() < wire::MAX_INBOX_CHANGES {
                    let Ok(item) = inbox_observations.try_recv() else { break; };
                    inbox_disabled = item.scope != scope;
                    rows.push(item.change);
                }
                if inbox_disabled {
                    if Frame::ObservedInboxIncomplete.write(&mut output).is_err() { break (false, None); }
                    continue;
                }
                let Some(batch) = inbox_sequence.checked_add(1) else { break (false, None); };
                inbox_sequence = batch;
                if (Frame::ObservedInboxBatch { batch, rows }).write(&mut output).is_err() {
                    break (false, None);
                }
                inbox_waiting = Some(batch);
            },
            changed = star_gap.changed(), if linked && !stars_disabled => {
                if changed.is_err() || *star_gap.borrow_and_update() {
                    stars_disabled = true;
                    routes.group_stars.pause();
                    if Frame::StarsIncomplete.write(&mut output).is_err() {
                        break (false, None);
                    }
                }
            },
            next = star_observations.recv(), if linked && !stars_disabled && stars_waiting.is_none() => {
                let Some(scope) = account_scope else { break (false, None); };
                let Some(first) = next else { break (false, None); };
                let mut rows = vec![first.change];
                stars_disabled = first.scope != scope;
                while !stars_disabled && rows.len() < wire::MAX_STAR_CHANGES {
                    let Ok(item) = star_observations.try_recv() else { break; };
                    stars_disabled = item.scope != scope;
                    rows.push(item.change);
                }
                if stars_disabled {
                    routes.group_stars.pause();
                    if Frame::StarsIncomplete.write(&mut output).is_err() { break (false, None); }
                    continue;
                }
                let Some(batch) = stars_sequence.checked_add(1) else { break (false, None); };
                stars_sequence = batch;
                if (Frame::StarBatch { batch, rows: rows.clone() }).write(&mut output).is_err() {
                    break (false, None);
                }
                stars_waiting = Some((batch, scope, rows));
            },
            next=observations.recv(), if linked && !group_facts_disabled && groups_waiting.is_none()=>{
                let Some(scope)=account_scope else {break(false,None);};
                let Some(first)=next else {break(false,None);};
                if first.scope!=scope {continue;}
                let mut rows=vec![first.change];
                while rows.len()<wire::MAX_GROUP_CHANGES {
                    let Ok(item)=observations.try_recv() else {break;};
                    if item.scope==scope {rows.push(item.change);}
                }
                let Some(batch)=groups_sequence.checked_add(1) else {break(false,None);};
                groups_sequence=batch;
                if (Frame::GroupBatch{batch,rows}).write(&mut output).is_err(){break(false,None);}
                groups_waiting=Some(batch);
            },
            next=receipts.recv(), if linked=>{
                let Some(scope)=account_scope else{break(false,None);};
                let Some(next)=next else{break(false,None);};
                if next.scope!=scope {continue;}
                let mut rows=vec![next.receipt];
                while rows.len()<wire::MAX_RECEIPTS {
                    let Ok(update)=receipts.try_recv() else{break;};
                    if update.scope==scope{rows.push(update.receipt);}
                }
                if Frame::Receipts(rows).write(&mut output).is_err(){break(false,None);}
            },
            gap=removal_gap.changed(), if linked && !private_removal_disabled=>{
                if gap.is_err() || *removal_gap.borrow_and_update() {
                    private_removal_disabled=true;
                    media_cache.withhold_private_media();
                    if let Some((_,Some(scope),task))=fetching.as_ref() && scope.tracks_private_removal() {
                        task.abort();
                    }
                    if Frame::PrivateRemovalsIncomplete.write(&mut output).is_err(){break(false,None);}
                }
            },
            observed=private_removals.recv(), if linked && awaiting_store.is_none()=>{
                let Some(observed)=observed else {break(false,None);};
                let Some(account)=account_scope else {break(false,None);};
                if observed.account!=account || !group_details::connected(&client,&routes,account) {
                    continue;
                }
                let mut changes=vec![observed.change];
                while changes.len()<wire::MAX_BATCH {
                    let Ok(observed)=private_removals.try_recv() else {break;};
                    if observed.account==account {changes.push(observed.change);}
                }
                let Some(next)=batch_number.checked_add(1) else {break(false,None);};
                batch_number=next;
                media_cache.revoke_media(account,&changes);
                if let Some((_,Some(scope),task))=fetching.as_ref() && scope.revoked(account,&changes) {
                    task.abort();
                }
                if (Frame::Inbound{batch:next,rows:Vec::new(),reactions:Vec::new(),events:changes})
                    .write(&mut output).is_err(){break(false,None);}
                // The pin already applies the authenticated sync action. The
                // separate Studio write receives no synthetic SDK-hook waiter.
                awaiting_store=Some((next,None,Vec::new(),Vec::new(),Vec::new()));
            },
            pending = intake.recv(), if awaiting_store.is_none() => {
                let Some(text::PendingBatch { account, mut rows, reactions, events, mut candidates, voting: mut vote_candidates, mut cards, mentions, durable }) = pending else {
                    break (false, Some(Frame::StoragePaused));
                };
                if durable.is_closed() { continue; }
                if !matches!(gate.0.load(SeqCst), REAUTH | RESUME | LINKED)
                    || !client.is_logged_in() || !client.is_socket_connected()
                    || routes.account_scope(&client) != Some(account)
                    || account_scope.is_some_and(|known| known != account)
                {
                    let _ = durable.send(false);
                    break (false, Some(Frame::Failed));
                }
                // Only a still-current existing Group Details attestation
                // can promote an observed mention. Losing that attestation
                // never discards or delays the ordinary incoming text.
                if !mentions.is_empty()
                    && linked && account_scope==Some(account) && gate.0.load(SeqCst)==LINKED
                    && held.verify_cwd().is_ok()
                {
                    for (index, proof) in mentions {
                        if let Some(row)=rows.get_mut(index)
                            && !leaving_group.as_ref().is_some_and(|(_,peer,_)| *peer==row.peer)
                            && !changing_member.as_ref().is_some_and(|(_,_,peer,_,_)| *peer==row.peer)
                            && !changing_group_property.as_ref().is_some_and(|(_,peer,_)| *peer==row.peer)
                            && proof.current(&client,&routes,account,row)
                        {
                            row.mentioned_you=true;
                        }
                    }
                }
                let pending_block = blocking_contact.as_ref().and_then(|(_, peer, action, _)| {
                    matches!(action, wire::ContactBlockAction::Block).then_some(*peer)
                });
                rows.retain(|row| row.direct_echo.is_none_or(|echo| {
                    linked && account_scope==Some(account) && !echo_blocks.refuses(row, echo, pending_block)
                }));
                rows.retain(|row| row.group_echo.is_none_or(|echo| {
                    linked && account_scope==Some(account) && gate.0.load(SeqCst)==LINKED
                        && held.verify_cwd().is_ok()
                        && !leaving_group.as_ref().is_some_and(|(_,peer,_)| *peer==row.peer)
                        && !changing_member.as_ref().is_some_and(|(_,_,peer,_,_)| *peer==row.peer)
                        && !changing_group_property.as_ref().is_some_and(|(_,peer,_)| *peer==row.peer)
                        && routes.group_echo.allows(account,row.peer,echo,row.at_ms)
                }));
                // Contact-only data is transient. It neither needs nor causes
                // any Studio write, transport setup, or background replay.
                if !linked {
                    cards.clear();
                }
                if rows.is_empty() && reactions.is_empty() && events.is_empty() {
                    let visible=linked && account_scope==Some(account);
                    if visible && contact_cards.publish(cards,&mut output).is_err() {break(false,None);}
                    let _=durable.send(true);
                    continue;
                }
                if account_scope.is_none() {
                    // Do not flush or wait for full SDK readiness before
                    // accepting the batch on which its own readiness depends.
                    let recorded = tokio::select! {
                        biased;
                        _ = &mut closed => break (false, None),
                        _ = &mut deadline => break (false, Some(Frame::TimedOut)),
                        result = saved_link(&store, &client, phone.as_deref()) => matches!(result, Ok(Some(_))),
                    };
                    if !recorded || held.verify_cwd().is_err()
                        || routes.account_scope(&client) != Some(account)
                        || !client.is_logged_in() || !client.is_socket_connected()
                    {
                        let _ = durable.send(false);
                        break (false, Some(Frame::Failed));
                    }
                    if Frame::Capturing(account).write(&mut output).is_err() {
                        break (false, None);
                    }
                    account_scope = Some(account);
                }
                let Some(next) = batch_number.checked_add(1) else {
                    break (false, Some(Frame::StoragePaused));
                };
                batch_number = next;
                let revoked = |target| poll_vote::invalidated(target, account, &events);
                vote_cache.revoke(&revoked);
                media_cache.revoke_media(account, &events);
                // Startup backlog can still save metadata, but must not mint playback.
                if !linked || gate.0.load(SeqCst)!=LINKED || private_removal_disabled || *removal_gap.borrow() {
                    for candidate in &mut candidates {
                        candidate.withhold_voice();
                    }
                }
                contact_cards.revoke(account,&events);
                if let Some((_,Some(preview),task))=fetching.as_ref() && preview.revoked(account,&events) {
                    task.abort();
                }
                vote_candidates.retain(|item| !revoked(item.target()));
                if reviewed_vote.as_ref().is_some_and(|(target,_)|revoked(*target)) {
                    reviewed_vote = None;
                }
                if let Some((reply, task)) = voting.as_ref() && revoked(reply.target) {
                    task.abort(); // even an admitted socket write stays unknown
                }
                if (Frame::Inbound { batch: next, rows, reactions, events }).write(&mut output).is_err() {
                    break (false, None);
                }
                awaiting_store = Some((next, Some(durable), candidates, vote_candidates, cards));
            },
            event = events.changed() => {
                if event.is_err() {
                    break (false, Some(Frame::Failed));
                }
                let update = events.borrow_and_update().clone();
                if matches!(update, Update::Linked) {
                    let verify = async {
                        client.persistence_manager().flush().await?;
                        held.verify_cwd()?;
                        saved_link(&store, &client, phone.as_deref()).await
                    };
                    let persisted = tokio::select! {
                        biased;
                        _ = &mut closed => break (false, None),
                        _ = &mut deadline => break (false, Some(Frame::TimedOut)),
                        result = verify => result.ok().flatten(),
                    };
                    let Some(persisted) = persisted else {break (false, Some(Frame::Failed));};
                    if !client.is_logged_in() || !client.is_socket_connected() {
                        break (false, Some(Frame::Failed));
                    }
                    let Some(account) = routes.account_scope(&client) else {
                        break (false, Some(Frame::Failed));
                    };
                    if account_scope.is_some_and(|known| known != account) {
                        break (false, Some(Frame::Failed));
                    }
                    unlink_offer=unlink::Offer::current(&client);
                    if (Frame::Linked{
                        scope:account,
                        own_direct_reactor:routes.own_direct_reactor(&account),
                        self_chat_route: routes.self_chat_offer(&client, &account),
                        unlink_ticket:unlink_offer.as_ref().map(|offer|offer.ticket),
                    }).write(&mut output).is_err() {
                        break (false, None);
                    }
                    account_scope = Some(account);
                    linked = true;
                    removal_witness = device_removal::Witness::capture(&client,&routes,store.id,persisted);
                    call_ready.send_replace(call_observations::Ready::current(account));
                    pin_ready.send_replace(pin_observations::Ready::current(account));
                    wallpaper_ready.send_replace(shared_wallpaper::Ready::current(account));
                    timer_ready.send_replace(direct_timer::Ready::current(account));
                } else if let Some(frame) = update.frame() {
                    if matches!(frame, Frame::ReconnectRefused | Frame::Failed | Frame::PhonePairEnded(_)) {
                        break (false, Some(frame));
                    }
                    if frame.write(&mut output).is_err() {
                        break (false, None);
                    }
                }
            },
            Ok(())=wallpaper_updates.changed(), if linked => {
                let Some(scope)=account_scope else { continue };
                if gate.0.load(SeqCst)==LINKED && group_details::connected(&client,&routes,scope)
                    && held.verify_cwd().is_ok()
                {
                    let rows=wallpaper_updates.borrow_and_update().for_account(scope);
                    if (Frame::SharedWallpapers { scope, rows }).write(&mut output).is_err() {
                        break(false,None);
                    }
                }
            },
            Ok(())=timer_updates.changed(), if linked => {
                let Some(scope) = account_scope else { continue; };
                if gate.0.load(SeqCst) == LINKED && group_details::connected(&client,&routes,scope)
                    && held.verify_cwd().is_ok()
                {
                    let rows = timer_updates.borrow_and_update().for_account(scope);
                    if (Frame::DirectTimers { scope, rows }).write(&mut output).is_err() {
                        break (false, None);
                    }
                }
            },
            Ok(())=pin_updates.changed(), if linked => {
                let Some(scope) = account_scope else { continue; };
                if gate.0.load(SeqCst)==LINKED && group_details::connected(&client,&routes,scope)
                    && held.verify_cwd().is_ok() {
                    let rows = pin_updates.borrow_and_update().for_account(scope,&routes);
                    if (Frame::OwnPinObservations { scope, rows }).write(&mut output).is_err() {
                        break(false,None);
                    }
                }
            },
            Some(call)=call_observations.recv(), if linked => {
                if account_scope==Some(call.account) && gate.0.load(SeqCst)==LINKED
                    && group_details::connected(&client,&routes,call.account)
                    && held.verify_cwd().is_ok()
                    && Frame::CallObserved(call).write(&mut output).is_err() {
                    break(false,None);
                }
            },
        }
    };
    drop(awaiting_store);
    if let Some((_, send)) = sending {
        send.abort();
    }
    if let Some((_, task)) = modifying_setting {
        task.abort();
    }
    if let Some((_, _, task)) = modifying_star {
        task.abort();
    }
    if let Some((_, _, _, _, task)) = changing_member {
        task.abort();
    }
    if let Some((_, _, task)) = creating_group {
        task.abort();
    }
    if let Some((_, _, task)) = leaving_group {
        task.abort();
    }
    if let Some((_, _, task)) = changing_group_property {
        task.abort();
    }
    if let Some((_, _, task)) = reading_group {
        task.abort();
    }
    if let Some((_, _, _, task)) = reading_group_invite {
        task.abort();
    }
    if let Some((_, _, _, task)) = reading_group_join_requests {
        task.abort();
    }
    if let Some((_, _, task)) = removing_for_me {
        task.abort();
    }
    if let Some((_, task)) = voting {
        task.abort();
    }
    if let Some(ShareSubmission { task, .. }) = sharing_content {
        task.abort();
    }
    if let Some(poll) = sending_poll {
        poll.task.abort();
    }
    if let Some((_, task)) = reading_privacy {
        task.abort();
    }
    if let Some((_, task)) = changing_read_privacy {
        task.abort();
    }
    if let Some((_, task)) = changing_display_name {
        task.abort();
    }
    if let Some((_, _, _, task)) = changing_about {
        task.abort();
    }
    if let Some((_, task)) = reading_contact_about {
        task.abort();
    }
    if let Some((_, _, task)) = reading_device_inventory {
        task.abort();
    }
    if let Some((_, task)) = reading_blocked_contacts {
        task.abort();
    }
    if let Some((_, _, _, task)) = blocking_contact {
        task.abort();
    }
    if let Some((_, _, task)) = mutating_own {
        task.abort();
    }
    if let Some((_, _, task)) = looking_up_phone {
        task.abort();
    }
    if let Some((_, task)) = sharing_read {
        task.abort();
    }
    if let Some((_, task)) = outbound_message_action {
        task.abort();
    }
    if let Some((_, _, fetch)) = fetching {
        fetch.abort();
    }
    if let (Some(witness), Some(proof), Some(Frame::LinkEnded(wire::LinkEnd::DeviceRemoved))) =
        (removal_witness, removal_proof, terminal.as_ref())
    {
        witness.record(proof, &client, &routes, &store, held).await;
    }
    if phone.is_some() && !linked && !client.is_logged_in() {
        // Drop an outstanding local approval opportunity before stopping, not
        // the account. A completed SDK pairing isn't a local unlink operation.
        client.set_auto_reconnect(false);
        if gate.advance(PAIR_ACTIVE, 0) {
            gate.1.store(false, SeqCst);
        }
        let _ = tokio::time::timeout(Duration::from_millis(250), client.cancel_pair_code()).await;
    }
    if finished {
        drop(worker);
        let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, client.shutdown()).await;
    } else {
        let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, worker.shutdown()).await;
    }
    if let Some(frame) = terminal {
        frame.write(&mut output)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match execute() {
        Ok(()) => ExitCode::SUCCESS,
        // SDK and OS failures never log identifiers, QR payloads or paths.
        Err(_) => ExitCode::FAILURE,
    }
}

fn execute() -> Result<(), Box<dyn std::error::Error>> {
    let input = io::stdin();
    if std::env::args_os().len() != 1 || input.is_terminal() || io::stdout().is_terminal() {
        return Err(io::Error::other("private Studio pipe required").into());
    }
    let Start { intent, binding } = Start::read(&mut input.lock())?;
    let held = WorkerStore::receive(io::stderr(), binding)?;
    held.enter()?;

    let (stop, closed) = oneshot::channel();
    let (write, controls) = mpsc::channel(2);
    // EOF or invalid input closes the explicit session; there is no retry.
    std::thread::Builder::new()
        .name("studio-link-control".into())
        .spawn(move || {
            let mut input = BufReader::new(input);
            while let Ok(control) = Control::read(&mut input) {
                if write.blocking_send(control).is_err() {
                    break;
                }
            }
            let _ = stop.send(());
        })?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let result = runtime.block_on(run(&held, intent, closed, controls));
    runtime.shutdown_timeout(SHUTDOWN_TIMEOUT);
    result
}
