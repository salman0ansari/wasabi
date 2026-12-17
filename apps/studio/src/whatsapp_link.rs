//! Opt-in desktop control for the separately built WhatsApp session process.
mod about;
mod blocked_contacts;
mod companion;
mod contact_about;
mod contact_block;
mod contact_card;
mod contacts;
mod content_share;
mod delete_for_me;
mod device_inventory;
mod download;
mod group_create;
mod group_info;
mod group_receipts;
mod notifications;
mod observed_inbox;
mod own_action;
mod own_clipboard;
mod own_display_name;
mod pair_phone;
mod phone_lookup;
mod poll_publish;
mod poll_vote;
pub(crate) mod protocol_store;
mod reaction_action;
mod reaction_details;
mod read_privacy;
mod read_receipt;
mod recent_calls;
mod saved_link_preview;
mod saved_location;
mod send_text;
mod shared_media;
mod shared_wallpaper;
pub(super) use shared_wallpaper::Choice as SharedWallpaperChoice;
mod star_action;
mod starred;
mod terminal_status;
mod unread;
pub(crate) mod wire;

use eframe::egui::{self, Color32, Context, Id, Key, Rect, Sense, Ui, vec2};
use std::{
    cell::Cell,
    fs::File,
    io::{self, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{
        AuthorizedText, LinkedChat, LinkedCommit,
        inbox_settings::{AuthorizedSetting, Setting},
    },
};

use crate::{durable_text::DurableText, model::Model};

use protocol_store::{Grant, LinkStoreState, Retirement, WorkspaceRoot};
use wire::{
    Attempt, Control, Frame, LinkIntent, LinkMode, PhoneCode, PhonePairEnd, Scope, SendOutcome,
    SendText, Start, Text, UnlinkOutcome,
};

static SESSION_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Default)]
enum Status {
    #[default]
    Starting,
    Qr {
        side: u16,
        expires: Instant,
        pixels: Arc<[u8]>,
    },
    PhoneCode(PhoneCode),
    PhoneCodeExpired,
    Authenticating,
    Capturing(Scope),
    Linked(Scope),
    Finished(ConnectionEnd),
    Unlinking,
    UnlinkDone(UnlinkOutcome),
    Stopping,
}

#[derive(Clone, Copy)]
enum ConnectionEnd {
    Failed,
    TimedOut,
    NoSavedLink,
    SavedLinkExists,
    ReconnectRefused,
    PhonePairEnded(PhonePairEnd),
    Ended,
    Observed(wire::LinkEnd),
    Stopped,
    StoragePaused,
}

impl ConnectionEnd {
    fn notice(self) -> &'static str {
        match self {
            Self::Failed => "Couldn’t confirm the connection.",
            Self::TimedOut => "The connection did not finish in time.",
            Self::NoSavedLink => "No usable saved link was found.",
            Self::SavedLinkExists => {
                "The private store already has a device record. It wasn’t replaced."
            }
            Self::ReconnectRefused => {
                "The saved link could not be resumed. Check Linked Devices on your phone before trying again."
            }
            Self::PhonePairEnded(PhonePairEnd::Unavailable) => {
                "A pairing code couldn’t be confirmed. No replacement was requested."
            }
            Self::PhonePairEnded(PhonePairEnd::Expired) => {
                "The pairing code expired or was withdrawn. No replacement was requested."
            }
            Self::PhonePairEnded(PhonePairEnd::BackOff(_)) => {
                "WhatsApp refused the code request and may be limiting requests. Wait before requesting another."
            }
            Self::PhonePairEnded(PhonePairEnd::AccountMismatch) => {
                "The account did not match the reviewed number. Check Linked Devices on your phone before reconnecting."
            }
            Self::Ended => "The local connection ended. It won’t reconnect by itself.",
            Self::Observed(end) => terminal_status::notice(end),
            Self::Stopped => "The connection was stopped locally.",
            Self::StoragePaused => {
                "Incoming data could not be confirmed as saved locally. The connection stopped."
            }
        }
    }
    fn show(self, ui: &mut egui::Ui) {
        ui.label(self.notice());
        if let Self::Observed(end) = self {
            terminal_status::details(ui, end);
        }
    }
}

#[derive(Clone, Copy)]
enum LaunchFailure {
    Companion,
    StoreOrStart,
}

impl LaunchFailure {
    fn notice(self) -> &'static str {
        match self {
            Self::Companion => {
                "The matching WhatsApp companion is unavailable. Install both programs from the same Wasabi Linux bundle."
            }
            Self::StoreOrStart => {
                "Couldn’t open this workspace’s private protocol store or start its companion process."
            }
        }
    }
}

pub(crate) struct ConnectionCaption {
    pub(crate) short: &'static str,
    pub(crate) description: &'static str,
    pub(crate) connected: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ComposeState {
    Ready,
    Offline,
    SessionChanging,
    OtherAccount,
    Busy,
    Archived,
    StorageUnavailable,
    SelfSendUnavailable,
}

impl ComposeState {
    pub(super) fn caption(self) -> &'static str {
        match self {
            Self::Ready => "WhatsApp · Connected",
            Self::Offline => "WhatsApp · Offline",
            Self::SessionChanging => "WhatsApp · Connection changing",
            Self::OtherAccount => "WhatsApp · Different account connected",
            Self::Busy => "WhatsApp · Waiting for an existing action",
            Self::Archived => "WhatsApp · Archived locally",
            Self::StorageUnavailable => "WhatsApp · Local storage unavailable",
            Self::SelfSendUnavailable => "WhatsApp · Your own chat is read-only on this link",
        }
    }

    pub(super) fn hint(self) -> Option<&'static str> {
        match self {
            Self::Ready => None,
            Self::Offline => Some(
                "Saved history stays available. Open the connection panel to reconnect explicitly.",
            ),
            Self::SessionChanging => {
                Some("You can review connection status without sending a message.")
            }
            Self::OtherAccount => Some("Writing requires the account that owns this saved chat."),
            Self::Busy => {
                Some("Wait for the existing action to finish. Nothing will be queued locally.")
            }
            Self::Archived => Some("Restore this chat from the local archive before writing."),
            Self::StorageUnavailable => {
                Some("Writing is unavailable until this workspace can be reopened safely.")
            }
            Self::SelfSendUnavailable => Some(
                "This link hasn’t proved an exact own-account address for sending. Saved text is still available.",
            ),
        }
    }

    pub(super) fn can_open_link(self) -> bool {
        matches!(
            self,
            Self::Offline | Self::OtherAccount | Self::SessionChanging
        )
    }
}

pub(super) fn fresh_link_activation(ctx: &Context, response: &egui::Response) -> bool {
    star_action::fresh_activation(ctx, response)
}

struct Reap(Child);

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct ReceivedBatch {
    scope: Scope,
    batch: u64,
    rows: Vec<Text>,
    reactions: Vec<wire::Reaction>,
    events: Vec<wire::Mutation>,
}

struct GroupFactsBatch {
    scope: Scope,
    sequence: u64,
    rows: Vec<wire::GroupChange>,
}

type GroupInviteReply = (u64, Scope, Scope, Option<wire::InviteLink>);

type GroupMemberReply = (
    u64,
    Scope,
    Scope,
    wire::GroupMemberChange,
    wire::GroupMemberOutcome,
);

enum TransmitReply {
    Prepared {
        attempt: Attempt,
        peer: Scope,
        key: Scope,
        capsule: Vec<u8>,
    },
    Done(Attempt, SendOutcome),
}

struct ReceiptBatch {
    scope: Scope,
    rows: Vec<wire::Receipt>,
}

struct Session {
    epoch: u64,
    intent: LinkMode,
    control: Option<SyncSender<Control>>,
    live: Arc<AtomicBool>,
    batches: Receiver<ReceivedBatch>,
    results: Receiver<TransmitReply>,
    downloads: Receiver<download::Reply>,
    download_sequence: u64,
    photo_watch: Arc<Mutex<Option<download::PhotoWatch>>>,
    #[cfg(feature = "voice-playback")]
    voice_watch: Arc<Mutex<Option<download::VoiceWatch>>>,
    receipt_rows: Receiver<ReceiptBatch>,
    call_rows: Receiver<wire::CallObservation>,
    own_pins: Arc<Mutex<Vec<wire::PinObservation>>>,
    contact_rows: Receiver<contacts::Batch>,
    contact_block_results: Receiver<(
        u64,
        Scope,
        wire::ContactBlockAction,
        wire::ContactBlockOutcome,
    )>,
    contact_block_sequence: Cell<u64>,
    contact_about_results: Receiver<wire::ContactAboutReply>,
    contact_about_sequence: Cell<u64>,
    device_inventory_results: Receiver<wire::DeviceInventoryReply>,
    device_inventory_sequence: Cell<u64>,
    blocked_contacts_results: Receiver<wire::BlockedContactsReply>,
    blocked_contacts_sequence: Cell<u64>,
    about_results: Receiver<(u64, Scope, wire::AboutKind, wire::AboutOutcome)>,
    about_sequence: Cell<u64>,
    display_name_results: Receiver<wire::DisplayNameReply>,
    display_name_sequence: Cell<u64>,
    reaction_actor_results: Receiver<wire::ReactionActorReply>,
    reaction_actor_sequence: Cell<u64>,
    read_privacy_results: Receiver<wire::ReadPrivacyReply>,
    read_privacy_sequence: Cell<u64>,
    change_read_privacy_results: Receiver<wire::ReadPrivacyChangeReply>,
    change_read_privacy_sequence: Cell<u64>,
    poll_publish_results: Receiver<(u64, Scope, SendOutcome)>,
    poll_publish_sequence: Cell<u64>,
    content_share_results: Receiver<wire::ContentShareReply>,
    content_share_sequence: Cell<u64>,
    poll_vote_results: Receiver<wire::PollVoteReply>,
    poll_vote_sequence: Cell<u64>,
    group_rows: Receiver<GroupFactsBatch>,
    group_info_results: Receiver<(u64, Scope, Option<wire::GroupInfoData>)>,
    group_invite_results: Receiver<GroupInviteReply>,
    group_invite_sequence: Cell<u64>,
    group_join_requests_results: Receiver<wire::GroupJoinRequestsReply>,
    group_join_requests_sequence: Cell<u64>,
    group_receipt_results: Receiver<(wire::GroupReceiptQuery, Option<wire::GroupReceiptCounts>)>,
    group_receipt_sequence: Cell<u64>,
    group_create_results: Receiver<(u64, Scope, wire::GroupCreateOutcome)>,
    group_create_sequence: Cell<u64>,
    group_info_sequence: Cell<u64>,
    group_property_results: Receiver<(u64, Scope, wire::GroupPropertyOutcome)>,
    group_property_sequence: Cell<u64>,
    group_leave_results: Receiver<(u64, Scope, wire::GroupLeaveOutcome)>,
    group_leave_sequence: Cell<u64>,
    group_member_results: Receiver<GroupMemberReply>,
    group_member_sequence: Cell<u64>,
    star_rows: Receiver<starred::Batch>,
    stars_incomplete: Arc<AtomicBool>,
    inbox_rows: Receiver<observed_inbox::Batch>,
    inbox_incomplete: Arc<AtomicBool>,
    setting_results: Receiver<(u64, wire::SettingOutcome)>,
    setting_sequence: Cell<u64>,
    star_action_results: Receiver<(u64, wire::SettingOutcome)>,
    star_action_sequence: Cell<u64>,
    message_action_results: Receiver<(u64, wire::SendOutcome)>,
    message_action_sequence: Cell<u64>,
    read_receipt_results: Receiver<(u64, wire::SendOutcome)>,
    read_receipt_sequence: Cell<u64>,
    private_removal_sequence: Cell<u64>,
    private_removal_results: Receiver<(u64, SendOutcome)>,
    private_removals_incomplete: Arc<AtomicBool>,
    phone_results: Receiver<(u64, Scope, wire::PhoneOutcome)>,
    phone_sequence: Cell<u64>,
    own_results: Receiver<(u64, wire::SendOutcome)>,
    own_sequence: Cell<u64>,
    activity: Arc<Mutex<Vec<wire::ActiveChat>>>,
    shared_wallpapers: Arc<Mutex<Vec<wire::SharedWallpaper>>>,
    direct_timers: Arc<Mutex<Vec<wire::DirectTimer>>>,
    card_notices: Arc<Mutex<Vec<wire::ContactCardNotice>>>,
    card_results: Receiver<wire::ContactCardReply>,
    card_sequence: Cell<u64>,
    contacts_incomplete: Arc<AtomicBool>,
    send_sequence: u64,
    monitor: JoinHandle<()>,
    view: Arc<Mutex<Status>>,
    own_direct_reactor: Arc<Mutex<Option<Scope>>>,
    own_chat: Arc<Mutex<Option<wire::SelfChatOffer>>>,
    unlink_offer: Arc<Mutex<Option<Scope>>>,
    unlink_pending: Arc<Mutex<Option<Scope>>>,
}

fn unavailable() -> io::Error {
    io::Error::other("private WhatsApp session unavailable")
}

impl Session {
    fn spawn(ctx: &Context, intent: LinkIntent, grant: Grant, image: &File) -> io::Result<Self> {
        let Grant { directory, binding } = grant;
        let mode = intent.mode();
        let ctx = ctx.clone();
        let mut worker = Reap(
            Command::new(companion::exec_path(image))
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::from(File::from(directory)))
                .spawn()?,
        );
        let mut control = worker.0.stdin.take().ok_or_else(unavailable)?;
        let output = worker.0.stdout.take().ok_or_else(unavailable)?;
        Start { intent, binding }.write(&mut control)?;
        let (write, controls) = sync_channel::<Control>(4);
        let (publish, batches) = sync_channel(1);
        let (finished, results) = sync_channel(2);
        let (download_pipe, downloads) = sync_channel(2);
        let (observed, receipt_rows) = sync_channel(4);
        let (call_pipe, call_rows) = sync_channel(wire::CALL_MAILBOX);
        let own_pins = Arc::new(Mutex::new(Vec::new()));
        let observed_own_pins = own_pins.clone();
        let (contact_pipe, contact_rows) = sync_channel(1);
        let (card_pipe, card_results) = sync_channel(1);
        let (contact_block_pipe, contact_block_results) = sync_channel(1);
        let (contact_about_pipe, contact_about_results) = sync_channel(1);
        let (device_inventory_pipe, device_inventory_results) = sync_channel(1);
        let (blocked_contacts_pipe, blocked_contacts_results) = sync_channel(1);
        let (about_pipe, about_results) = sync_channel(1);
        let (display_name_pipe, display_name_results) = sync_channel(1);
        let (reaction_actor_pipe, reaction_actor_results) = sync_channel(1);
        let (read_privacy_pipe, read_privacy_results) = sync_channel(1);
        let (change_read_privacy_pipe, change_read_privacy_results) = sync_channel(1);
        let (poll_publish_pipe, poll_publish_results) = sync_channel(1);
        let (content_share_pipe, content_share_results) = sync_channel(1);
        let (poll_vote_pipe, poll_vote_results) = sync_channel(1);
        let (group_pipe, group_rows) = sync_channel(1);
        let (group_info_pipe, group_info_results) = sync_channel(1);
        let (group_invite_pipe, group_invite_results) = sync_channel(1);
        let (group_join_requests_pipe, group_join_requests_results) = sync_channel(1);
        let (group_receipt_pipe, group_receipt_results) = sync_channel(1);
        let (group_create_pipe, group_create_results) = sync_channel(1);
        let (group_property_pipe, group_property_results) = sync_channel(1);
        let (group_leave_pipe, group_leave_results) = sync_channel(1);
        let (group_member_pipe, group_member_results) = sync_channel(1);
        let (star_pipe, star_rows) = sync_channel(1);
        let stars_incomplete = Arc::new(AtomicBool::new(false));
        let star_gap = stars_incomplete.clone();
        let (inbox_pipe, inbox_rows) = sync_channel(1);
        let inbox_incomplete = Arc::new(AtomicBool::new(false));
        let inbox_gap = inbox_incomplete.clone();
        let (setting_pipe, setting_results) = sync_channel(1);
        let (star_action_pipe, star_action_results) = sync_channel(1);
        let (message_action_pipe, message_action_results) = sync_channel(1);
        let (read_receipt_pipe, read_receipt_results) = sync_channel(1);
        let (removal_pipe, private_removal_results) = sync_channel(1);
        let private_removals_incomplete = Arc::new(AtomicBool::new(false));
        let removals_gap = private_removals_incomplete.clone();
        let (phone_pipe, phone_results) = sync_channel(1);
        let (own_pipe, own_results) = sync_channel(1);
        let contacts_incomplete = Arc::new(AtomicBool::new(false));
        let gap = contacts_incomplete.clone();
        let live = Arc::new(AtomicBool::new(true));
        let writing = live.clone();
        thread::Builder::new()
            .name("wasabi-studio-link-controls".into())
            .spawn(move || {
                while let Ok(command) = controls.recv() {
                    if !writing.load(Ordering::Acquire) || command.write(&mut control).is_err() {
                        break;
                    }
                }
            })?;
        let view = Arc::new(Mutex::new(Status::Starting));
        let next = view.clone();
        let monitoring = live.clone();
        let activity = Arc::new(Mutex::new(Vec::new()));
        let observed_activity = activity.clone();
        let shared_wallpapers = Arc::new(Mutex::new(Vec::new()));
        let observed_wallpapers = shared_wallpapers.clone();
        let direct_timers = Arc::new(Mutex::new(Vec::with_capacity(wire::MAX_DIRECT_TIMERS)));
        let observed_timers = direct_timers.clone();
        let card_notices = Arc::new(Mutex::new(Vec::<wire::ContactCardNotice>::new()));
        let observed_cards = card_notices.clone();
        let own_direct_reactor = Arc::new(Mutex::new(None));
        let authenticated_reactor = own_direct_reactor.clone();
        let own_chat = Arc::new(Mutex::new(None));
        let authenticated_self_chat = own_chat.clone();
        let unlink_offer = Arc::new(Mutex::new(None));
        let unlink_pending = Arc::new(Mutex::new(None));
        let observed_offer = unlink_offer.clone();
        let observed_unlink = unlink_pending.clone();
        let photo_watch: Arc<Mutex<Option<download::PhotoWatch>>> = Arc::new(Mutex::new(None));
        let observed_photo = photo_watch.clone();
        #[cfg(feature = "voice-playback")]
        let voice_watch: Arc<Mutex<Option<download::VoiceWatch>>> = Arc::new(Mutex::new(None));
        #[cfg(feature = "voice-playback")]
        let observed_voice = voice_watch.clone();
        let monitor = thread::Builder::new()
            .name("wasabi-studio-link".into())
            .spawn(move || {
                let mut input = BufReader::new(output);
                let mut authorizing = false;
                let mut account = None;
                let mut ready = false;
                let mut phone_code_seen = false;
                while let Ok(frame) = Frame::read(&mut input) {
                    let status = match frame {
                        Frame::Qr {
                            side,
                            valid_ms,
                            pixels,
                        } if mode == LinkMode::Qr && !authorizing && account.is_none() => {
                            Status::Qr {
                                side,
                                expires: Instant::now()
                                    + Duration::from_millis(u64::from(valid_ms)),
                                pixels: pixels.into(),
                            }
                        }
                        Frame::PhoneCode(code)
                            if mode == LinkMode::Phone
                                && !authorizing
                                && account.is_none()
                                && !phone_code_seen
                                && monitoring.load(Ordering::Acquire) =>
                        {
                            phone_code_seen = true;
                            if code.remaining().is_some() {
                                Status::PhoneCode(code)
                            } else {
                                Status::PhoneCodeExpired
                            }
                        }
                        Frame::PhonePairEnded(end)
                            if mode == LinkMode::Phone && account.is_none() =>
                        {
                            Status::Finished(ConnectionEnd::PhonePairEnded(end))
                        }
                        Frame::Authenticating if account.is_none() => {
                            authorizing = true;
                            Status::Authenticating
                        }
                        Frame::Capturing(scope) if account.is_none() && !ready => {
                            account = Some(scope);
                            Status::Capturing(scope)
                        }
                        Frame::Linked {
                            scope,
                            own_direct_reactor,
                            self_chat_route,
                            unlink_ticket,
                        } if !ready && account.is_none_or(|known| known == scope) => {
                            account = Some(scope);
                            ready = true;
                            *authenticated_reactor
                                .lock()
                                .unwrap_or_else(|e| e.into_inner()) = Some(own_direct_reactor);
                            *authenticated_self_chat
                                .lock()
                                .unwrap_or_else(|e| e.into_inner()) = self_chat_route;
                            *observed_offer.lock().unwrap_or_else(|e| e.into_inner()) =
                                unlink_ticket;
                            Status::Linked(scope)
                        }
                        Frame::UnlinkResult { ticket, outcome }
                            if ready
                                && observed_unlink
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .as_ref()
                                    == Some(&ticket) =>
                        {
                            Status::UnlinkDone(outcome)
                        }
                        Frame::Inbound {
                            batch,
                            rows,
                            reactions,
                            events,
                        } if account.is_some() => {
                            let scope = account.expect("authenticated scope");
                            if !events.is_empty()
                                && let Some(photo) = observed_photo
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .as_ref()
                            {
                                photo.revoke_if_changed(scope, &events);
                            }
                            #[cfg(feature = "voice-playback")]
                            if !events.is_empty()
                                && let Some(voice) = observed_voice
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .as_ref()
                            {
                                voice.revoke_if_changed(scope, &events);
                            }
                            if !events.is_empty() {
                                observed_cards
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .retain(|notice| {
                                        !(notice.account == scope
                                            && events.iter().any(|event| {
                                                !event.group
                                                    && !event.own
                                                    && event.peer == notice.peer
                                                    && event.target == notice.key
                                                    && matches!(
                                                        &event.action,
                                                        wire::MutationAction::Revoke
                                                    )
                                            }))
                                    });
                            }
                            if publish
                                .try_send(ReceivedBatch {
                                    scope,
                                    batch,
                                    rows,
                                    reactions,
                                    events,
                                })
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::StoragePaused if account.is_some() => {
                            Status::Finished(ConnectionEnd::StoragePaused)
                        }
                        Frame::ContactBatch { batch, rows } if ready => {
                            let Some(scope) = account else {
                                break;
                            };
                            if contact_pipe
                                .try_send(contacts::Batch {
                                    scope,
                                    sequence: batch,
                                    rows,
                                })
                                .is_err()
                            {
                                gap.store(true, Ordering::Release);
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::ContactCardNotice(notice)
                            if ready && account == Some(notice.account) =>
                        {
                            if monitoring.load(Ordering::Acquire) && notice.live() {
                                let mut current = observed_cards
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner());
                                current.retain(|notice| notice.live());
                                if !current.iter().any(|other| {
                                    (other.account, other.peer, other.key)
                                        == (notice.account, notice.peer, notice.key)
                                }) {
                                    if current.len() == wire::CONTACT_CARD_CAPACITY {
                                        current.remove(0);
                                    }
                                    current.push(notice);
                                }
                                ctx.request_repaint();
                            }
                            continue;
                        }
                        Frame::ContactCardResult(reply)
                            if ready && account == Some(reply.query.notice.account) =>
                        {
                            if card_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::OwnPinObservations { scope, rows }
                            if ready && account == Some(scope) =>
                        {
                            if monitoring.load(Ordering::Acquire) {
                                let Ok(mut latest) = observed_own_pins.lock() else {
                                    break;
                                };
                                *latest = rows;
                                drop(latest);
                                ctx.request_repaint();
                            }
                            continue;
                        }
                        Frame::CallObserved(call) if ready && account == Some(call.account) => {
                            if monitoring.load(Ordering::Acquire)
                                && call_pipe.try_send(call).is_ok()
                            {
                                ctx.request_repaint();
                            }
                            continue;
                        }
                        Frame::SharedWallpapers { scope, rows }
                            if ready && account == Some(scope) =>
                        {
                            if monitoring.load(Ordering::Acquire) {
                                let Ok(mut latest) = observed_wallpapers.lock() else {
                                    break;
                                };
                                *latest = rows;
                                drop(latest);
                                ctx.request_repaint();
                            }
                            continue;
                        }
                        Frame::DirectTimers { scope, rows } if ready && account == Some(scope) => {
                            if monitoring.load(Ordering::Acquire) {
                                let Ok(mut current) = observed_timers.lock() else {
                                    break;
                                };
                                *current = rows;
                                drop(current);
                                ctx.request_repaint();
                            }
                            continue;
                        }
                        Frame::Activity { scope, mut rows } if ready && account == Some(scope) => {
                            // Replace the whole sample. Losing an intermediate
                            // pause can't leave an actor stuck as composing.
                            if monitoring.load(Ordering::Acquire) {
                                if let Some(now) = wire::boot_ns() {
                                    rows.retain(|row| {
                                        row.until_ns > now
                                            && row.until_ns - now <= wire::ACTIVITY_LIFE_NS
                                    });
                                } else {
                                    rows.clear();
                                }
                                *observed_activity.lock().unwrap_or_else(|e| e.into_inner()) = rows;
                                ctx.request_repaint();
                            }
                            continue;
                        }
                        Frame::GroupJoinRequests(reply)
                            if ready && account == Some(reply.scope) =>
                        {
                            if group_join_requests_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::GroupInvite {
                            sequence,
                            scope,
                            peer,
                            invite,
                        } if ready && account == Some(scope) => {
                            if group_invite_pipe
                                .try_send((sequence, scope, peer, invite))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::GroupCreateResult {
                            sequence,
                            scope,
                            outcome,
                        } if ready && account == Some(scope) => {
                            if group_create_pipe
                                .try_send((sequence, scope, outcome))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::GroupMemberResult {
                            sequence,
                            scope,
                            peer,
                            change,
                            outcome,
                        } if ready && account == Some(scope) => {
                            if group_member_pipe
                                .try_send((sequence, scope, peer, change, outcome))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::GroupLeaveResult {
                            sequence,
                            peer,
                            outcome,
                        } if ready => {
                            if group_leave_pipe
                                .try_send((sequence, peer, outcome))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::GroupPropertyResult {
                            sequence,
                            peer,
                            outcome,
                        } if ready => {
                            if group_property_pipe
                                .try_send((sequence, peer, outcome))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::PollVoteResult(reply)
                            if ready && account == Some(reply.target.account) =>
                        {
                            if poll_vote_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::ContentShareResult(reply)
                            if ready && account == Some(reply.ticket.account) =>
                        {
                            if content_share_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::PollPublishResult {
                            sequence,
                            peer,
                            outcome,
                        } if ready && account.is_some() => {
                            if poll_publish_pipe
                                .try_send((sequence, peer, outcome))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::DeviceInventory(reply)
                            if ready && account == Some(reply.query.scope) =>
                        {
                            if device_inventory_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::BlockedContacts(reply)
                            if ready && account == Some(reply.query.scope) =>
                        {
                            if blocked_contacts_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::OwnReadPrivacy(reply)
                            if ready && account == Some(reply.query.scope) =>
                        {
                            if read_privacy_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::OwnReadPrivacyChanged(reply)
                            if ready && account == Some(reply.command.scope) =>
                        {
                            if change_read_privacy_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::ReactionActors(reply)
                            if ready && account == Some(reply.ticket.account) =>
                        {
                            if reaction_actor_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::OwnDisplayName(reply)
                            if ready && account == Some(reply.ticket.scope) =>
                        {
                            if display_name_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::ContactAbout(reply)
                            if ready && account == Some(reply.ticket.account) =>
                        {
                            if contact_about_pipe.try_send(reply).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::AboutResult {
                            sequence,
                            scope,
                            kind,
                            outcome,
                        } if ready && account == Some(scope) => {
                            if about_pipe
                                .try_send((sequence, scope, kind, outcome))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::ContactBlockResult {
                            sequence,
                            peer,
                            action,
                            outcome,
                        } if ready && account.is_some() => {
                            if contact_block_pipe
                                .try_send((sequence, peer, action, outcome))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::GroupReceiptInfo { request, counts }
                            if ready && account.is_some() =>
                        {
                            if group_receipt_pipe.try_send((request, counts)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::GroupInfo {
                            sequence,
                            peer,
                            view,
                        } if ready => {
                            if group_info_pipe.try_send((sequence, peer, view)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::GroupBatch { batch, rows } if ready => {
                            let Some(scope) = account else {
                                break;
                            };
                            if group_pipe
                                .try_send(GroupFactsBatch {
                                    scope,
                                    sequence: batch,
                                    rows,
                                })
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::PhoneLookup {
                            sequence,
                            scope,
                            outcome,
                        } if ready && account == Some(scope) => {
                            if phone_pipe.try_send((sequence, scope, outcome)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::DirectRemovalResult { sequence, outcome } if ready => {
                            if removal_pipe.try_send((sequence, outcome)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::PrivateRemovalsIncomplete if ready => {
                            removals_gap.store(true, Ordering::Release);
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::ReadReceiptResult { sequence, outcome } if ready => {
                            if read_receipt_pipe.try_send((sequence, outcome)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::OwnMutationResult { sequence, outcome } if ready => {
                            if own_pipe.try_send((sequence, outcome)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::MessageActionResult { sequence, outcome } if ready => {
                            if message_action_pipe.try_send((sequence, outcome)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::MessageStarResult { sequence, outcome } if ready => {
                            if star_action_pipe.try_send((sequence, outcome)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::SettingResult { sequence, outcome } if ready => {
                            if setting_pipe.try_send((sequence, outcome)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::ObservedInboxBatch { batch, rows } if ready => {
                            let Some(scope) = account else {
                                break;
                            };
                            if inbox_pipe
                                .try_send(observed_inbox::Batch {
                                    scope,
                                    sequence: batch,
                                    rows,
                                })
                                .is_err()
                            {
                                inbox_gap.store(true, Ordering::Release);
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::ObservedInboxIncomplete if ready => {
                            inbox_gap.store(true, Ordering::Release);
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::StarBatch { batch, rows } if ready => {
                            let Some(scope) = account else {
                                break;
                            };
                            if star_pipe
                                .try_send(starred::Batch {
                                    scope,
                                    sequence: batch,
                                    rows,
                                })
                                .is_err()
                            {
                                // Never close the linked transport for an
                                // optional, incomplete stars observation.
                                star_gap.store(true, Ordering::Release);
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::StarsIncomplete if ready => {
                            star_gap.store(true, Ordering::Release);
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::ContactsIncomplete if ready => {
                            gap.store(true, Ordering::Release);
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::GroupVoiceVerdict { request, until_ns } if ready => {
                            let until_ns =
                                until_ns.filter(|until| wire::group_voice_output_live(*until));
                            #[cfg(feature = "voice-playback")]
                            if let Some(scope) = account
                                && let Some(voice) = observed_voice
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .as_ref()
                            {
                                voice.group_verdict(scope, request, until_ns);
                            }
                            #[cfg(not(feature = "voice-playback"))]
                            let _ = (request, until_ns);
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::MediaReady { request, available } if ready => {
                            if download_pipe
                                .try_send(download::Reply::Ready(request, available))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::MediaData { request, data } if ready => {
                            if download_pipe
                                .try_send(download::Reply::Data(request, data))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::SendPrepared {
                            attempt,
                            peer,
                            key,
                            capsule,
                        } if ready => {
                            if finished
                                .try_send(TransmitReply::Prepared {
                                    attempt,
                                    peer,
                                    key,
                                    capsule,
                                })
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::Receipts(rows) if ready => {
                            let Some(scope) = account else {
                                break;
                            };
                            // Optional evidence can lag on pressure; inbound
                            // text and the one-shot send remain independent.
                            if observed.try_send(ReceiptBatch { scope, rows }).is_ok() {
                                ctx.request_repaint();
                            }
                            continue;
                        }
                        Frame::SendResult { attempt, outcome } if account.is_some() => {
                            if finished
                                .try_send(TransmitReply::Done(attempt, outcome))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                            continue;
                        }
                        Frame::LinkEnded(end)
                            if monitoring.load(Ordering::Acquire)
                                && observed_unlink
                                    .lock()
                                    .is_ok_and(|pending| pending.is_none()) =>
                        {
                            Status::Finished(ConnectionEnd::Observed(end))
                        }
                        Frame::Failed => Status::Finished(ConnectionEnd::Failed),
                        Frame::NoSavedLink if account.is_none() => {
                            Status::Finished(ConnectionEnd::NoSavedLink)
                        }
                        Frame::SavedLinkExists if account.is_none() => {
                            Status::Finished(ConnectionEnd::SavedLinkExists)
                        }
                        Frame::ReconnectRefused if account.is_none() => {
                            Status::Finished(ConnectionEnd::ReconnectRefused)
                        }
                        Frame::TimedOut if account.is_none() => {
                            Status::Finished(ConnectionEnd::TimedOut)
                        }
                        _ => break,
                    };
                    let terminal = matches!(status, Status::Finished(_) | Status::UnlinkDone(_));
                    {
                        let mut view = next.lock().unwrap_or_else(|e| e.into_inner());
                        if !matches!(status, Status::PhoneCode(_))
                            || monitoring.load(Ordering::Acquire)
                        {
                            *view = status;
                        }
                    }
                    ctx.request_repaint();
                    if terminal {
                        monitoring.store(false, Ordering::Release);
                        observed_activity
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clear();
                        if let Ok(mut latest) = observed_wallpapers.lock() {
                            latest.clear();
                        }
                        if let Ok(mut latest) = observed_timers.lock() {
                            latest.clear();
                        }
                        let _ = worker.0.wait();
                        return;
                    }
                }
                // EOF may be worker failure or a normal disconnect; neither is
                // evidence of an account unlink. Malformed input retires it too.
                let already_stopping = !monitoring.swap(false, Ordering::AcqRel);
                observed_activity
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                if let Ok(mut latest) = observed_wallpapers.lock() {
                    latest.clear();
                }
                if let Ok(mut latest) = observed_timers.lock() {
                    latest.clear();
                }
                drop(worker);
                *next.lock().unwrap_or_else(|e| e.into_inner()) = if observed_unlink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some()
                {
                    Status::UnlinkDone(UnlinkOutcome::Unknown)
                } else {
                    Status::Finished(if already_stopping {
                        ConnectionEnd::Stopped
                    } else if account.is_some() {
                        ConnectionEnd::Ended
                    } else {
                        ConnectionEnd::Failed
                    })
                };
                ctx.request_repaint();
            })?;
        Ok(Self {
            epoch: SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed),
            intent: mode,
            control: Some(write),
            live,
            batches,
            results,
            downloads,
            download_sequence: 0,
            photo_watch,
            #[cfg(feature = "voice-playback")]
            voice_watch,
            receipt_rows,
            call_rows,
            own_pins,
            contact_rows,
            contact_block_results,
            contact_block_sequence: Cell::new(0),
            contact_about_results,
            contact_about_sequence: Cell::new(0),
            device_inventory_results,
            device_inventory_sequence: Cell::new(0),
            blocked_contacts_results,
            blocked_contacts_sequence: Cell::new(0),
            about_results,
            about_sequence: Cell::new(0),
            display_name_results,
            display_name_sequence: Cell::new(0),
            reaction_actor_results,
            reaction_actor_sequence: Cell::new(0),
            read_privacy_results,
            read_privacy_sequence: Cell::new(0),
            change_read_privacy_results,
            change_read_privacy_sequence: Cell::new(0),
            poll_publish_results,
            poll_publish_sequence: Cell::new(0),
            content_share_results,
            content_share_sequence: Cell::new(0),
            poll_vote_results,
            poll_vote_sequence: Cell::new(0),
            group_rows,
            group_info_results,
            group_invite_results,
            group_invite_sequence: Cell::new(0),
            group_join_requests_results,
            group_join_requests_sequence: Cell::new(0),
            group_info_sequence: Cell::new(0),
            group_receipt_results,
            group_receipt_sequence: Cell::new(0),
            group_create_results,
            group_create_sequence: Cell::new(0),
            group_property_results,
            group_property_sequence: Cell::new(0),
            group_leave_results,
            group_leave_sequence: Cell::new(0),
            group_member_results,
            group_member_sequence: Cell::new(0),
            star_rows,
            stars_incomplete,
            inbox_rows,
            inbox_incomplete,
            setting_results,
            setting_sequence: Cell::new(0),
            star_action_results,
            star_action_sequence: Cell::new(0),
            message_action_results,
            message_action_sequence: Cell::new(0),
            read_receipt_results,
            read_receipt_sequence: Cell::new(0),
            private_removal_sequence: Cell::new(0),
            private_removal_results,
            private_removals_incomplete,
            phone_results,
            phone_sequence: Cell::new(0),
            own_results,
            own_sequence: Cell::new(0),
            activity,
            shared_wallpapers,
            direct_timers,
            card_notices,
            card_results,
            card_sequence: Cell::new(0),
            contacts_incomplete,
            send_sequence: 0,
            monitor,
            view,
            own_direct_reactor,
            own_chat,
            unlink_offer,
            unlink_pending,
        })
    }

    fn unlink_requested(&self) -> bool {
        self.unlink_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    fn unlink_target(&self) -> Option<(Scope, Scope)> {
        if !self.live.load(Ordering::Acquire) || self.unlink_requested() {
            return None;
        }
        let Status::Linked(scope) = self.status() else {
            return None;
        };
        let ticket = (*self.unlink_offer.lock().unwrap_or_else(|e| e.into_inner()))?;
        Some((scope, ticket))
    }

    fn unlink(&self, scope: Scope, ticket: Scope) -> bool {
        if self.unlink_target() != Some((scope, ticket)) {
            return false;
        }
        let mut pending = self
            .unlink_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if pending.is_some() {
            return false;
        }
        // Register before the command leaves the process so even an
        // immediate typed refusal can be matched to its reviewer.
        *pending = Some(ticket);
        if !self.reply(Control::Unlink { scope, ticket }) {
            *pending = None;
            return false;
        }
        true
    }

    fn stop(&mut self) {
        // Close the private pipe and drop commands not yet taken by its writer.
        self.live.store(false, Ordering::Release);
        if self.intent == LinkMode::Phone {
            let mut view = self.view.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*view, Status::PhoneCode(_)) {
                *view = Status::Stopping;
            }
        }
        self.activity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.control.take();
    }

    fn reply(&self, control: Control) -> bool {
        self.control
            .as_ref()
            .is_some_and(|writer| writer.try_send(control).is_ok())
    }

    fn create_group(
        &self,
        scope: Scope,
        title: String,
        members: Vec<wasabi_backend::whatsapp_text::group_create::MemberRoute>,
    ) -> Option<u64> {
        if !self.live.load(Ordering::Acquire)
            || self.contacts_incomplete.load(Ordering::Acquire)
            || !matches!(self.status(),Status::Linked(account) if account==scope)
        {
            return None;
        }
        let sequence = self.group_create_sequence.get().checked_add(1)?;
        if !self.reply(Control::CreateGroup(wire::CreateGroupRequest {
            sequence,
            scope,
            title,
            members: members
                .into_iter()
                .map(|m| wire::NewGroupMember {
                    peer: m.peer,
                    route: m.route,
                })
                .collect(),
        })) {
            return None;
        }
        self.group_create_sequence.set(sequence);
        Some(sequence)
    }

    fn read_group_invite(
        &self,
        scope: Scope,
        target: wasabi_backend::whatsapp_text::group_details::Target,
        subject: String,
    ) -> Option<u64> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(account) if account == scope)
        {
            return None;
        }
        let sequence = self.group_invite_sequence.get().checked_add(1)?;
        if !self.reply(Control::ReadGroupInvite(wire::GroupInviteRequest {
            target: wire::GroupInfoRequest {
                sequence,
                peer: target.peer,
                route: target.route,
            },
            scope,
            subject,
        })) {
            return None;
        }
        self.group_invite_sequence.set(sequence);
        Some(sequence)
    }

    fn read_group_join_requests(
        &self,
        scope: Scope,
        target: wasabi_backend::whatsapp_text::group_details::Target,
        offer: wire::GroupJoinRequestsOffer,
    ) -> Option<u64> {
        if !offer.live()
            || !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(account) if account == scope)
        {
            return None;
        }
        let sequence = self.group_join_requests_sequence.get().checked_add(1)?;
        if !self.reply(Control::ReadGroupJoinRequests(
            wire::GroupJoinRequestsQuery {
                target: wire::GroupInfoRequest {
                    sequence,
                    peer: target.peer,
                    route: target.route,
                },
                scope,
                offer,
            },
        )) {
            return None;
        }
        self.group_join_requests_sequence.set(sequence);
        Some(sequence)
    }

    fn read_group_info(
        &self,
        target: wasabi_backend::whatsapp_text::group_details::Target,
    ) -> Option<u64> {
        let sequence = self.group_info_sequence.get().checked_add(1)?;
        if !self.reply(Control::ReadGroupInfo(wire::GroupInfoRequest {
            sequence,
            peer: target.peer,
            route: target.route,
        })) {
            return None;
        }
        self.group_info_sequence.set(sequence);
        Some(sequence)
    }

    fn change_group_member(
        &self,
        owner: Scope,
        target: wasabi_backend::whatsapp_text::group_details::MemberTarget,
        change: wire::GroupMemberChange,
        proof: Scope,
        until_ns: u64,
    ) -> Option<u64> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(scope) if scope == owner)
            || self.contacts_incomplete.load(Ordering::Acquire)
            || !wire::member_review_live(until_ns)
        {
            return None;
        }
        let sequence = self.group_member_sequence.get().checked_add(1)?;
        if !self.reply(Control::ChangeGroupMember(wire::GroupMemberRequest {
            target: wire::GroupInfoRequest {
                sequence,
                peer: target.group.peer,
                route: target.group.route,
            },
            change,
            member: target.member.peer,
            member_route: target.member.route,
            proof,
            until_ns,
        })) {
            return None;
        }
        self.group_member_sequence.set(sequence);
        Some(sequence)
    }

    fn leave_group(
        &self,
        target: wasabi_backend::whatsapp_text::group_details::Target,
        revision: Scope,
    ) -> Option<u64> {
        let sequence = self.group_leave_sequence.get().checked_add(1)?;
        if !self.reply(Control::LeaveGroup(wire::GroupLeaveRequest {
            target: wire::GroupInfoRequest {
                sequence,
                peer: target.peer,
                route: target.route,
            },
            revision,
        })) {
            return None;
        }
        self.group_leave_sequence.set(sequence);
        Some(sequence)
    }

    fn change_group_property(
        &self,
        target: wasabi_backend::whatsapp_text::group_details::Target,
        revision: Scope,
        change: wire::GroupPropertyChange,
    ) -> Option<u64> {
        let sequence = self.group_property_sequence.get().checked_add(1)?;
        if !self.reply(Control::ChangeGroupProperty(wire::GroupPropertyRequest {
            target: wire::GroupInfoRequest {
                sequence,
                peer: target.peer,
                route: target.route,
            },
            revision,
            change,
        })) {
            return None;
        }
        self.group_property_sequence.set(sequence);
        Some(sequence)
    }

    fn request_poll_vote(
        &self,
        target: wire::PollVoteTarget,
        choices: u16,
        poll: wire::Poll,
        group_subject: Option<&str>,
        group_until_ns: u64,
    ) -> Option<u64> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(account) if account==target.account)
        {
            return None;
        }
        let sequence = self.poll_vote_sequence.get().checked_add(1)?;
        let command = wire::PollVoteCommand {
            sequence,
            target,
            choices,
            poll,
            group_subject: group_subject.map(str::to_owned),
            group_until_ns,
        };
        if !command.valid() || !self.reply(Control::VotePoll(command)) {
            return None;
        }
        self.poll_vote_sequence.set(sequence);
        Some(sequence)
    }

    fn send_content_share(
        &self,
        target: wasabi_backend::whatsapp_text::compose_drafts::Route,
        route: Vec<u8>,
        body: wire::ContentShareBody,
        until_ns: u64,
        group_subject: Option<String>,
    ) -> Option<wire::ContentShareTicket> {
        if !self.live.load(Ordering::Acquire)
            || wire::content_share_remaining(until_ns).is_none()
            || !matches!(self.status(), Status::Linked(owner) if owner == target.account)
        {
            return None;
        }
        let sequence = self.content_share_sequence.get().checked_add(1)?;
        let ticket = wire::ContentShareTicket {
            sequence,
            account: target.account,
            peer: target.peer,
            group: target.group,
        };
        let command = wire::ContentShareCommand {
            ticket,
            until_ns,
            route,
            body,
            group_subject,
        };
        if !command.valid() || !self.reply(Control::SendContentShare(command)) {
            return None;
        }
        self.content_share_sequence.set(sequence);
        Some(ticket)
    }

    fn send_direct_poll(
        &self,
        scope: Scope,
        peer: Scope,
        route: Vec<u8>,
        poll: wire::Poll,
    ) -> Option<u64> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(),Status::Linked(owner) if owner==scope)
        {
            return None;
        }
        let sequence = self.poll_publish_sequence.get().checked_add(1)?;
        let command = wire::PollPublishCommand {
            sequence,
            peer,
            route,
            poll,
        };
        if !command.valid() || !self.reply(Control::SendDirectPoll(command)) {
            return None;
        }
        self.poll_publish_sequence.set(sequence);
        Some(sequence)
    }

    fn send_group_poll(
        &self,
        scope: Scope,
        peer: Scope,
        review: wasabi_backend::whatsapp_text::group_details::ReviewedGroupDestination,
        until_ns: u64,
        poll: wire::Poll,
    ) -> Option<u64> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(account) if account == scope)
            || !wire::member_review_live(until_ns)
        {
            return None;
        }
        let sequence = self.poll_publish_sequence.get().checked_add(1)?;
        let command = wire::GroupPollCommand {
            publish: wire::PollPublishCommand {
                sequence,
                peer,
                route: review.route,
                poll,
            },
            account: scope,
            until_ns,
            subject: review.subject,
        };
        if !command.valid() || !self.reply(Control::SendGroupPoll(command)) {
            return None;
        }
        self.poll_publish_sequence.set(sequence);
        Some(sequence)
    }

    fn read_own_privacy(
        &self,
        scope: Scope,
        kind: wire::ReadPrivacyKind,
    ) -> Option<wire::ReadPrivacyQuery> {
        if !self.live.load(Ordering::Acquire)
            || self.unlink_requested()
            || !matches!(self.status(), Status::Linked(account) if account == scope)
        {
            return None;
        }
        let sequence = self.read_privacy_sequence.get().checked_add(1)?;
        let query = wire::ReadPrivacyQuery {
            sequence,
            scope,
            kind,
        };
        if !self.reply(Control::ReadOwnReadPrivacy(query)) {
            return None;
        }
        self.read_privacy_sequence.set(sequence);
        Some(query)
    }

    fn change_own_read_privacy(
        &self,
        query: wire::ReadPrivacyQuery,
        value: wire::ReadPrivacyValue,
    ) -> Option<wire::ReadPrivacyChange> {
        if query.kind != wire::ReadPrivacyKind::Receipts
            || !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(account) if account == query.scope)
        {
            return None;
        }
        let sequence = self.change_read_privacy_sequence.get().checked_add(1)?;
        let command = wire::ReadPrivacyChange {
            sequence,
            scope: query.scope,
            reviewed_sequence: query.sequence,
            value,
        };
        if !self.reply(Control::ChangeOwnReadPrivacy(command)) {
            return None;
        }
        self.change_read_privacy_sequence.set(sequence);
        Some(command)
    }

    fn match_reaction_actors(
        &self,
        lookup: &wasabi_backend::whatsapp_text::reaction_details::Lookup,
    ) -> Option<wire::ReactionActorTicket> {
        let route = lookup.route();
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(account) if account == route.account)
        {
            return None;
        }
        let sequence = self.reaction_actor_sequence.get().checked_add(1)?;
        let ticket = wire::ReactionActorTicket {
            sequence,
            account: route.account,
            peer: route.peer,
            group: route.group,
        };
        let request = wire::ReactionActorRequest {
            ticket,
            chat_route: lookup.sealed_chat().to_vec(),
            contacts: lookup
                .contacts()
                .iter()
                .map(|c| (c.peer, c.sealed_route.clone()))
                .collect(),
        };
        if !request.valid() || !self.reply(Control::MatchReactionActors(request)) {
            return None;
        }
        self.reaction_actor_sequence.set(sequence);
        Some(ticket)
    }

    fn own_display_name(
        &self,
        scope: Scope,
        action: wire::DisplayNameAction,
    ) -> Option<wire::DisplayNameTicket> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(account) if account == scope)
        {
            return None;
        }
        let sequence = self.display_name_sequence.get().checked_add(1)?;
        let ticket = wire::DisplayNameTicket { sequence, scope };
        let request = wire::DisplayNameRequest { ticket, action };
        if !request.valid() || !self.reply(Control::OwnDisplayName(request)) {
            return None;
        }
        self.display_name_sequence.set(sequence);
        Some(ticket)
    }

    fn change_about(&self, scope: Scope, action: wire::AboutAction) -> Option<u64> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(),Status::Linked(owner) if owner==scope)
        {
            return None;
        }
        let sequence = self.about_sequence.get().checked_add(1)?;
        let command = wire::AboutCommand {
            sequence,
            scope,
            action,
        };
        if !command.valid() || !self.reply(Control::ChangeOwnAbout(command)) {
            return None;
        }
        self.about_sequence.set(sequence);
        Some(sequence)
    }

    fn read_contact_about(
        &self,
        target: wasabi_backend::whatsapp_text::compose_drafts::Route,
        route: Vec<u8>,
    ) -> Option<wire::ContactAboutTicket> {
        if !self.live.load(Ordering::Acquire)
            || self.unlink_requested()
            || !matches!(self.status(), Status::Linked(account) if account == target.account)
            || target.group
            || target.peer == target.account
            || target.peer == [0; 32]
            || target.account == [0; 32]
            || !(29..=96).contains(&route.len())
        {
            return None;
        }
        let sequence = self.contact_about_sequence.get().checked_add(1)?;
        let ticket = wire::ContactAboutTicket {
            sequence,
            account: target.account,
            peer: target.peer,
        };
        if !self.reply(Control::ReadContactAbout(wire::ContactAboutRequest {
            ticket,
            route,
        })) {
            return None;
        }
        self.contact_about_sequence.set(sequence);
        Some(ticket)
    }

    fn read_device_inventory(&self, scope: Scope) -> Option<wire::DeviceInventoryQuery> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(account) if account == scope)
        {
            return None;
        }
        let sequence = self.device_inventory_sequence.get().checked_add(1)?;
        let query = wire::DeviceInventoryQuery { scope, sequence };
        if !self.reply(Control::ReadDeviceInventory(query)) {
            return None;
        }
        self.device_inventory_sequence.set(sequence);
        Some(query)
    }

    fn read_blocked_contacts(&self, scope: Scope) -> Option<wire::BlockedContactsQuery> {
        if !self.live.load(Ordering::Acquire)
            || self.contacts_incomplete.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(owner) if owner == scope)
        {
            return None;
        }
        let sequence = self.blocked_contacts_sequence.get().checked_add(1)?;
        let query = wire::BlockedContactsQuery { scope, sequence };
        if !self.reply(Control::ReadBlockedContacts(query)) {
            return None;
        }
        self.blocked_contacts_sequence.set(sequence);
        Some(query)
    }

    fn change_contact_block(
        &self,
        scope: Scope,
        target: wasabi_backend::whatsapp_text::contacts::BlockContactTarget,
        action: wire::ContactBlockAction,
    ) -> Option<u64> {
        if !self.live.load(Ordering::Acquire)
            || self.contacts_incomplete.load(Ordering::Acquire)
            || !matches!(self.status(),Status::Linked(owner) if scope==owner)
        {
            return None;
        }
        let ending: [u8; 4] = target.ending.as_bytes().try_into().ok()?;
        if !ending.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let sequence = self.contact_block_sequence.get().checked_add(1)?;
        if !self.reply(Control::ChangeContactBlock(wire::ContactBlockCommand {
            sequence,
            peer: target.peer,
            route: target.route,
            ending,
            action,
        })) {
            return None;
        }
        self.contact_block_sequence.set(sequence);
        Some(sequence)
    }

    fn group_receipt_info(
        &self,
        scope: Scope,
        peer: Scope,
        key: Scope,
    ) -> Option<wire::GroupReceiptQuery> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(),Status::Linked(owner) if owner==scope)
            || peer == [0; 32]
            || key == [0; 32]
        {
            return None;
        }
        let sequence = self.group_receipt_sequence.get().checked_add(1)?;
        let request = wire::GroupReceiptQuery {
            sequence,
            peer,
            key,
        };
        if !self.reply(Control::ReadGroupReceipts(request)) {
            return None;
        }
        self.group_receipt_sequence.set(sequence);
        Some(request)
    }

    fn mutate_own(
        &self,
        plan: wasabi_backend::whatsapp_text::own_mutations::Authorized,
    ) -> Option<u64> {
        use wasabi_backend::whatsapp_text::own_mutations::Action;
        let sequence = self.own_sequence.get().checked_add(1)?;
        if !self.reply(Control::MutateOwnMessage(wire::OwnCommand {
            sequence,
            peer: plan.peer,
            route: plan.route,
            key: plan.key,
            capsule: plan.capsule,
            created_ms: plan.created_ms,
            group: plan.group.then_some(wire::GroupDestination {
                observed_subject: plan.group_subject,
            }),
            action: match plan.action {
                Action::Edit(body) => wire::MutationAction::Edit(body),
                Action::DeleteForEveryone => wire::MutationAction::Revoke,
            },
        })) {
            return None;
        }
        self.own_sequence.set(sequence);
        Some(sequence)
    }

    fn lookup_phone(&self, scope: Scope, number: String) -> Option<u64> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(current) if current==scope)
            || wire::phone_digits(&number).is_none()
        {
            return None;
        }
        let sequence = self.phone_sequence.get().checked_add(1)?;
        if !self.reply(Control::LookupPhone(wire::PhoneQuery {
            sequence,
            scope,
            number,
        })) {
            return None;
        }
        self.phone_sequence.set(sequence);
        Some(sequence)
    }

    fn send_read_receipt(
        &self,
        plan: wasabi_backend::whatsapp_text::read_receipt::Authorized,
    ) -> Option<u64> {
        let sequence = self.read_receipt_sequence.get().checked_add(1)?;
        if !self.reply(Control::SendReadReceipt(wire::ReadReceiptCommand {
            sequence,
            peer: plan.peer,
            route: plan.route,
            proof: wire::OutQuote {
                identity: plan.proof.identity,
                capsule: plan.proof.capsule,
                body: plan.proof.body,
            },
        })) {
            return None;
        }
        self.read_receipt_sequence.set(sequence);
        Some(sequence)
    }

    fn self_chat_offer(&self, account: Scope) -> Option<wire::SelfChatOffer> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(scope) if scope == account)
        {
            return None;
        }
        self.own_chat
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn direct_reactor(&self, account: Scope) -> Option<Scope> {
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(scope) if scope == account)
        {
            return None;
        }
        *self
            .own_direct_reactor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn observed_own_pin(
        &self,
        account: Scope,
        peer: Scope,
        key: Scope,
    ) -> Option<wire::PinObservedAction> {
        if !self.live.load(Ordering::Acquire)
            || self.unlink_requested()
            || self.private_removals_incomplete.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(scope) if scope == account)
        {
            return None;
        }
        self.own_pins
            .lock()
            .ok()?
            .iter()
            .find(|row| row.peer == peer && row.key == key)
            .map(|row| row.action)
    }

    fn submit_message_action(
        &self,
        account: Scope,
        plan: wasabi_backend::whatsapp_text::outgoing_reactions::AuthorizedMessageAction,
    ) -> Option<u64> {
        use wasabi_backend::whatsapp_text::outgoing_reactions::{
            MessageAction, MessageProof, PinAction,
        };
        if !self.live.load(Ordering::Acquire)
            || !matches!(self.status(), Status::Linked(scope) if scope == account)
        {
            return None;
        }
        let direct_removal = if let Some(reviewed) = plan.own_direct_removal {
            if self.direct_reactor(account) != Some(reviewed.actor) {
                return None;
            }
            Some(wire::DirectReactionRemoval {
                actor: reviewed.actor,
                authored_ms: reviewed.authored_ms,
                server_ms: reviewed.server_ms,
                glyph: reviewed.glyph as u8,
            })
        } else {
            None
        };
        let sequence = self.message_action_sequence.get().checked_add(1)?;
        let action = match plan.action {
            MessageAction::Reaction(emoji) => wire::MessageAction::Reaction(emoji as u8),
            MessageAction::Pin(pin) => wire::MessageAction::Pin(match pin {
                PinAction::Hours24 => wire::PinAction::Hours24,
                PinAction::Days7 => wire::PinAction::Days7,
                PinAction::Days30 => wire::PinAction::Days30,
                PinAction::Unpin => wire::PinAction::Unpin,
            }),
        };
        let (group, proof) = match plan.proof {
            MessageProof::Received(proof) => (
                proof.group_actor.map(|actor| wire::GroupMessageTarget {
                    actor,
                    destination: wire::GroupDestination {
                        observed_subject: plan.group_subject,
                    },
                }),
                wire::MessageActionProof::Received(wire::OutQuote {
                    identity: proof.identity,
                    capsule: proof.capsule,
                    body: proof.body,
                }),
            ),
            MessageProof::OwnDirectPin { key, capsule } => (
                None,
                wire::MessageActionProof::OwnDirectPin { key, capsule },
            ),
        };
        if !self.reply(Control::ApplyMessageAction(wire::MessageActionCommand {
            sequence,
            peer: plan.peer,
            route: plan.route,
            action,
            group,
            direct_removal,
            proof,
        })) {
            return None;
        }
        self.message_action_sequence.set(sequence);
        Some(sequence)
    }

    fn change_message_star(
        &self,
        plan: wasabi_backend::whatsapp_text::stars::AuthorizedStar,
    ) -> Option<u64> {
        let sequence = self.star_action_sequence.get().checked_add(1)?;
        use wasabi_backend::whatsapp_text::stars::StarProof;
        let proof = match plan.proof {
            StarProof::ReceivedDirect(proof) => wire::StarTarget::ReceivedDirect(wire::OutQuote {
                identity: proof.identity,
                capsule: proof.capsule,
                body: proof.body,
            }),
            StarProof::OwnDirect {
                key,
                capsule,
                previous,
            } => wire::StarTarget::OwnDirect(wire::OwnDirectStar {
                key,
                capsule,
                previous,
            }),
            StarProof::OwnGroup {
                key,
                capsule,
                previous,
                subject,
            } => wire::StarTarget::OwnGroup(wire::OwnGroupStar {
                key,
                capsule,
                previous,
                destination: wire::GroupDestination {
                    observed_subject: subject,
                },
            }),
        };
        if !self.reply(Control::SetMessageStar(wire::StarCommand {
            sequence,
            peer: plan.peer,
            route: plan.route,
            starred: plan.starred,
            proof,
        })) {
            return None;
        }
        self.star_action_sequence.set(sequence);
        Some(sequence)
    }

    fn change_setting(&self, authorized: AuthorizedSetting) -> Option<u64> {
        let sequence = self.setting_sequence.get().checked_add(1)?;
        if !self.reply(Control::SetChat(wire::SetChat {
            sequence,
            peer: authorized.peer,
            group: authorized.group,
            route: authorized.route,
            setting: match authorized.setting {
                Setting::Archive(value) => wire::Setting::Archive(value),
                Setting::Pin(value) => wire::Setting::Pin(value),
                Setting::MuteUntil(until) => wire::Setting::MuteUntil(until),
                Setting::MuteIndefinitely => wire::Setting::MuteIndefinitely,
                Setting::Unmute => wire::Setting::Unmute,
                Setting::Read(value) => wire::Setting::Read(value),
            },
        })) {
            return None;
        }
        self.setting_sequence.set(sequence);
        Some(sequence)
    }

    fn send(&mut self, plan: AuthorizedText) -> bool {
        let Some(sequence) = self.send_sequence.checked_add(1) else {
            return false;
        };
        if !self.reply(Control::Send(SendText {
            sequence,
            attempt: plan.attempt,
            peer: plan.peer,
            route: plan.route,
            body: plan.body,
            group: plan.group.then_some(wire::GroupDestination {
                observed_subject: plan.group_subject,
            }),
            group_quote_actor: plan.quote.as_ref().and_then(|quote| quote.group_actor),
            quote: plan.quote.map(|quote| wire::OutQuote {
                identity: quote.identity,
                capsule: quote.capsule,
                body: quote.body,
            }),
        })) {
            return false;
        }
        self.send_sequence = sequence;
        true
    }

    fn status(&self) -> Status {
        let observed = {
            let mut status = self.view.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*status, Status::PhoneCode(code) if code.remaining().is_none()) {
                *status = Status::PhoneCodeExpired;
            }
            status.clone()
        };
        if let Status::UnlinkDone(_) = observed {
            return observed;
        }
        if self.unlink_requested() {
            return if self.monitor.is_finished() {
                Status::UnlinkDone(UnlinkOutcome::Unknown)
            } else {
                Status::Unlinking
            };
        }
        if matches!(observed, Status::Finished(_)) {
            return observed;
        }
        if self.monitor.is_finished() {
            return Status::Finished(if self.control.is_none() {
                ConnectionEnd::Stopped
            } else if matches!(observed, Status::Linked(_) | Status::Capturing(_)) {
                ConnectionEnd::Ended
            } else {
                ConnectionEnd::Failed
            });
        }
        if self.control.is_none() || !self.live.load(Ordering::Acquire) {
            return Status::Stopping;
        }
        observed
    }
}

#[derive(Clone, Copy)]
struct UnlinkReview {
    window: u64,
    epoch: u64,
    scope: Scope,
    ticket: Scope,
}

#[derive(Clone, Copy)]
struct FreshReview {
    window: u64,
    record: Retirement,
}

#[derive(Default)]
pub(crate) struct Link {
    root: Option<WorkspaceRoot>,
    has_store: bool,
    session: Option<Session>,
    importing: Option<(u64, Ticket<LinkedCommit>, Option<notifications::Admission>)>,
    observing_groups: Option<(u64, u64, Ticket<Vec<LinkedChat>>)>,
    observing_receipts: Option<(u64, Ticket<Vec<i64>>)>,
    send: send_text::Compose,
    poll_publish: poll_publish::Panel,
    content_share: content_share::Panel,
    poll_vote: poll_vote::Panel,
    picker: contacts::Picker,
    download: download::Download,
    shared_media: shared_media::SharedMedia,
    shared_wallpaper: shared_wallpaper::Local,
    contact_card: contact_card::Panel,
    contact_about: contact_about::Panel,
    recent_calls: recent_calls::Panel,
    location: saved_location::Viewer,
    link_preview: saved_link_preview::Viewer,
    saved_unread: unread::Panel,
    stars: starred::Panel,
    star_action: star_action::Panel,
    reaction_action: reaction_action::Panel,
    reaction_details: reaction_details::Panel,
    read_receipt: read_receipt::Panel,
    delete_for_me: delete_for_me::Panel,
    own_action: own_action::Panel,
    own_clipboard: own_clipboard::Clipboard,
    group_receipts: group_receipts::Panel,
    about: about::Panel,
    display_name: own_display_name::Panel,
    device_inventory: device_inventory::Panel,
    blocked_contacts: blocked_contacts::Panel,
    read_privacy: read_privacy::Panel,
    group_info: group_info::Panel,
    observed_inbox: observed_inbox::Panel,
    notifications: notifications::Panel,
    open: bool,
    armed: bool,
    launch_failed: Option<LaunchFailure>,
    last_end: Option<ConnectionEnd>,
    phone_pair: pair_phone::Review,
    phone_backoff: Option<(Instant, Duration)>,
    unlink_review: Option<UnlinkReview>,
    unlink_result: Option<UnlinkOutcome>,
    link_store: Option<LinkStoreState>,
    fresh_review: Option<FreshReview>,
    fresh_prepared: bool,
    fresh_failed: bool,
}

impl Link {
    pub(crate) fn attach_workspace(&mut self, root: Option<WorkspaceRoot>) {
        // No unlink review or terminal result is transferable between Workspace capabilities.
        self.close();
        self.session = None;
        self.launch_failed = None;
        self.last_end = None;
        self.unlink_result = None;
        self.fresh_prepared = false;
        self.fresh_failed = false;
        self.root = root;
        self.refresh_link_store();
    }

    fn refresh_link_store(&mut self) {
        self.has_store = self.root.as_ref().is_some_and(WorkspaceRoot::has_store);
        self.link_store = self.root.as_ref().and_then(|root| root.link_state().ok());
    }

    pub(crate) fn connection_caption(&self) -> Option<ConnectionCaption> {
        self.root.as_ref()?;
        let (short, description, connected) = match self.session.as_ref().map(Session::status) {
            Some(Status::Linked(_)) => ("Connected", "WhatsApp connection: connected", true),
            Some(
                Status::Starting
                | Status::Qr { .. }
                | Status::PhoneCode(_)
                | Status::PhoneCodeExpired
                | Status::Authenticating
                | Status::Capturing(_),
            ) => ("Opening", "WhatsApp connection: opening", false),
            Some(Status::Stopping) => ("Stopping", "WhatsApp connection: stopping locally", false),
            Some(Status::Unlinking | Status::UnlinkDone(_)) => {
                ("Review", "WhatsApp connection: device unlink status", false)
            }
            Some(Status::Finished(ConnectionEnd::Stopped)) => {
                ("Offline", "WhatsApp connection: stopped locally", false)
            }
            Some(Status::Finished(ConnectionEnd::Observed(end))) => {
                let (short, description) = terminal_status::caption(end);
                (short, description, false)
            }
            Some(Status::Finished(_)) => (
                "Review",
                "WhatsApp connection: ended; open for details",
                false,
            ),
            None if self.unlink_result.is_some()
                || self.link_store == Some(LinkStoreState::UnlinkPending) =>
            {
                ("Review", "WhatsApp connection: device unlink status", false)
            }
            None if matches!(self.link_store, Some(LinkStoreState::Unlinked(_))) => (
                "Offline",
                "WhatsApp connection: device unlink confirmed",
                false,
            ),
            None if matches!(self.link_store, Some(LinkStoreState::Removed(_))) => (
                "Link removed",
                "WhatsApp reported removal of this saved device; review a fresh link",
                false,
            ),
            None if self.link_store == Some(LinkStoreState::RemovalPending) => (
                "Review",
                "WhatsApp connection: incomplete device removal record",
                false,
            ),
            None => {
                if let Some(ConnectionEnd::Observed(end)) = self.last_end
                    && self.launch_failed.is_none()
                {
                    let (short, description) = terminal_status::caption(end);
                    (short, description, false)
                } else if self.launch_failed.is_some()
                    || self.link_store.is_none()
                    || self
                        .last_end
                        .is_some_and(|end| !matches!(end, ConnectionEnd::Stopped))
                {
                    (
                        "Review",
                        "WhatsApp connection: not connected; open for details",
                        false,
                    )
                } else {
                    ("Offline", "WhatsApp connection: not connected", false)
                }
            }
        };
        Some(ConnectionCaption {
            short,
            description,
            connected,
        })
    }

    pub(crate) fn open(&mut self, ctx: &Context) {
        if self.root.is_some() {
            self.open = true;
            self.armed = false;
            self.phone_pair.close();
            self.unlink_review = None;
            self.fresh_review = None;
            self.fresh_failed = false;
            if self.session.is_none() {
                self.refresh_link_store();
            }
            ctx.request_repaint();
        }
    }

    fn reap_finished(&mut self) -> bool {
        let Some(run) = self
            .session
            .as_ref()
            .filter(|run| run.monitor.is_finished())
        else {
            return false;
        };
        // The pump runs before this panel. Let the already-admitted SQLite
        // projections finish before replacing the epoch; nothing is resubmitted.
        if self.importing.is_some()
            || self.observing_groups.is_some()
            || self.observing_receipts.is_some()
        {
            return false;
        }
        match run.status() {
            Status::Finished(end) => {
                if let ConnectionEnd::PhonePairEnded(PhonePairEnd::BackOff(seconds)) = end {
                    self.phone_backoff = Some((Instant::now(), Duration::from_secs(seconds)));
                }
                self.last_end = Some(end);
            }
            Status::UnlinkDone(outcome) => self.unlink_result = Some(outcome),
            _ => return false,
        }
        self.session = None;
        self.shared_wallpaper.clear();
        self.recent_calls.reset();
        self.refresh_link_store();
        if matches!(self.link_store, Some(LinkStoreState::Unlinked(_))) {
            // A matching persisted typed receipt is stronger than a lost
            // response over the pipe from the same held Workspace.
            self.unlink_result = Some(UnlinkOutcome::Confirmed);
        }
        true
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }
    pub(super) fn close(&mut self) {
        self.open = false;
        self.armed = false;
        self.phone_pair.close();
        self.unlink_review = None;
        self.fresh_review = None;
        self.importing = None;
        self.observing_groups = None;
        self.observing_receipts = None;
        self.download.revoke();
        self.shared_media.close();
        self.shared_wallpaper.clear();
        self.contact_card.close();
        self.contact_about.close();
        self.recent_calls.reset();
        self.location.close();
        self.link_preview.close();
        self.saved_unread.close();
        self.stars.close();
        self.star_action.close();
        self.reaction_action.close();
        self.reaction_details.close();
        self.read_receipt.close();
        self.delete_for_me.close();
        self.picker.retire_phone();
        self.picker.retire_group_create();
        self.picker.retire_blocking();
        self.own_action.close();
        self.own_clipboard.close();
        self.group_receipts.close();
        self.about.close();
        self.display_name.close();
        self.device_inventory.close();
        self.blocked_contacts.close();
        self.read_privacy.close();
        self.poll_publish.close();
        self.content_share.close();
        self.poll_vote.close();
        self.group_info.close();
        self.observed_inbox.close();
        if let Some(session) = &mut self.session {
            session.stop();
        }
    }

    pub(super) fn shared_wallpaper_choice(
        &self,
        ctx: &Context,
        durable: &DurableText,
        chat: u64,
    ) -> Option<SharedWallpaperChoice> {
        self.shared_wallpaper
            .choice(ctx, durable, self.session.as_ref(), chat)
    }

    pub(super) fn apply_shared_wallpaper(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        choice: SharedWallpaperChoice,
    ) {
        self.shared_wallpaper
            .apply(ctx, model, durable, self.session.as_ref(), choice);
    }

    pub(super) fn shared_backdrop(
        &self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) -> Option<Color32> {
        let choice = self.shared_wallpaper_choice(ctx, durable, model.active_id()?)?;
        (choice.reset && model.query.trim().is_empty()).then(|| choice.swatch(model.dark))
    }

    pub(super) fn chat_activity(
        &self,
        ctx: &Context,
        durable: &DurableText,
        chat: u64,
    ) -> Option<&'static str> {
        let route = durable.whatsapp_chat_route(chat)?;
        let session = self.session.as_ref()?;
        if !session.live.load(Ordering::Acquire)
            || !matches!(session.status(), Status::Linked(account) if route.account == account)
        {
            return None;
        }
        let now = wire::boot_ns()?;
        let mut rows = session.activity.lock().unwrap_or_else(|e| e.into_inner());
        rows.retain(|row| row.until_ns > now && row.until_ns - now <= wire::ACTIVITY_LIFE_NS);
        let current = rows
            .iter()
            .filter(|row| row.peer == route.peer && row.group == route.group)
            .max_by_key(|row| row.until_ns)?;
        ctx.request_repaint_after(Duration::from_nanos(current.until_ns - now));
        Some(match (route.group, current.kind) {
            (false, wire::ChatActivity::Composing) => "Composing…",
            (false, wire::ChatActivity::Recording) => "Recording audio…",
            (true, wire::ChatActivity::Composing) => "Someone is composing…",
            (true, wire::ChatActivity::Recording) => "Someone is recording audio…",
        })
    }

    pub(super) fn observed_direct_timer(
        &self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) -> Option<&'static str> {
        let chat = model.active_id()?;
        let route = durable.whatsapp_compose_route(chat)?;
        if !durable.is_workspace()
            || route.group
            || route.peer == route.account
            || !model.query.trim().is_empty()
            || !crate::inbox::ordinary_linked_route(ctx, durable, chat)
            || durable.context_chat(chat).is_some()
            || durable.linked_date_open(chat)
            || durable.history_pending(chat)
            || durable.archived_locally(chat)
            || ctx.input(|i| i.viewport().close_requested())
        {
            return None;
        }
        let session = self.session.as_ref()?;
        if !session.live.load(Ordering::Acquire)
            || !matches!(session.status(), Status::Linked(account) if route.account == account)
        {
            return None;
        }
        let mode = session
            .direct_timers
            .lock()
            .ok()?
            .iter()
            .find(|row| row.peer == route.peer)?
            .mode;
        if !session.live.load(Ordering::Acquire)
            || !matches!(session.status(), Status::Linked(account) if route.account == account)
        {
            return None;
        }
        Some(match mode {
            wire::DirectTimerMode::Off => "Disappearing timer seen: Off",
            wire::DirectTimerMode::Day => "Disappearing timer seen: 24 hours",
            wire::DirectTimerMode::Week => "Disappearing timer seen: 7 days",
            wire::DirectTimerMode::NinetyDays => "Disappearing timer seen: 90 days",
        })
    }

    pub(super) fn group_sender_epoch(&self, durable: &DurableText, chat: u64) -> Option<u64> {
        let route = durable
            .whatsapp_compose_route(chat)
            .filter(|route| route.group)?;
        let session = self.session.as_ref()?;
        (!self.open
            && !self.group_info.leave_pending()
            && session.live.load(Ordering::Acquire)
            && !session.private_removals_incomplete.load(Ordering::Acquire)
            && matches!(session.status(), Status::Linked(scope) if scope == route.account))
        .then_some(session.epoch)
    }

    pub(super) fn can_begin_group_sender(&self, durable: &DurableText, chat: u64) -> bool {
        self.importing.is_none() && self.group_sender_epoch(durable, chat).is_some()
    }

    pub(super) fn can_review_saved_unread(&self, durable: &DurableText, chat: u64) -> bool {
        self.saved_unread.can_open(durable, chat)
    }

    pub(super) fn begin_saved_unread(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.saved_unread.open(ctx, durable, model);
    }

    pub(super) fn saved_unread_open(&self) -> bool {
        self.saved_unread.is_open()
    }

    pub(super) fn show_saved_unread(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        let can_open_original = model
            .active_id()
            .and_then(|chat| durable.whatsapp_compose_route(chat))
            .is_some_and(|route| {
                self.session.as_ref().is_none_or(|session| {
                !session.private_removals_incomplete.load(Ordering::Acquire)
                    || matches!(session.status(), Status::Linked(scope) | Status::Capturing(scope)
                        if scope != route.account)
            })
            });
        self.saved_unread
            .show(ctx, durable, model, can_open_original);
    }

    pub(super) fn can_create_group_poll(
        &self,
        ctx: &Context,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        !self.open
            && !self.send_open()
            && !self.poll_publish.pending()
            && !self.content_share.pending()
            && !self.poll_vote.pending()
            && !self.group_info.leave_pending()
            && self.can_send(durable, chat)
            && durable.is_whatsapp_group(chat)
            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
            && durable.context_chat(chat).is_none()
            && !durable.history_pending(chat)
    }

    pub(super) fn begin_group_poll(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        if model
            .active_id()
            .is_some_and(|chat| self.can_create_group_poll(ctx, durable, chat))
        {
            self.poll_publish
                .open(ctx, model, durable, self.session.as_ref());
        }
    }

    fn can_share_content(
        &self,
        ctx: &Context,
        durable: &DurableText,
        chat: u64,
        allow_group: bool,
    ) -> bool {
        !self.open
            && !self.send_open()
            && !self.poll_publish.pending()
            && !self.poll_vote.pending()
            && (!durable.is_whatsapp_group(chat) || !self.group_info.leave_pending())
            && self.can_send(durable, chat)
            && !durable.is_whatsapp_self_chat(chat)
            && self
                .content_share
                .available(ctx, durable, self.session.as_ref(), chat, allow_group)
    }

    pub(super) fn can_share_direct_content(
        &self,
        ctx: &Context,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        self.can_share_content(ctx, durable, chat, false)
    }

    pub(super) fn can_share_static_location(
        &self,
        ctx: &Context,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        self.can_share_content(ctx, durable, chat, true)
    }

    pub(super) fn begin_share_static_location(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        if model
            .active_id()
            .is_some_and(|chat| self.can_share_static_location(ctx, durable, chat))
        {
            self.content_share
                .open_location(ctx, durable, model, self.session.as_ref());
        }
    }

    pub(super) fn begin_share_contact(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        if model
            .active_id()
            .is_some_and(|chat| self.can_share_direct_content(ctx, durable, chat))
        {
            self.content_share
                .open_contact(ctx, durable, model, self.session.as_ref());
        }
    }

    pub(super) fn can_forward_own(&self, ctx: &Context, durable: &DurableText, chat: u64) -> bool {
        !durable.linked_date_open(chat)
            && self.can_change_linked_own(durable, chat)
            && self.can_share_direct_content(ctx, durable, chat)
    }

    pub(super) fn begin_forward_own(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        if model
            .active_id()
            .is_some_and(|chat| self.can_forward_own(ctx, durable, chat))
        {
            self.content_share
                .open_forward(ctx, durable, model, self.session.as_ref(), message);
        }
    }

    pub(super) fn content_share_open(&self) -> bool {
        self.content_share.is_open()
    }

    pub(super) fn show_content_share(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.content_share
            .show(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn begin_saved_link_preview(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        self.link_preview.open(ctx, durable, model, message);
    }

    pub(super) fn saved_link_preview_open(&self) -> bool {
        self.link_preview.is_open()
    }

    pub(super) fn show_saved_link_preview(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.link_preview.show(ctx, durable, model);
    }

    pub(super) fn begin_saved_location(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        self.location.open(ctx, durable, model, message);
    }

    pub(super) fn saved_location_open(&self) -> bool {
        self.location.is_open()
    }

    pub(super) fn show_saved_location(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.location.show(ctx, durable, model);
    }

    pub(super) fn begin_shared_media(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.shared_media.open(ctx, durable, model);
    }

    pub(super) fn can_review_contact_card(
        &self,
        ctx: &Context,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        self.contact_card
            .available(ctx, durable, self.session.as_ref(), chat)
    }

    pub(super) fn begin_contact_card(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.contact_card
            .open(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn contact_card_open(&self) -> bool {
        self.contact_card.is_open()
    }

    pub(super) fn show_contact_card(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.contact_card
            .show(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn can_open_contact_about(
        &self,
        ctx: &Context,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        self.root.is_some()
            && !self.open
            && !self.send.is_open()
            && !self.download.is_open()
            && !self.picker.is_open()
            && self
                .contact_about
                .available(ctx, durable, self.session.as_ref(), chat)
    }

    pub(super) fn begin_contact_about(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        if self.can_open_contact_about(ctx, durable, model.active) {
            self.contact_about
                .open(ctx, durable, model, self.session.as_ref());
        }
    }

    pub(super) fn contact_about_open(&self) -> bool {
        self.contact_about.is_open()
    }

    pub(super) fn show_contact_about(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.contact_about
            .show(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn can_open_recent_calls(&self, durable: &DurableText, chat: u64) -> bool {
        self.recent_calls
            .available(durable, self.session.as_ref(), chat)
    }

    pub(super) fn begin_recent_calls(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.recent_calls
            .open(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn recent_calls_open(&self) -> bool {
        self.recent_calls.is_open()
    }

    pub(super) fn show_recent_calls(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.recent_calls
            .show(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn shared_media_open(&self) -> bool {
        self.shared_media.is_open()
    }

    pub(super) fn show_shared_media(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        let can_review = model
            .active_id()
            .is_some_and(|chat| self.can_download(durable, chat));
        let can_view = model.active_id().is_some_and(|chat| {
            self.download.can_open(
                self.session.as_ref(),
                durable,
                chat,
                wire::MediaPurpose::ViewPng,
            ) && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                && durable.context_chat(chat).is_none()
                && !durable.history_pending(chat)
        });
        let can_play_voice = cfg!(feature = "voice-playback")
            && model.active_id().is_some_and(|chat| {
                self.download.can_open(
                    self.session.as_ref(),
                    durable,
                    chat,
                    wire::MediaPurpose::PlayVoice,
                ) && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                    && durable.context_chat(chat).is_none()
                    && !durable.history_pending(chat)
                    && !durable.linked_date_open(chat)
            });
        let can_open_original = model.active_id()
            .and_then(|chat| durable.whatsapp_saved_route(chat))
            .is_some_and(|route| self.session.as_ref().is_none_or(|session| {
                !matches!(session.status(), Status::Linked(scope) | Status::Capturing(scope) if scope == route.account)
                    || !session.private_removals_incomplete.load(Ordering::Acquire)
            }));
        let actions = shared_media::OpenActions {
            review_copy: can_review,
            view_photo: can_view,
            play_voice: can_play_voice,
            open_original: can_open_original,
        };
        if let Some(choice) = self.shared_media.show(ctx, durable, model, actions) {
            self.download
                .open_saved(ctx, model, durable, self.session.as_ref(), choice);
        }
    }

    pub(super) fn can_download(&self, durable: &DurableText, chat: u64) -> bool {
        self.download.can_open(
            self.session.as_ref(),
            durable,
            chat,
            wire::MediaPurpose::Save,
        )
    }

    pub(super) fn begin_download(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        id: u64,
    ) {
        self.download
            .open(ctx, model, durable, self.session.as_ref(), id);
    }

    #[cfg(feature = "voice-playback")]
    pub(super) fn prune_voice_playback(
        &mut self,
        ctx: &Context,
        durable: Option<&DurableText>,
        model: &Model,
    ) {
        let allowed = if self.is_open() { None } else { durable };
        self.download
            .prune_voice(ctx, model, allowed, self.session.as_ref());
    }

    pub(super) fn download_open(&self) -> bool {
        self.download.is_open()
    }

    pub(super) fn show_download(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        self.download
            .show(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn pump_download(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        self.download
            .poll(ctx, model, durable, self.session.as_mut());
    }

    pub(super) fn compose_state(&self, durable: &DurableText, chat: u64) -> Option<ComposeState> {
        let scope = durable.whatsapp_chat_scope(chat)?;
        if durable.archived_locally(chat) {
            return Some(ComposeState::Archived);
        }
        if durable.whatsapp_compose_route(chat).is_none() {
            return Some(ComposeState::StorageUnavailable);
        }
        let status = self.session.as_ref().map(Session::status);
        Some(match status {
            Some(Status::Linked(account)) if account != scope => ComposeState::OtherAccount,
            Some(Status::Linked(account))
                if durable.is_whatsapp_self_chat(chat)
                    && !self
                        .session
                        .as_ref()
                        .and_then(|worker| worker.self_chat_offer(account))
                        .is_some_and(|offer| offer.can_send) =>
            {
                ComposeState::SelfSendUnavailable
            }
            Some(Status::Linked(_))
                if self.send.busy()
                    || self.poll_publish.pending()
                    || self.content_share.pending()
                    || self.group_info.member_action_pending() =>
            {
                ComposeState::Busy
            }
            Some(Status::Linked(_)) if self.send.can_open(self.session.as_ref(), durable, chat) => {
                ComposeState::Ready
            }
            Some(
                Status::Starting
                | Status::Qr { .. }
                | Status::PhoneCode(_)
                | Status::PhoneCodeExpired
                | Status::Authenticating
                | Status::Capturing(_)
                | Status::Stopping
                | Status::Unlinking,
            ) => ComposeState::SessionChanging,
            _ => ComposeState::Offline,
        })
    }

    pub(super) fn can_send(&self, durable: &DurableText, chat: u64) -> bool {
        self.compose_state(durable, chat) == Some(ComposeState::Ready)
    }

    pub(super) fn begin_send(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        if model
            .active_id()
            .is_some_and(|chat| self.can_send(durable, chat))
        {
            self.send.open(ctx, model, durable, self.session.as_ref());
        }
    }

    pub(super) fn can_begin_quoted_send(&self, durable: &DurableText, chat: u64) -> bool {
        !self.send_open() && self.can_send(durable, chat)
    }

    pub(super) fn begin_quoted_send(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        if model
            .active_id()
            .is_some_and(|chat| self.can_begin_quoted_send(durable, chat))
        {
            self.send
                .open_reply(ctx, model, durable, self.session.as_ref(), message);
        }
    }

    pub(super) fn send_open(&self) -> bool {
        self.send.is_open() || self.poll_publish.is_open()
    }

    pub(super) fn send_modal_open(&self) -> bool {
        self.send.modal_open() || self.poll_publish.is_open()
    }

    pub(super) fn inline_send_open(&self, chat: u64) -> bool {
        self.send.inline_open(chat)
    }

    pub(super) fn show_inline_send(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        durable: &DurableText,
        ordinary: bool,
    ) {
        self.send
            .show_inline(ui, model, durable, self.session.as_ref(), ordinary);
        self.open_requested_poll(ui.ctx(), model, durable);
    }

    pub(super) fn show_send(&mut self, ctx: &Context, model: &Model, durable: &DurableText) {
        if self.poll_publish.is_open() {
            self.poll_publish
                .show(ctx, model, durable, self.session.as_ref());
            return;
        }
        self.send.show(ctx, model, durable, self.session.as_ref());
        self.open_requested_poll(ctx, model, durable);
    }

    fn open_requested_poll(&mut self, ctx: &Context, model: &Model, durable: &DurableText) {
        if self.send.take_poll_request() && !self.send.busy() {
            self.poll_publish
                .open(ctx, model, durable, self.session.as_ref());
        }
    }

    pub(super) fn send_notice(&self, chat: u64) -> Option<&'static str> {
        self.send.notice(chat)
    }

    pub(super) fn revoke_send_view(&mut self, ctx: &Context) {
        self.poll_publish.close();
        if self.send.is_open() {
            self.send.hide(ctx);
        }
    }

    pub(super) fn observed_inbox_available(&self) -> bool {
        !self.open
            && !self.send.is_open()
            && !self.download.is_open()
            && !self.stars.is_open()
            && !self.picker.is_open()
            && self.observed_inbox.available(self.session.as_ref())
    }

    pub(super) fn begin_observed_inbox(&mut self, ctx: &Context, durable: &DurableText) {
        if self.observed_inbox_available() {
            self.observed_inbox
                .open(ctx, durable, self.session.as_ref());
        }
    }

    pub(super) fn observed_inbox_open(&self) -> bool {
        self.observed_inbox.is_open()
    }

    pub(super) fn show_observed_inbox(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
    ) -> Option<u64> {
        self.observed_inbox
            .show(ctx, durable, self.session.as_ref())
    }

    pub(super) fn can_open_group_info(&self, durable: &DurableText, chat: u64) -> bool {
        !self.open
            && !self.send.is_open()
            && !self.send.busy()
            && !self.picker.is_open()
            && !self.download.is_open()
            && !self.own_action.is_open()
            && !self.reaction_action.is_open()
            && !self.star_action.is_open()
            && !self.stars.is_open()
            && !self.observed_inbox_open()
            && !self.linked_notifications_open()
            && self
                .group_info
                .available(self.session.as_ref(), durable, chat)
    }

    pub(super) fn begin_group_info(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        if self.can_open_group_info(durable, model.active) {
            self.group_info
                .open(ctx, model, durable, self.session.as_ref());
        }
    }

    pub(super) fn group_info_open(&self) -> bool {
        self.group_info.is_open()
    }

    pub(super) fn show_group_info(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        let reads_settled = self.importing.is_none() && self.observing_groups.is_none();
        self.group_info
            .show(ctx, model, durable, self.session.as_ref(), reads_settled);
    }

    pub(super) fn can_change_linked_own(&self, durable: &DurableText, chat: u64) -> bool {
        !self.open
            && !self.send.is_open()
            && !self.download.is_open()
            && !self.stars.is_open()
            && !self.star_action.is_open()
            && !self.reaction_action.is_open()
            && !self.own_action.is_open()
            && !self.group_receipts.is_open()
            && !self.picker.is_open()
            && !self.observed_inbox_open()
            && !self.linked_notifications_open()
            && self
                .own_action
                .available(self.session.as_ref(), durable, chat)
    }

    pub(super) fn can_copy_own(&self, durable: &DurableText, chat: u64) -> bool {
        self.root.is_some()
            && self.importing.is_none()
            && !self.delete_for_me.pending()
            && self.can_change_linked_own(durable, chat)
            && durable.whatsapp_compose_route(chat).is_some_and(|route| {
                !route.group
                    && route.peer != route.account
                    && self.session.as_ref().is_some_and(|session| {
                        !session.private_removals_incomplete.load(Ordering::Acquire)
                            && session.direct_timers.lock().is_ok_and(|timers| {
                                // Positive disappearing evidence vetoes Copy. A
                                // missing timer is not itself any permission.
                                !timers.iter().any(|timer| {
                                    timer.peer == route.peer
                                        && timer.mode != wire::DirectTimerMode::Off
                                })
                            })
                    })
            })
    }

    pub(super) fn own_copy_target(&self) -> Option<u64> {
        self.own_clipboard.target()
    }

    pub(super) fn begin_own_copy(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        id: u64,
    ) {
        if self.can_copy_own(durable, model.active)
            && let Some(session) = &self.session
        {
            self.own_clipboard.start(ctx, durable, model, session, id);
        }
    }

    pub(super) fn finish_own_copy(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        visible: Option<u64>,
    ) {
        if self.own_clipboard.target().is_none() {
            return;
        }
        if let Some(id) = visible.filter(|_| self.can_copy_own(durable, model.active)) {
            self.own_clipboard
                .finish(ctx, durable, model, self.session.as_ref(), id);
        } else {
            self.own_clipboard.close();
        }
    }

    pub(super) fn begin_linked_own(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        id: u64,
        delete: bool,
    ) {
        use wasabi_backend::whatsapp_text::own_mutations::Kind;
        if self.can_change_linked_own(durable, model.active) {
            let kind = if delete {
                Kind::DeleteForEveryone
            } else {
                Kind::Edit
            };
            self.own_action
                .open(ctx, model, durable, self.session.as_ref(), (id, kind));
        }
    }

    pub(super) fn begin_group_receipts(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        id: u64,
    ) {
        if self.can_change_linked_own(durable, model.active) {
            self.group_receipts
                .open(ctx, durable, model, self.session.as_ref(), id);
        }
    }

    pub(super) fn group_receipts_open(&self) -> bool {
        self.group_receipts.is_open()
    }

    pub(super) fn show_group_receipts(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.group_receipts
            .show(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn linked_own_open(&self) -> bool {
        self.own_action.is_open()
    }

    pub(super) fn show_linked_own(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        self.own_action
            .show(ctx, model, durable, self.session.as_ref());
    }

    pub(super) fn can_review_poll_vote(&self, durable: &DurableText, chat: u64) -> bool {
        !self.open
            && (!durable.is_whatsapp_group(chat)
                || (!self.group_info.leave_pending() && !self.group_info.member_action_pending()))
            && !self.send.is_open()
            && !self.send.busy()
            && !self.poll_publish.pending()
            && !self.content_share.pending()
            && !self.picker.is_open()
            && !self.download.is_open()
            && !self.group_info.is_open()
            && self
                .poll_vote
                .available(self.session.as_ref(), durable, chat)
    }

    pub(super) fn begin_poll_vote(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        if self.can_review_poll_vote(durable, model.active) {
            self.poll_vote
                .open(ctx, durable, model, self.session.as_ref(), message);
        }
    }

    pub(super) fn poll_vote_open(&self) -> bool {
        self.poll_vote.is_open()
    }

    pub(super) fn show_poll_vote(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        self.poll_vote
            .show(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn can_delete_for_me(&self, durable: &DurableText, chat: u64) -> bool {
        !self.open
            && !self.send.is_open()
            && !self.send.busy()
            && !self.picker.is_open()
            && !self.download.is_open()
            && !self.group_info.is_open()
            && !self.read_receipt.is_open()
            && self
                .delete_for_me
                .available(self.session.as_ref(), durable, chat)
    }

    pub(super) fn private_removals_notice(&self) -> Option<&'static str> {
        self.session.as_ref()
            .filter(|worker|worker.private_removals_incomplete.load(Ordering::Acquire))
            .map(|_|"Some WhatsApp removals couldn’t be recorded in this connection. Delete for me is unavailable here.")
    }

    pub(super) fn begin_delete_for_me(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        if self.can_delete_for_me(durable, model.active) {
            self.delete_for_me
                .open(ctx, model, durable, self.session.as_ref(), message);
        }
    }

    pub(super) fn delete_for_me_open(&self) -> bool {
        self.delete_for_me.is_open()
    }

    pub(super) fn show_delete_for_me(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.delete_for_me
            .show(ctx, model, durable, self.session.as_ref());
    }

    pub(super) fn can_share_read_receipt(&self, durable: &DurableText, chat: u64) -> bool {
        !self.open
            && !self.send.is_open()
            && !self.send.busy()
            && !self.picker.is_open()
            && !self.download.is_open()
            && !self.own_action.is_open()
            && !self.group_info.is_open()
            && !self.reaction_action.is_open()
            && !self.star_action.is_open()
            && !self.stars.is_open()
            && !self.observed_inbox_open()
            && !self.linked_notifications_open()
            && self
                .read_receipt
                .available(self.session.as_ref(), durable, chat)
    }

    pub(super) fn begin_read_receipt(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        id: u64,
    ) {
        if self.can_share_read_receipt(durable, model.active) {
            self.read_receipt
                .open(ctx, model, durable, self.session.as_ref(), id);
        }
    }

    pub(super) fn read_receipt_open(&self) -> bool {
        self.read_receipt.is_open()
    }

    pub(super) fn show_read_receipt(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.read_receipt
            .show(ctx, model, durable, self.session.as_ref());
    }

    pub(super) fn can_send_linked_reaction(&self, durable: &DurableText, chat: u64) -> bool {
        !self.open
            && !self.group_info.is_open()
            && !self.group_info.leave_pending()
            && !self.group_info.member_action_pending()
            && !self.send.is_open()
            && !self.download.is_open()
            && !self.stars.is_open()
            && !self.star_action.is_open()
            && !self.picker.is_open()
            && !self.observed_inbox_open()
            && self
                .reaction_action
                .available(self.session.as_ref(), durable, chat)
    }

    pub(super) fn can_review_linked_reactions(&self, durable: &DurableText, chat: u64) -> bool {
        self.importing.is_none()
            && self.picker.catalogue_stable()
            && !self.reaction_action.is_open()
            && self.can_send_linked_reaction(durable, chat)
            && self
                .reaction_details
                .available(self.session.as_ref(), durable, chat)
    }

    pub(super) fn begin_linked_reaction_details(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        if self.can_review_linked_reactions(durable, model.active) {
            self.reaction_details.open(
                ctx,
                durable,
                model,
                self.session.as_ref(),
                self.picker.catalogue_generation(),
                message,
            );
        }
    }

    pub(super) fn linked_reaction_details_open(&self) -> bool {
        self.reaction_details.is_open()
    }

    pub(super) fn show_linked_reaction_details(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        let catalogue = self
            .picker
            .catalogue_stable()
            .then(|| self.picker.catalogue_generation());
        self.reaction_details
            .show(ctx, durable, model, self.session.as_ref(), catalogue);
    }

    pub(super) fn begin_linked_reaction(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        if self.can_send_linked_reaction(durable, model.active) {
            self.reaction_action
                .open(ctx, durable, model, self.session.as_ref(), message);
        }
    }

    pub(super) fn begin_linked_message_pin(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        if self.can_send_linked_reaction(durable, model.active) {
            self.reaction_action
                .open_pin(ctx, durable, model, self.session.as_ref(), message);
        }
    }

    pub(super) fn linked_reaction_open(&self) -> bool {
        self.reaction_action.is_open()
    }

    pub(super) fn show_linked_reaction(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.reaction_action
            .show(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn can_change_linked_star(&self, durable: &DurableText, chat: u64) -> bool {
        !self.open
            && !self.send.is_open()
            && !self.download.is_open()
            && !self.stars.is_open()
            && !self.picker.is_open()
            && !self.observed_inbox_open()
            && self
                .star_action
                .available(self.session.as_ref(), durable, chat)
    }

    pub(super) fn begin_linked_star_action(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        if self.can_change_linked_star(durable, model.active) {
            self.star_action.open(
                ctx,
                durable,
                model,
                self.session.as_ref(),
                message,
                self.stars.revision(),
            );
        }
    }

    pub(super) fn linked_star_action_open(&self) -> bool {
        self.star_action.is_open()
    }

    pub(super) fn show_linked_star_action(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.star_action.show(
            ctx,
            durable,
            model,
            self.session.as_ref(),
            self.stars.revision(),
        );
    }

    pub(super) fn can_open_linked_stars(&self, durable: &DurableText, chat: u64) -> bool {
        !self.open
            && !self.send.is_open()
            && !self.download.is_open()
            && self.stars.can_open(self.session.as_ref(), durable, chat)
    }

    pub(super) fn open_linked_stars(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        if self.can_open_linked_stars(durable, model.active) {
            self.stars.open(ctx, durable, model, self.session.as_ref());
        }
    }

    pub(super) fn can_open_linked_account_stars(&self, durable: &DurableText) -> bool {
        self.root.is_some()
            && durable.is_workspace()
            && !self.open
            && !self.send.is_open()
            && !self.download.is_open()
            && !self.picker.is_open()
            && !self.stars.is_open()
            && self.session.as_ref().is_some_and(|worker| {
                worker.live.load(Ordering::Acquire) && matches!(worker.status(), Status::Linked(_))
            })
    }

    pub(super) fn open_linked_account_stars(&mut self, ctx: &Context, durable: &DurableText) {
        if self.can_open_linked_account_stars(durable) {
            self.stars.open_account(ctx, durable, self.session.as_ref());
        }
    }

    pub(super) fn linked_stars_open(&self) -> bool {
        self.stars.is_open()
    }

    pub(super) fn show_linked_stars(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) {
        self.stars.show(ctx, durable, model, self.session.as_ref());
    }

    pub(super) fn linked_notifications_available(&self) -> bool {
        !self.open
            && !self.send.is_open()
            && !self.download.is_open()
            && !self.stars.is_open()
            && !self.picker.is_open()
            && !self.observed_inbox_open()
            && self.notifications.available()
    }

    pub(super) fn begin_linked_notifications(&mut self, ctx: &Context) {
        if self.linked_notifications_available() {
            self.notifications.open(ctx);
        }
    }

    pub(super) fn linked_notification_count(&self) -> usize {
        self.notifications.count()
    }

    pub(super) fn linked_notifications_open(&self) -> bool {
        self.notifications.is_open()
    }

    pub(super) fn show_linked_notifications(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
    ) -> Option<u64> {
        self.notifications
            .show(ctx, durable, model, self.session.as_ref())
    }

    pub(super) fn reset_linked_notifications(&mut self, ctx: &Context) {
        self.notifications.stop(ctx);
    }

    pub(super) fn pump(&mut self, ctx: &Context, durable: &mut DurableText, model: &mut Model) {
        self.saved_unread.poll_retired(ctx);
        self.notifications.sync(ctx, durable, self.session.as_ref());
        self.poll_intake(ctx, durable, model);
        self.own_clipboard
            .prune(ctx, durable, model, self.session.as_ref());
        self.recent_calls.poll(ctx, durable, self.session.as_ref());
        self.contact_about
            .poll(ctx, durable, model, self.session.as_ref());
        self.shared_wallpaper
            .reconcile(ctx, model, durable, self.session.as_ref());
        self.send.poll(ctx, self.session.as_mut(), durable, model);
        self.picker.poll(ctx, self.session.as_mut(), durable);
        self.device_inventory
            .poll(ctx, durable, self.session.as_ref());
        self.blocked_contacts.poll(
            ctx,
            durable,
            self.session.as_ref(),
            self.picker.catalogue_generation(),
        );
        self.poll_groups(ctx, durable, model);
        self.poll_receipts(ctx, durable);
        self.stars.poll(ctx, self.session.as_ref(), durable);
        self.star_action.poll(ctx, self.session.as_ref());
        self.reaction_action.poll(ctx, self.session.as_ref());
        self.reaction_details.poll(ctx, self.session.as_ref());
        self.read_receipt.poll(ctx, self.session.as_ref());
        self.delete_for_me.poll(ctx, self.session.as_ref());
        self.own_action.poll(ctx, self.session.as_ref());
        self.group_receipts.poll(ctx, self.session.as_ref());
        self.about.poll(ctx, self.session.as_ref());
        self.display_name.poll(ctx, self.session.as_ref());
        self.read_privacy.poll(ctx, self.session.as_ref());
        self.poll_publish.poll(ctx, self.session.as_ref());
        self.content_share.poll(ctx, self.session.as_ref());
        self.poll_vote.poll(ctx, self.session.as_ref());
        self.contact_card
            .poll(ctx, durable, model, self.session.as_ref());
        self.group_info
            .poll(ctx, model, durable, self.session.as_ref());
        self.observed_inbox
            .poll(ctx, self.session.as_ref(), durable);
    }

    fn poll_receipts(&mut self, ctx: &Context, durable: &mut DurableText) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if self
            .observing_receipts
            .as_ref()
            .is_some_and(|(epoch, _)| *epoch != session.epoch)
        {
            self.observing_receipts = None;
        }
        if let Some((_, ticket)) = &self.observing_receipts {
            let Some(result) = ticket.poll() else {
                ctx.request_repaint_after(Duration::from_millis(45));
                return;
            };
            self.observing_receipts = None;
            if let Ok(chats) = result {
                if !chats.is_empty() {
                    self.stars.invalidate();
                    self.observed_inbox.invalidate();
                }
                for chat in chats {
                    durable.refresh_whatsapp_history(chat as u64);
                    durable.outbound_review_changed(chat as u64);
                }
                ctx.request_repaint();
            }
        }
        if let Ok(batch) = session.receipt_rows.try_recv()
            && matches!(session.status(),Status::Linked(scope) if scope==batch.scope)
            && let Ok(ticket) = durable.apply_whatsapp_receipts(batch.scope, batch.rows)
        {
            self.observing_receipts = Some((session.epoch, ticket));
            ctx.request_repaint_after(Duration::from_millis(45));
        }
    }

    fn poll_groups(&mut self, ctx: &Context, durable: &mut DurableText, model: &mut Model) {
        let Some(session) = &mut self.session else {
            return;
        };
        if self
            .observing_groups
            .as_ref()
            .is_some_and(|(epoch, _, _)| *epoch != session.epoch)
        {
            self.observing_groups = None;
        }
        if let Some((_, batch, ticket)) = &self.observing_groups {
            let Some(result) = ticket.poll() else {
                ctx.request_repaint_after(Duration::from_millis(45));
                return;
            };
            let batch = *batch;
            self.observing_groups = None;
            let stored = match result {
                Ok(rows) => {
                    if !rows.is_empty() {
                        self.observed_inbox.invalidate();
                    }
                    durable.project_whatsapp_group_facts(model, rows);
                    true
                }
                Err(_) => false,
            };
            if !session.reply(Control::SavedGroups { batch, stored }) {
                session.stop();
            }
            ctx.request_repaint();
        }
        let Status::Linked(scope) = session.status() else {
            return;
        };
        if let Ok(batch) = session.group_rows.try_recv() {
            let sequence = batch.sequence;
            let may_change_stars = batch
                .rows
                .iter()
                .any(|row| matches!(&row.fact, wire::GroupFact::Disappearing(_)));
            if batch.scope == scope {
                self.star_action.group_facts_changed(scope, &batch.rows);
                self.group_info.mention_group_changed(scope, &batch.rows);
            }
            if batch.scope == scope
                && let Ok(ticket) = durable.ingest_whatsapp_group_facts(scope, batch.rows)
            {
                if may_change_stars {
                    self.stars.invalidate();
                }
                self.observing_groups = Some((session.epoch, sequence, ticket));
            } else if !session.reply(Control::SavedGroups {
                batch: sequence,
                stored: false,
            }) {
                session.stop();
            }
            ctx.request_repaint();
        }
    }

    pub(super) fn directory_available(&self) -> bool {
        !self.send.busy() && self.picker.available(self.session.as_ref())
    }

    pub(super) fn begin_directory(&mut self, ctx: &Context) {
        if self.directory_available() {
            self.picker.open(ctx, self.session.as_ref());
        }
    }

    pub(super) fn directory_open(&self) -> bool {
        self.picker.is_open()
    }

    pub(super) fn show_directory(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
    ) -> Option<LinkedChat> {
        self.picker.show(ctx, self.session.as_ref(), durable)
    }

    pub(super) fn revoke_directory(&mut self, ctx: &Context) {
        if self.picker.is_open() {
            self.picker.close(ctx);
        }
    }

    fn poll_intake(&mut self, ctx: &Context, durable: &mut DurableText, model: &mut Model) {
        let Some(session) = &mut self.session else {
            return;
        };
        if let Some((batch, ticket, notify)) = &self.importing {
            let Some(result) = ticket.poll() else {
                ctx.request_repaint_after(Duration::from_millis(40));
                return;
            };
            let batch = *batch;
            let notify = *notify;
            self.importing = None;
            let (stored, new_media, new_vote_polls) = if let Ok(committed) = result {
                if !committed.chats.is_empty() || !committed.lifecycle.is_empty() {
                    self.stars.invalidate();
                }
                if !committed.chats.is_empty() {
                    self.observed_inbox.invalidate();
                }
                for chat in &committed.chats {
                    if chat.peer == chat.scope {
                        durable.outbound_review_changed(chat.conversation as u64);
                    }
                }
                durable.project_whatsapp_changes(model, committed.chats);
                for chat in committed.reaction_chats {
                    durable.refresh_whatsapp_reactions(chat as u64);
                }
                for change in &committed.lifecycle {
                    self.saved_unread.changed_chat(change.chat);
                    durable.linked_find_changed_chat(change.chat);
                    durable.outbound_review_changed(change.chat as u64);
                    let removed = matches!(
                        &change.change,
                        wasabi_backend::whatsapp_text::lifecycle::Change::Revoked
                            | wasabi_backend::whatsapp_text::lifecycle::Change::RemovedForMe
                    );
                    self.link_preview
                        .revoke(change.chat as u64, change.message as u64);
                    self.shared_media.saved_message_changed(
                        change.chat as u64,
                        change.message as u64,
                        removed,
                    );
                    if removed {
                        self.notifications.revoke(ctx, change.chat, change.message);
                        self.location
                            .revoke(change.chat as u64, change.message as u64);
                        self.poll_vote
                            .revoke(change.chat as u64, change.message as u64);
                    }
                    self.download
                        .revoke_message(change.chat as u64, change.message as u64);
                    self.send
                        .revoke_quote(change.chat as u64, change.message as u64);
                    self.star_action
                        .revoke(change.chat as u64, change.message as u64);
                    self.reaction_action
                        .revoke(change.chat as u64, change.message as u64);
                    self.read_receipt
                        .revoke(change.chat as u64, change.message as u64);
                    self.delete_for_me
                        .revoke(change.chat as u64, change.message as u64);
                    self.own_action
                        .changed(change.chat as u64, change.message as u64);
                }
                durable.project_whatsapp_lifecycle(model, committed.lifecycle);
                if let Some(notify) = notify {
                    self.notifications
                        .committed(ctx, durable, session, notify, committed.arrivals);
                }
                (true, committed.new_media, committed.new_vote_polls)
            } else {
                (false, Vec::new(), Vec::new())
            };
            if !session.reply(Control::Committed {
                batch,
                stored,
                new_media,
                new_vote_polls,
            }) {
                session.stop();
            }
            ctx.request_repaint();
        }
        let Ok(received) = session.batches.try_recv() else {
            return;
        };
        if !matches!(session.status(), Status::Linked(current) | Status::Capturing(current) if current == received.scope)
        {
            return;
        }
        if self
            .reaction_details
            .affected(received.scope, &received.reactions, &received.events)
        {
            self.reaction_details.close();
            ctx.request_repaint();
        }
        self.own_clipboard
            .cancel_changed(received.scope, &received.events);
        let lifecycle = !received.events.is_empty();
        self.group_info
            .mention_messages_changed(received.scope, &received.events);
        durable.hide_changing_group_mentions(received.scope, &received.events);
        durable.revoke_changed_group_sender(ctx, received.scope, &received.events);
        let affects_find = durable.linked_find_affected(received.scope, &received.events);
        let affects_send_review =
            durable.outbound_review_affected(received.scope, &received.events);
        if self.saved_unread.affected(received.scope, &received.events) {
            self.saved_unread.changed();
        }
        let affects_star = self
            .star_action
            .affected_by_lifecycle(received.scope, &received.events);
        let affects_reaction = self
            .reaction_action
            .affected_by_lifecycle(received.scope, &received.events)
            || session.direct_reactor(received.scope).is_some_and(|actor| {
                self.reaction_action.affected_by_own_direct(
                    received.scope,
                    actor,
                    &received.reactions,
                )
            });
        let affect_own = self.own_action.affected(received.scope, &received.events);
        self.content_share
            .cancel_forward_if_changed(received.scope, &received.events);
        let affect_group_receipts = self
            .group_receipts
            .affected(received.scope, &received.events);
        let affect_receipt = self.read_receipt.affected(received.scope, &received.events);
        let affect_removal = self
            .delete_for_me
            .affected(received.scope, &received.events);
        self.download
            .revoke_preview_on_pending(received.scope, &received.events);
        self.link_preview
            .revoke_pending(received.scope, &received.events);
        self.shared_media
            .lifecycle_changing(received.scope, &received.events);
        let affect_vote = self.poll_vote.affected(received.scope, &received.events);
        let notify = self
            .notifications
            .admission(ctx, durable, session, received.scope);
        match durable.admit_whatsapp_text(
            received.scope,
            received.rows,
            received.reactions,
            received.events,
            notify.map(|stamp| stamp.window),
        ) {
            Ok(ticket) => {
                if lifecycle {
                    self.stars.invalidate();
                }
                if affects_star {
                    self.star_action.close();
                }
                if affects_reaction {
                    self.reaction_action.close();
                }
                if affects_find {
                    durable.invalidate_linked_find();
                }
                if affects_send_review {
                    durable.invalidate_outbound_review();
                }
                if affect_receipt {
                    self.read_receipt.close();
                }
                if affect_removal {
                    self.delete_for_me.close();
                }
                if affect_vote {
                    self.poll_vote.close();
                }
                if affect_own {
                    self.own_action.close();
                }
                if affect_group_receipts {
                    self.group_receipts.close();
                }
                self.importing = Some((received.batch, ticket, notify));
            }
            Err(_) => {
                if !session.reply(Control::Committed {
                    batch: received.batch,
                    stored: false,
                    new_media: Vec::new(),
                    new_vote_polls: Vec::new(),
                }) {
                    session.stop();
                }
            }
        }
        ctx.request_repaint();
    }

    fn unlink_target(&self, ctx: &Context) -> Option<UnlinkReview> {
        let session = self.session.as_ref()?;
        if self.root.is_none()
            || self.importing.is_some()
            || self.send.busy()
            || self.download.is_open()
            || self.contact_card.is_open()
            || self.contact_about.busy()
            || self.group_info.is_open()
            || self.read_receipt.is_open()
            || self.delete_for_me.is_open()
            || self.delete_for_me.pending()
            || self.own_action.is_open()
            || self.group_receipts.is_open()
            || self.star_action.is_open()
            || self.reaction_action.is_open()
            || self.reaction_details.is_open()
            || self.picker.phone_pending()
            || self.picker.group_create_pending()
            || self.picker.blocking_pending()
            || self.device_inventory.pending()
            || self.device_inventory.is_open()
            || self.blocked_contacts.pending()
            || self.about.pending()
            || self.about.is_open()
            || self.display_name.pending()
            || self.display_name.is_open()
            || self.read_privacy.pending()
            || self.read_privacy.is_open()
            || self.poll_publish.is_open()
            || self.poll_publish.pending()
            || self.content_share.is_open()
            || self.content_share.pending()
            || self.poll_vote.is_open()
            || self.poll_vote.pending()
            || self.group_info.leave_pending()
            || self.group_info.member_action_pending()
            || ctx.input(|i| i.viewport().close_requested())
        {
            return None;
        }
        let (scope, ticket) = session.unlink_target()?;
        Some(UnlinkReview {
            window: crate::shell::view_session_id(ctx),
            epoch: session.epoch,
            scope,
            ticket,
        })
    }

    fn show_unlink_review(&mut self, ctx: &Context, review: UnlinkReview) {
        let current = self.unlink_target(ctx).is_some_and(|target| {
            (target.window, target.epoch, target.scope, target.ticket)
                == (review.window, review.epoch, review.scope, review.ticket)
        });
        let dialog=egui::Modal::new(Id::new(("whatsapp-unlink-review",review.window,review.epoch))).show(ctx,|ui|{
            ui.set_width(420.0);
            ui.heading("Unlink this device from WhatsApp?");
            ui.label("This asks WhatsApp to remove only this connected Wasabi device from Linked Devices and stop its session.");
            ui.weak("Saved chats, drafts and local protocol files won’t be deleted. This is different from Stop locally.");
            if !current {ui.label("This exact companion is not available for unlinking right now.");}
            let cancel=ui.button("Keep this device linked").clicked();
            let confirm=ui.add_enabled(self.armed&&current,egui::Button::new("Confirm unlink on WhatsApp"));
            (cancel,star_action::fresh_activation(ctx,&confirm))
        });
        if dialog.should_close() || dialog.inner.0 {
            self.unlink_review = None;
            self.armed = false;
            ctx.request_repaint();
        } else if dialog.inner.1 && current {
            self.unlink_review = None;
            self.armed = false;
            if !self.session.as_ref().is_some_and(|session| {
                session.epoch == review.epoch && session.unlink(review.scope, review.ticket)
            }) {
                self.unlink_result = Some(UnlinkOutcome::NotStarted);
            }
            ctx.request_repaint();
        }
    }

    fn review_fresh_link(&mut self, ctx: &Context, record: Retirement) {
        if self.session.is_none()
            && self.link_store.and_then(LinkStoreState::retirement) == Some(record)
        {
            self.fresh_review = Some(FreshReview {
                window: crate::shell::view_session_id(ctx),
                record,
            });
            self.unlink_result = None;
            self.armed = false;
            self.fresh_failed = false;
            ctx.request_repaint();
        }
    }

    fn show_fresh_review(&mut self, ctx: &Context, review: FreshReview) {
        let owned = self.session.is_none()
            && crate::shell::view_session_id(ctx) == review.window
            && self.link_store.and_then(LinkStoreState::retirement) == Some(review.record)
            && !ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape));
        let dialog=egui::Modal::new(Id::new(("whatsapp-fresh-link",review.window))).show(ctx,|ui|{
            ui.set_width(420.0);
            ui.heading("Prepare a fresh WhatsApp link?");
            let recorded = match review.record {
                Retirement::Unlinked(_) => "Wasabi saved WhatsApp’s confirmation of the requested unlink",
                Retirement::Removed(_) => "Wasabi saved WhatsApp’s report that this exact device was removed",
            };
            if let Ok(at)=jiff::Timestamp::from_millisecond(review.record.recorded_ms()){
                ui.weak(format!("{recorded} at {at} (UTC)."));
            } else {
                ui.weak(format!("{recorded}."));
            }
            ui.label("The old protocol store and all of its files will be preserved under a separate local name and won’t be reused. No saved chats, messages or drafts are deleted.");
            ui.label("The fresh link has its own protocol identity. Previous linked chats stay local and aren’t automatically attached to it.");
            ui.weak("This does not contact WhatsApp. Choose a linking method separately afterward.");
            let cancel=ui.button("Keep the existing store in place").clicked();
            let button=ui.add_enabled(self.armed&&owned,egui::Button::new("Preserve old store and continue"));
            (cancel,star_action::fresh_activation(ctx,&button))
        });
        if dialog.should_close() || dialog.inner.0 || !owned {
            self.fresh_review = None;
            self.armed = false;
            ctx.request_repaint();
            return;
        }
        if dialog.inner.1 {
            self.fresh_review = None;
            self.armed = false;
            let saved = self
                .root
                .as_ref()
                .is_some_and(|root| root.archive_retired(review.record).is_ok());
            self.refresh_link_store();
            // This branch only changes the local store name. Pair remains a
            // separate deliberate command from the normal connection panel.
            self.fresh_prepared =
                saved && self.link_store == Some(LinkStoreState::Ready) && !self.has_store;
            self.fresh_failed = !self.fresh_prepared;
            if self.fresh_prepared
                && matches!(
                    self.last_end,
                    Some(ConnectionEnd::Observed(wire::LinkEnd::DeviceRemoved))
                )
            {
                self.last_end = None;
            }
            ctx.request_repaint();
        }
    }

    fn show_unlink_result(
        &mut self,
        ctx: &Context,
        outcome: Option<UnlinkOutcome>,
        finished: bool,
    ) {
        let dialog=egui::Modal::new(Id::new("whatsapp-unlink-result")).show(ctx,|ui|{
            ui.set_width(420.0);
            ui.heading("WhatsApp device unlink");
            match outcome {
                Some(UnlinkOutcome::Confirmed)=>{
                    ui.label("WhatsApp confirmed removal of this device.");
                    ui.weak("Saved chats, drafts and local protocol files were not deleted.");
                }
                Some(UnlinkOutcome::ConfirmedNotRecorded)=>{
                    ui.label("WhatsApp confirmed removal, but Wasabi could not save the local confirmation.");
                    ui.weak("This slot will not be reused or rotated without the saved confirmation.");
                }
                Some(UnlinkOutcome::NotStarted)=>{
                    ui.label("No server unlink request was started.");
                    ui.weak("On your phone, open WhatsApp → Linked Devices to manage this device.");
                }
                Some(UnlinkOutcome::Unknown)=>{
                    ui.label("Couldn’t confirm whether WhatsApp removed this device. Wasabi won’t retry the request.");
                    ui.weak("Check WhatsApp → Linked Devices on your phone.");
                }
                None=>{ui.spinner();ui.label("Waiting for WhatsApp’s unlink result…");}
            }
            if finished {
                let mut fresh=None;
                if let Some(LinkStoreState::Unlinked(record))=self.link_store
                    && self.session.is_none() {
                    let button=ui.add_enabled(self.armed,egui::Button::new("Review a fresh link…"));
                    if star_action::fresh_activation(ctx,&button){fresh=Some(Retirement::Unlinked(record));}
                }
                (ui.button("Done").clicked(),fresh)
            }else{
                ctx.request_repaint_after(Duration::from_millis(80));
                ui.weak("Stopping locally now would not confirm unlink.");
                (ui.button("Stop locally").clicked(),None)
            }
        });
        if dialog.inner.0 || (finished && dialog.should_close()) {
            if finished {
                self.unlink_result = None;
                // A command that never entered the pipe leaves the linked
                // connection intact and returns to its ordinary controls.
                if self.session.is_some() {
                    self.armed = false;
                } else {
                    self.open = false;
                }
            } else {
                self.close();
            }
            ctx.request_repaint();
        } else if let Some(record) = dialog.inner.1 {
            self.review_fresh_link(ctx, record);
        }
    }

    fn phone_wait(&self) -> Option<Duration> {
        let (start, wait) = self.phone_backoff?;
        wait.checked_sub(start.elapsed())
            .filter(|left| !left.is_zero())
    }

    fn can_start(&self) -> bool {
        self.session.is_none()
            && self.root.is_some()
            && self.link_store == Some(LinkStoreState::Ready)
            && !self.fresh_failed
            && match self.last_end {
                // If a report can't be tied to a completed receipt, do not
                // reuse the old link or let the ephemeral report move it.
                Some(ConnectionEnd::Observed(wire::LinkEnd::DeviceRemoved)) => false,
                Some(ConnectionEnd::Observed(wire::LinkEnd::TemporaryRestriction(Some(wait)))) => {
                    // Wait has no capability to start a connection. An elapsed
                    // observed deadline only makes the normal explicit start available.
                    wait.remaining().is_some_and(|left| left.is_zero())
                }
                _ => true,
            }
    }

    fn start(&mut self, ctx: &Context, intent: LinkIntent) {
        let mode = intent.mode();
        let admitted = self.can_start()
            && self.armed
            && !ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
            && (mode != LinkMode::Phone || self.phone_wait().is_none());
        self.armed = false;
        if !admitted {
            ctx.request_repaint();
            return;
        }
        self.launch_failed = None;
        self.last_end = None;
        if let Some(root) = &self.root {
            let session = companion::open()
                .map_err(|_| LaunchFailure::Companion)
                .and_then(|image| {
                    root.acquire(mode)
                        .and_then(|grant| Session::spawn(ctx, intent, grant, &image))
                        .map_err(|_| LaunchFailure::StoreOrStart)
                });
            match session {
                Ok(session) => {
                    self.has_store = true;
                    self.fresh_prepared = false;
                    self.session = Some(session);
                }
                Err(failure) => {
                    self.refresh_link_store();
                    self.launch_failed = Some(failure);
                }
            }
        }
        ctx.request_repaint();
    }

    pub(crate) fn show(&mut self, ctx: &Context, store: Option<&DurableText>) {
        let retired = self.reap_finished();
        if retired {
            // A fresh action on a later neutral pass is required even if an
            // old activation happened to arrive as the process exited.
            self.armed = false;
            ctx.request_repaint();
        }
        let status = self.session.as_ref().map(Session::status);
        if self.device_inventory.is_open() {
            if let Some(store) = store.filter(|_| self.root.is_some()) {
                self.device_inventory
                    .show(ctx, store, self.session.as_ref());
            } else {
                self.device_inventory.close();
            }
            return;
        }
        if self.blocked_contacts.is_open() {
            if let Some(store) = store {
                self.blocked_contacts.show(
                    ctx,
                    store,
                    self.session.as_ref(),
                    self.picker.catalogue_generation(),
                );
            } else {
                self.blocked_contacts.close();
            }
            return;
        }
        if self.read_privacy.is_open() {
            if self.root.is_some() {
                self.read_privacy.show(ctx, self.session.as_ref());
            } else {
                self.read_privacy.close();
            }
            return;
        }
        if self.display_name.is_open() {
            if self.root.is_some() && store.is_some_and(DurableText::is_workspace) {
                self.display_name.show(ctx, self.session.as_ref());
            } else {
                self.display_name.close();
            }
            return;
        }
        if self.about.is_open() {
            if self.root.is_some() {
                self.about.show(ctx, self.session.as_ref());
            } else {
                self.about.close();
            }
            return;
        }
        if !retired
            && !self.armed
            && ctx.input(|i| {
                i.raw.events.is_empty()
                    && !i.pointer.any_down()
                    && !i.key_down(Key::Enter)
                    && !i.key_down(Key::Space)
            })
        {
            self.armed = true;
            ctx.request_repaint();
        }
        if self.phone_pair.is_open() {
            if !self.can_start() || self.phone_wait().is_some() {
                self.phone_pair.close();
                self.armed = false;
                ctx.request_repaint();
            } else if let Some(number) = self.phone_pair.show(ctx, &mut self.armed) {
                self.start(ctx, LinkIntent::PairPhone(number));
            }
            return;
        }
        if let Some(review) = self.fresh_review {
            self.show_fresh_review(ctx, review);
            return;
        }
        if let Some(review) = self.unlink_review {
            self.show_unlink_review(ctx, review);
            return;
        }
        match status {
            Some(Status::UnlinkDone(outcome)) => {
                self.show_unlink_result(ctx, Some(outcome), false);
                return;
            }
            Some(Status::Unlinking) => {
                self.show_unlink_result(ctx, None, false);
                return;
            }
            _ => {}
        }
        if let Some(result) = self.unlink_result {
            self.show_unlink_result(ctx, Some(result), true);
            return;
        }
        let opening = matches!(
            status,
            Some(
                Status::Starting
                    | Status::Qr { .. }
                    | Status::PhoneCode(_)
                    | Status::PhoneCodeExpired
                    | Status::Authenticating
                    | Status::Capturing(_)
            )
        );
        let can_stop = opening || matches!(status, Some(Status::Linked(_)));
        enum Action {
            None,
            Stop,
            Return,
            OpenSaved,
            Start(LinkIntent),
            ReviewPhone,
            ReviewUnlink(UnlinkReview),
            ReviewFresh(Retirement),
            ReviewAbout,
            ReviewDisplayName,
            ReviewDeviceInventory,
            ReviewBlockedContacts,
            ReviewReadPrivacy(wire::ReadPrivacyKind),
        }
        let dialog = egui::Modal::new(Id::new("whatsapp-connection-review")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("WhatsApp connection");
            match &status {
                None => {
                    ui.label("Wasabi is unofficial. WhatsApp may restrict accounts linked to unofficial apps.");
                    ui.label("Linking or reconnecting requires your choice. It doesn’t send the local queue.");
                    ui.weak("Use Linked Devices on your phone to manage the account connection. Stopping here does not unlink it.");
                    match self.link_store {
                        Some(LinkStoreState::Unlinked(_))=>{ui.label("This device’s unlink is confirmed. Review preserving the old local protocol store before creating a fresh link.");}
                        Some(LinkStoreState::UnlinkPending)=>{ui.label("A previous unlink was not saved as confirmed. This store won’t be reused or rotated. Check WhatsApp → Linked Devices on your phone.");}
                        Some(LinkStoreState::Removed(_))=>{ui.label("WhatsApp reported removal of this saved device. The old link won’t reconnect. Review preserving its files before starting a fresh link.");}
                        Some(LinkStoreState::RemovalPending)=>{ui.label("The device removal record is incomplete. This store won’t be reused or moved. Check Linked Devices on your phone.");}
                        Some(LinkStoreState::Ready) if matches!(self.last_end,Some(ConnectionEnd::Observed(wire::LinkEnd::DeviceRemoved)))=>{ui.label("A complete removal record couldn’t be verified for the saved store. Wasabi won’t reconnect it or move its files from this report.");}
                        None=>{ui.label("The local protocol store could not be verified. No link will start from it.");}
                        _=>{}
                    }
                    if self.fresh_prepared {
                        ui.weak("The previous store was preserved. Choose a linking method only when you’re ready to connect again.");
                    }
                    if self.fresh_failed {
                        ui.label("Couldn’t confirm the local store move. No connection was started. Close and reopen this panel to recheck the store.");
                    }
                    if let Some(failure)=self.launch_failed {
                        ui.label(failure.notice());
                    } else if let Some(end)=self.last_end {
                        end.show(ui);
                    }
                }
                Some(Status::Starting) => {
                    ui.label(match self.session.as_ref().map(|session| session.intent) {
                        Some(LinkMode::Reconnect) => "Opening the saved link…",
                        Some(LinkMode::Phone) => "Requesting your pairing code…",
                        _ => "Starting the local QR session…",
                    });
                    ui.spinner();
                }
                Some(Status::Qr { side, expires, pixels }) => {
                    if let Some(remaining) = expires.checked_duration_since(Instant::now()) {
                        ui.label("On your phone, open WhatsApp → Linked Devices and scan this QR code.");
                        paint_qr(ui, *side, pixels);
                        ctx.request_repaint_after(remaining);
                    } else {
                        ui.label("This code expired. Waiting for WhatsApp to supply a new one.");
                    }
                }
                Some(Status::PhoneCode(code)) => {
                    if let Some(remaining) = code.remaining() {
                        ui.label("On your phone, open WhatsApp → Linked Devices → Link a Device → Link with phone number instead.");
                        ui.label("Enter this code on your own phone. Don’t share it.");
                        ui.add(egui::Label::new(egui::RichText::new(code.text()).monospace().size(26.0)).selectable(false));
                        ui.weak(format!("Expires in {} seconds.", remaining.as_nanos().div_ceil(1_000_000_000)));
                        ctx.request_repaint_after(remaining.min(Duration::from_secs(1)));
                    } else {
                        ui.label("The code is no longer shown. No replacement was requested.");
                        ctx.request_repaint();
                    }
                }
                Some(Status::PhoneCodeExpired) => {
                    ui.label("The code is no longer shown. No replacement was requested.");
                }
                Some(Status::Authenticating) => { ui.label("Approved on your phone. Waiting for the authenticated connection…"); }
                Some(Status::Capturing(_)) => { ui.label("Authenticated. Saving supported incoming messages while the connection opens…"); }
                Some(Status::Linked(_)) => {
                    ui.label("Connected. Your link is saved in this workspace.");
                    ui.weak("Open a saved direct or supported group chat to review a text send. Opening a chat alone does not send a message. Wasabi does not request history.");
                }
                Some(Status::Finished(end)) => {
                    end.show(ui);
                    ui.weak("Finishing the previous local session…");
                    ctx.request_repaint_after(Duration::from_millis(75));
                }
                Some(Status::Unlinking | Status::UnlinkDone(_)) => unreachable!("unlink owns its panel"),
                Some(Status::Stopping) => {
                    ui.label("Stopping the local connection…");
                    ctx.request_repaint_after(Duration::from_millis(75));
                }
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let exit = if can_stop { "Stop locally" } else { "Close" };
                if ui.button(exit).clicked() {
                    return if can_stop { Action::Stop } else { Action::Return };
                }
                if matches!(status, Some(Status::Linked(_))) {
                    if ui.button("Back to workspace").clicked() {
                        return Action::Return;
                    }
                    if let Some(target)=self.unlink_target(ctx) {
                        let unlink=ui.add_enabled(self.armed,egui::Button::new("Unlink this device…"));
                        if star_action::fresh_activation(ctx,&unlink){return Action::ReviewUnlink(target);}
                    } else {
                        ui.weak("Use Linked Devices on your phone to remove this device if unlink here is unavailable.");
                    }
                    if self.root.is_some() && store.is_some_and(DurableText::is_workspace) {
                        let devices = ui.add_enabled(self.armed && !self.device_inventory.pending(),
                            egui::Button::new("Linked devices…"));
                        if star_action::fresh_activation(ctx, &devices) {
                            return Action::ReviewDeviceInventory;
                        }
                        let name=ui.add_enabled(self.armed && !self.display_name.pending() && !self.about.pending(),
                            egui::Button::new("My WhatsApp display name…"));
                        if star_action::fresh_activation(ctx,&name){return Action::ReviewDisplayName;}
                    }
                    let about=ui.add_enabled(self.armed && self.root.is_some() && !self.about.pending() && !self.display_name.pending(),
                        egui::Button::new("My WhatsApp About…"));
                    if star_action::fresh_activation(ctx,&about){return Action::ReviewAbout;}
                    let privacy=ui.add_enabled(self.armed && self.root.is_some() && !self.read_privacy.pending(),
                        egui::Button::new("Read receipt privacy…"));
                    if star_action::fresh_activation(ctx,&privacy) {
                        return Action::ReviewReadPrivacy(wire::ReadPrivacyKind::Receipts);
                    }
                    if self.root.is_some() && store.is_some_and(DurableText::is_workspace) {
                        let visibility=ui.add_enabled(self.armed && !self.read_privacy.pending(),
                            egui::Button::new("Last seen and online privacy…"));
                        if star_action::fresh_activation(ctx,&visibility) {
                            return Action::ReviewReadPrivacy(wire::ReadPrivacyKind::LastSeenOnline);
                        }
                    }
                    if store.is_some_and(DurableText::is_workspace)
                        && self.session.as_ref().is_some_and(|session| !session.contacts_incomplete.load(Ordering::Acquire)) {
                        let blocked=ui.add_enabled(self.armed && !self.blocked_contacts.pending() && !self.picker.blocking_pending(),
                            egui::Button::new("Blocked contacts…"));
                        if star_action::fresh_activation(ctx,&blocked){return Action::ReviewBlockedContacts;}
                    }
                    if ui.button("New WhatsApp chat").clicked() {
                        return Action::OpenSaved;
                    }
                }
                if status.is_none() && let Some(record)=self.link_store.and_then(LinkStoreState::retirement){
                    let review=ui.add_enabled(self.armed&&!self.fresh_failed,egui::Button::new("Review a fresh link…"));
                    if star_action::fresh_activation(ctx,&review){return Action::ReviewFresh(record);}
                }
                if status.is_none() && self.can_start() {
                    // Store existence is not proof of usable credentials.
                    // Each explicit intent is still checked by the companion.
                    let choices = if self.has_store && !matches!(self.last_end, Some(ConnectionEnd::NoSavedLink)) {
                        [LinkIntent::Reconnect, LinkIntent::Pair]
                    } else {
                        [LinkIntent::Pair, LinkIntent::Reconnect]
                    };
                    for intent in choices {
                        let label = match intent {
                            LinkIntent::Pair => "Start QR linking",
                            LinkIntent::Reconnect if self.has_store => "Reconnect saved link",
                            LinkIntent::Reconnect => continue,
                            LinkIntent::PairPhone(_) => unreachable!("phone starts after its review"),
                        };
                        let button = ui.add_enabled(self.armed, egui::Button::new(label));
                        if star_action::fresh_activation(ctx, &button) {
                            return Action::Start(intent);
                        }
                    }
                    if let Some(wait) = self.phone_wait() {
                        ui.weak("Phone-number linking is paused after WhatsApp’s refusal.");
                        ctx.request_repaint_after(wait.min(Duration::from_secs(60)));
                    } else {
                        let phone = ui.add_enabled(self.armed, egui::Button::new("Link with phone number…"));
                        if star_action::fresh_activation(ctx, &phone) {
                            return Action::ReviewPhone;
                        }
                    }
                }
                Action::None
            }).inner
        });
        if dialog.should_close() {
            if opening {
                self.close();
            } else {
                // Dismissing status is not the explicit Stop action on an
                // already connected session. Preserve admitted local work.
                self.open = false;
                self.armed = false;
            }
            return;
        }
        match dialog.inner {
            Action::Stop => self.close(),
            Action::ReviewPhone
                if self.can_start()
                    && self.armed
                    && self.phone_wait().is_none()
                    && !ctx.input(|i| {
                        i.viewport().close_requested() || i.key_pressed(Key::Escape)
                    }) =>
            {
                self.armed = false;
                self.phone_pair.open(ctx);
                ctx.request_repaint();
            }
            Action::ReviewUnlink(target) => {
                self.unlink_review = Some(target);
                self.armed = false;
                ctx.request_repaint();
            }
            Action::ReviewFresh(record) => self.review_fresh_link(ctx, record),
            Action::ReviewDisplayName
                if self.armed
                    && self.root.is_some()
                    && store.is_some_and(DurableText::is_workspace) =>
            {
                if let Some(session) = &self.session {
                    self.armed = false;
                    self.display_name.open(ctx, session);
                }
            }
            Action::ReviewAbout if self.root.is_some() => {
                if let Some(session) = &self.session {
                    self.about.open(ctx, session);
                }
            }
            Action::ReviewDeviceInventory if self.armed && self.root.is_some() => {
                if let (Some(store), Some(session)) = (store, self.session.as_ref()) {
                    self.armed = false;
                    self.device_inventory.open(ctx, store, session);
                }
            }
            Action::ReviewBlockedContacts
                if self.root.is_some() && !self.picker.blocking_pending() =>
            {
                if let (Some(store), Some(session)) = (store, self.session.as_ref()) {
                    self.armed = false;
                    self.blocked_contacts.open(
                        ctx,
                        store,
                        session,
                        self.picker.catalogue_generation(),
                    );
                }
            }
            Action::ReviewReadPrivacy(kind)
                if self.root.is_some()
                    && (kind == wire::ReadPrivacyKind::Receipts
                        || store.is_some_and(DurableText::is_workspace)) =>
            {
                if let Some(session) = &self.session {
                    self.armed = false;
                    self.read_privacy.open(ctx, session, kind);
                }
            }
            Action::Return => self.open = false,
            Action::OpenSaved => {
                self.open = false;
                self.begin_directory(ctx);
            }
            Action::Start(intent) => self.start(ctx, intent),
            _ => {}
        }
    }
}

fn paint_qr(ui: &mut Ui, side: u16, pixels: &[u8]) {
    let side = usize::from(side);
    if pixels.len() != side * side || !(21..=177).contains(&side) {
        return;
    }
    // An integral square and four quiet modules, never a temporary file or
    // text payload displayed/copied by Studio.
    let step = (354.0 / (side + 8) as f32).floor();
    let (area, _) = ui.allocate_exact_size(
        vec2(step * (side + 8) as f32, step * (side + 8) as f32),
        Sense::hover(),
    );
    let inner = area.min + vec2(step * 4.0, step * 4.0);
    ui.painter().rect_filled(area, 0.0, Color32::WHITE);
    for (offset, pixel) in pixels.iter().enumerate() {
        if *pixel == 1 {
            let min = inner + vec2(step * (offset % side) as f32, step * (offset / side) as f32);
            ui.painter().rect_filled(
                Rect::from_min_size(min, vec2(step, step)),
                0.0,
                Color32::BLACK,
            );
        }
    }
}
