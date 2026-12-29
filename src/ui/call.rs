//! The call screens: the card while someone rings, the full screen of a call,
//! and the bar that keeps it in reach while chatting.

use std::time::{Duration, Instant};

use rune::{Cursor, El, SurfaceFit, Transition, Tx, col, el, row, text};

use super::prompt::Ask as Prompted;
use super::rt::{BODY, SMALL, Task, When, color, list_row, pill_button, style};
use super::thread::QUICK_REACTIONS;
use super::{Icon, PickerMode, Wasabi, float, frame, icon, theme};
use crate::calls::audio::{self, Tone};
use crate::calls::camera::{self, Window};
use crate::calls::{
    Ask, Call, Direction, End, Group, Knock, Person, Phase, Reaction, Speaking, clock, is_group,
};
use crate::model::{Kind, Link};
use crate::notify;
use crate::wa::{CallCommand, Command, Screens};

/// The height of the bar above the app during a call.
pub(super) const BAR: f32 = 40.;

/// How long the pointer rests before the controls leave a picture.
const REST: Duration = Duration::from_millis(2500);

/// How long why a call ended stays up.
const LINGER: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct State {
    /// The call, or the one just over.
    call: Option<Call>,
    /// The call covers the window; otherwise it is a bar above it.
    open: bool,
    notification: Option<notify::Ringing>,
    tone: Option<(Tone, audio::Sounding)>,
    /// Redraws the timer.
    tick: Option<Task>,
    /// Takes an ended call off the screen.
    clear: Option<Task>,
    /// Where the pictures of the call with this number are drawn.
    screens: Option<(u64, Screens)>,
    /// When the pointer last moved over the call.
    moved: Option<Instant>,
    /// The reactions to pick from are showing.
    reacting: bool,
    /// The windows to share one of are showing.
    windows: Option<Vec<Window>>,
    /// Who speaks in the call with this number.
    speaking: Option<(u64, Speaking)>,
    /// Space is held to talk.
    talking: bool,
}

/// People drawn at once; the rest are counted on a last tile.
const TILES: usize = 12;
/// The height of the others' tiles below a shared screen.
const STRIP: f32 = 112.;

/// One person of a call with several.
struct Tile<'a> {
    key: String,
    name: &'a str,
    chat: &'a str,
    picture: Option<rune::Pixels>,
    hand: bool,
    reaction: Option<&'a Reaction>,
    /// What they show is a screen: all of it is to be seen.
    screen: bool,
    ours: bool,
    speaking: bool,
}

/// The room the window's own buttons take in the top right corner.
const WINDOW_BUTTONS: f32 = 104.;
/// The colour around whoever speaks.
pub(super) const SPEAKING: u32 = 0x25d366;

/// How many tiles go in each row, as near to a square as they come.
fn rows_of(tiles: usize) -> Vec<usize> {
    if tiles == 0 {
        return Vec::new();
    }
    let rows = (tiles as f32).sqrt().round() as usize;
    (0..rows)
        .map(|i| tiles / rows + usize::from(i < tiles % rows))
        .collect()
}

fn kind_name(video: bool) -> &'static str {
    if video { "Video call" } else { "Voice call" }
}

/// The line under the name.
fn status(call: &Call, now: i64) -> String {
    match call.phase {
        Phase::Calling => "Calling…".into(),
        Phase::Ringing => "Ringing…".into(),
        Phase::Incoming => {
            let group = if call.group.is_some() { "group " } else { "" };
            format!("Incoming {group}{}", kind_name(call.video).to_lowercase())
        }
        // How long that takes may be up to whoever lets people in.
        Phase::Connecting if call.group.as_ref().is_some_and(|g| g.link) => {
            "Joining… Someone may have to let you in".into()
        }
        Phase::Connecting => "Connecting…".into(),
        Phase::Reconnecting => "Reconnecting…".into(),
        Phase::Connected => match &call.group {
            Some(group) => match group.people.iter().filter(|p| p.here).count() {
                0 => "Waiting for others to join".into(),
                here => format!("{} · {} people", clock(call.seconds(now)), here + 1),
            },
            None => clock(call.seconds(now)),
        },
        Phase::Ended(end) => end.label().into(),
    }
}

/// What should be sounding.
fn tone_for(call: &Call, notifications: bool) -> Option<Tone> {
    match call.phase {
        Phase::Incoming => notifications.then_some(Tone::Ring),
        Phase::Ringing => Some(Tone::Ringback),
        _ => None,
    }
}

/// A call we never took up simply goes away, with nothing to read.
fn gone_at_once(call: &Call) -> bool {
    call.direction == Direction::Incoming
        && matches!(call.phase, Phase::Ended(End::Declined | End::Missed))
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Wasabi {
    pub(super) fn call_name(&self, chat: &str) -> String {
        self.chats
            .iter()
            .find(|c| c.jid == chat)
            .map_or_else(|| crate::store::display_jid(chat), |c| c.name.clone())
    }

    /// Who a call is with, to show.
    fn call_title(&self, call: &Call) -> String {
        match &call.group {
            Some(group) if group.link => "Call link".into(),
            Some(_) if !is_group(&call.chat) => {
                format!("{} and others", self.call_name(&call.chat))
            }
            _ => self.call_name(&call.chat),
        }
    }

    /// Open a link from a message: a call's here, any other in the browser.
    pub(super) fn open_link(&mut self, url: &str, tx: &mut Tx) {
        if crate::calls::read_link(url).is_some() {
            self.ask(Prompted::JoinCall(url.to_owned()), "", tx);
        } else if let Err(e) = tx.open_url(url) {
            log::warn!("could not open a link: {e}");
        }
    }

    pub(super) fn new_call_link(&self, video: bool) {
        self.call_command(CallCommand::NewLink { video });
    }

    /// A link was made: it is on the clipboard, and can be joined.
    pub(super) fn show_call_link(&mut self, link: String, tx: &mut Tx) {
        tx.copy(link.clone());
        self.ask(Prompted::CallLink(link), "", tx);
    }

    pub(super) fn join_call(&mut self, link: String) {
        if self.calls.call.as_ref().is_some_and(Call::active) {
            self.problem = Some("You're already in a call.".into());
        } else {
            self.call_command(CallCommand::Join { link });
        }
    }

    /// The call buttons of a chat. A group is asked about first: a slip would
    /// ring everyone.
    pub(super) fn ring(&mut self, chat: String, video: bool, tx: &mut Tx) {
        if is_group(&chat) {
            let name = self.call_name(&chat).into();
            self.ask(Prompted::CallGroup(chat, name, video), "", tx);
        } else {
            self.start_call(chat, video);
        }
    }

    /// Whether a call can be started from this chat right now.
    pub(super) fn can_call(&self, chat: &str) -> bool {
        matches!(self.link, Link::Online)
            && (chat.ends_with("@s.whatsapp.net") || chat.ends_with("@lid") || is_group(chat))
            && self.own_jid.as_deref() != Some(chat)
            && !self.is_blocked(chat)
            && !self.calls.call.as_ref().is_some_and(Call::active)
    }

    fn call_command(&self, command: CallCommand) {
        let _ = self.commands.send(Command::Call(command));
    }

    /// Whether there is a call, ringing or under way.
    pub(super) fn has_call(&self) -> bool {
        self.calls.call.as_ref().is_some_and(Call::active)
    }

    /// Say which camera, ahead of anything that may open it.
    fn choose_camera(&self) {
        self.call_command(CallCommand::ChooseCamera(self.settings.camera.clone()));
    }

    pub(super) fn start_call(&mut self, chat: String, video: bool) {
        if self.can_call(&chat) {
            self.choose_camera();
            self.call_command(CallCommand::Start { chat, video });
        }
    }

    fn turn_camera(&mut self, seq: u64, on: bool) {
        if on {
            self.choose_camera();
        }
        self.call_command(CallCommand::Camera { seq, on });
    }

    /// Where the pictures of a call are drawn, told once there is one.
    pub(super) fn show_call_screens(&mut self, seq: u64, screens: Screens) {
        self.calls.screens = Some((seq, screens));
    }

    pub(super) fn show_speaking(&mut self, seq: u64, speaking: Speaking) {
        self.calls.speaking = Some((seq, speaking));
        self.float_call();
    }

    /// Who speaks in this call, us only while we're heard.
    fn speaking(&self, call: &Call) -> Speaking {
        let now = self.calls.speaking.as_ref().filter(|s| s.0 == call.seq);
        let mut now = now
            .filter(|_| call.phase == Phase::Connected)
            .map_or_else(Speaking::default, |s| s.1.clone());
        now.ours &= !call.muted;
        now
    }

    /// Space went down or up over a call. Says whether that was to talk.
    pub(super) fn talk(&mut self, on: bool) -> bool {
        let call = self.calls.call.as_ref();
        let Some(call) = call.filter(|c| c.phase == Phase::Connected) else {
            return false;
        };
        // Muted while it is held is as good as letting go.
        if (on && !self.settings.push_to_talk) || (!on && !self.calls.talking) {
            return false;
        }
        let seq = call.seq;
        // A key held down comes again and again.
        if std::mem::replace(&mut self.calls.talking, on) != on {
            self.call_command(CallCommand::Mute { seq, on: !on });
        }
        true
    }

    /// Where Space has to be held to talk, a call under way is muted.
    pub(super) fn hush(&mut self) {
        let call = self.calls.call.as_ref();
        if let Some(call) = call.filter(|c| c.active() && c.phase != Phase::Incoming)
            && self.settings.push_to_talk
        {
            self.calls.talking = false;
            self.call_command(CallCommand::Mute {
                seq: call.seq,
                on: true,
            });
        }
    }

    /// Whether this person is in the call already.
    pub(super) fn in_call(&self, chat: &str) -> bool {
        self.calls.call.as_ref().is_some_and(|c| match &c.group {
            Some(g) => g.people.iter().any(|p| p.here && p.chat == chat),
            None => c.chat == chat,
        })
    }

    pub(super) fn add_to_call(&mut self, seq: u64, chat: String) {
        self.call_command(CallCommand::Invite { seq, chat });
    }

    /// Answer the call ringing, from its card or notification.
    pub(crate) fn answer_call(&mut self, seq: u64, camera: bool, tx: &mut Tx) {
        let ringing = |c: &Call| c.seq == seq && c.phase == Phase::Incoming;
        if !self.calls.call.as_ref().is_some_and(ringing) {
            return;
        }
        // Silent at once, not when WhatsApp has answered.
        self.calls.tone = None;
        self.calls.notification = None;
        self.calls.open = true;
        self.make_way_for_call();
        tx.blur();
        if camera {
            self.choose_camera();
        }
        self.call_command(CallCommand::Accept { seq, camera });
    }

    pub(crate) fn decline_call(&mut self, seq: u64) {
        if self.calls.call.as_ref().is_some_and(|c| c.seq == seq) {
            self.calls.tone = None;
            self.calls.notification = None;
        }
        self.call_command(CallCommand::Decline(seq));
    }

    pub(super) fn hang_up(&mut self, seq: u64) {
        self.calls.tone = None;
        self.call_command(CallCommand::HangUp(seq));
    }

    /// The call changed.
    pub(super) fn show_call(&mut self, call: Option<Call>, tx: &mut Tx) {
        self.follow_call(call, tx);
        self.float_call();
    }

    fn follow_call(&mut self, call: Option<Call>, tx: &mut Tx) {
        let Some(call) = call else {
            self.calls = State::default();
            return;
        };
        let fresh = self.calls.call.as_ref().is_none_or(|c| c.seq != call.seq);
        if fresh {
            self.end_check();
            self.calls = State {
                // They may be told just ahead of the call itself.
                screens: self.calls.screens.take(),
                speaking: self.calls.speaking.take(),
                ..State::default()
            };
            if call.active() {
                self.pause_media();
                if call.direction == Direction::Outgoing {
                    self.calls.open = true;
                    self.make_way_for_call();
                    tx.blur();
                }
            }
        }

        if call.phase != Phase::Incoming {
            self.calls.notification = None;
        } else if self.calls.notification.is_none() && self.settings.notifications {
            let what = status(&call, now());
            let shown = notify::call(
                &self.call_title(&call),
                &what,
                self.settings.notification_preview,
            );
            self.calls.notification = Some(notify::ring(shown, call.seq, self.opener.clone()));
        }

        let tone = tone_for(&call, self.settings.notifications);
        if self.calls.tone.as_ref().map(|t| t.0) != tone {
            self.calls.tone = None;
            self.calls.tone = tone.map(|t| (t, audio::sound(t)));
        }

        if call.phase != Phase::Connected {
            self.calls.tick = None;
        } else if self.calls.tick.is_none() {
            self.calls.tick = Some(self.call_tick());
            // The controls stay a moment once the call is on.
            self.calls.moved = Some(Instant::now());
        }

        let seq = call.seq;
        // From the first moment that we could be heard.
        let before = self.calls.call.as_ref().map(|c| c.phase);
        let taken_up = |p: Phase| !matches!(p, Phase::Incoming | Phase::Ended(_));
        if taken_up(call.phase) && (fresh || !before.is_some_and(taken_up)) {
            self.calls.call = Some(call.clone());
            self.hush();
        }
        if gone_at_once(&call) {
            self.calls = State::default();
            return;
        }
        if !call.active() && self.calls.clear.is_none() {
            self.calls.clear = Some(self.after(LINGER, move |s, _| {
                if s.calls.call.as_ref().is_some_and(|c| c.seq == seq) {
                    s.calls = State::default();
                    s.float_call();
                }
            }));
        }
        self.calls.call = Some(call);
    }

    /// Redraw as the seconds pass.
    fn call_tick(&self) -> Task {
        self.after(Duration::from_millis(500), |s, _| {
            if s.calls.tick.is_some() {
                s.calls.tick = Some(s.call_tick());
                s.float_call();
            }
        })
    }

    /// Keep the small window with the call: there while wasabi's own isn't in
    /// use, and gone otherwise.
    pub(super) fn float_call(&mut self) {
        let wanted = !self.focused && self.settings.float_calls;
        let call = self.calls.call.as_ref();
        let shown = call
            .filter(|c| wanted && c.phase != Phase::Incoming)
            // One we never took up is on its card.
            .filter(|c| c.active() || c.connected.is_some())
            .map(|c| self.small_call(c));
        if let Some(float) = &mut self.float {
            float.show(shown);
        }
    }

    fn small_call(&self, call: &Call) -> float::Shown {
        let speaking = self.speaking(call);
        let screens = self.calls.screens.as_ref().filter(|s| s.0 == call.seq);
        let screens = screens.map(|s| &s.1);
        let mut shown = float::Shown {
            seq: call.seq,
            chat: call.chat.clone(),
            name: self.call_title(call),
            status: status(call, now()),
            photo: self.portraits.photo(&call.chat),
            picture: None,
            screen: false,
            speaking: speaking.theirs && call.group.is_none(),
            muted: call.muted,
        };
        let Some(group) = &call.group else {
            shown.picture = screens
                .filter(|_| call.active() && call.their_camera)
                .map(|s| s.theirs.clone())
                .filter(|p| p.size().0 > 0);
            return shown;
        };
        // A shared screen first, then whoever speaks, then anyone seen.
        let here = || group.people.iter().filter(|p| p.here);
        let talks = |p: &&Person| speaking.people.contains(&p.id);
        let picture = |p: &Person| screens.and_then(|s| s.person(&p.id));
        let seen = |p: &&Person| picture(p).is_some();
        let one = here()
            .find(|p| p.sharing && seen(p))
            .or_else(|| here().find(|p| talks(p)))
            .or_else(|| here().find(seen));
        if let Some(person) = one.filter(|_| call.active()) {
            shown.speaking = talks(&person);
            if shown.speaking {
                shown.status = format!("{} is speaking", person.name);
            }
            shown.picture = picture(person);
            shown.screen = person.sharing;
        }
        shown
    }

    pub(super) fn return_to_call(&mut self, tx: &mut Tx) {
        if self.calls.call.is_some() {
            self.calls.open = true;
            self.make_way_for_call();
            tx.blur();
        }
    }

    pub(super) fn mute_call(&mut self, seq: u64, on: bool) {
        self.call_command(CallCommand::Mute { seq, on });
    }

    /// Stop what is playing: it would be heard in the call.
    fn pause_media(&mut self) {
        if let Some(active) = &self.active {
            if let Some(player) = &active.player {
                player.set_paused(true);
            } else if self.thread.as_ref().is_some_and(|t| {
                t.messages
                    .iter()
                    .any(|m| m.row == active.key.row && matches!(m.kind, Kind::Audio | Kind::Voice))
            }) {
                // Audio with no player to pause.
                self.active = None;
            }
        }
        // A Status moves on by itself, and a video viewer has sound.
        self.status = None;
        if self.viewer.as_ref().is_some_and(|v| v.video.is_some()) {
            self.viewer = None;
        }
        self.stop_recording();
    }

    /// The call takes the whole window: nothing stays open over it.
    fn make_way_for_call(&mut self) {
        self.popup = None;
        self.photo = None;
        self.viewer = None;
        self.status = None;
        self.picker.mode = None;
    }

    /// Put the call away into the bar. Says whether it was showing.
    pub(super) fn minimize_call(&mut self, tx: &mut Tx) -> bool {
        if !self.call_screen_open() {
            return false;
        }
        self.calls.open = false;
        self.focus_main(tx);
        true
    }

    pub(super) fn call_screen_open(&self) -> bool {
        self.calls.open && self.calls.call.is_some()
    }

    /// The bar's height, when it is showing.
    pub(super) fn call_bar_height(&self) -> f32 {
        match &self.calls.call {
            Some(c) if !self.calls.open && c.phase != Phase::Incoming => {
                // An unanswered call that ended is on its card.
                if c.direction == Direction::Incoming && c.connected.is_none() && !c.active() {
                    0.
                } else {
                    BAR
                }
            }
            _ => 0.,
        }
    }

    fn mute_button(&self, call: &Call, size: f32) -> El {
        let (seq, muted) = (call.seq, call.muted);
        let label = if muted { "Unmute" } else { "Mute" };
        round_action(
            "call-mute",
            label,
            if muted { Icon::MicOff } else { Icon::Mic },
            size,
            if muted {
                theme::text()
            } else {
                theme::raised()
            },
            if muted { theme::panel() } else { theme::text() },
        )
        .on_press(move |s: &mut Wasabi| {
            s.call_command(CallCommand::Mute { seq, on: !muted });
        })
    }

    fn hang_up_button(&self, seq: u64, size: f32) -> El {
        round_action(
            "call-hang-up",
            "Hang up",
            Icon::PhoneOff,
            size,
            theme::danger(),
            0xffffff,
        )
        .on_press(move |s: &mut Wasabi| s.hang_up(seq))
    }

    pub(super) fn call_bar(&self, width: f32) -> Option<El> {
        if self.call_bar_height() == 0. {
            return None;
        }
        let call = self.calls.call.as_ref()?;
        let on = color(theme::panel());
        let name = self.call_title(call);
        let label = if call.ask == Some(Ask::Theirs) {
            format!("{name} wants to switch to video")
        } else {
            format!("{name} · {}", status(call, now()))
        };
        Some(
            row()
                .key("call-bar")
                .size(width, BAR)
                .px(16.)
                .gap(8.)
                .center_y()
                .fill(color(theme::accent()))
                .child(
                    row()
                        .key("call-return")
                        .min_w(0.)
                        .shrink()
                        .h_full()
                        .gap(10.)
                        .center_y()
                        .role("button")
                        .label("Return to the call")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .child(icon(Icon::Phone, 16.).color(on))
                        .child(text(label).font(style(14., 600.)).color(on).truncate())
                        .child(text("Tap to return").font(SMALL).color(on))
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| s.return_to_call(tx)),
                )
                .child(frame::drag(el().grow(1.).h_full()))
                .when(call.active(), |d| {
                    d.child(self.mute_button(call, 30.))
                        .child(self.hang_up_button(call.seq, 30.))
                }),
        )
    }

    /// The camera button, for calls that show video or could.
    fn camera_button(&self, call: &Call) -> Option<El> {
        if !call.can_send_video() {
            return None;
        }
        // While our screen is shown, it goes back to the camera.
        let (seq, on) = (call.seq, call.camera && !call.sharing);
        // Off stands out in a video call; in a voice call it is how it is.
        let off = call.video_on && !on;
        let button = round_action(
            "call-camera",
            if on {
                "Turn camera off"
            } else {
                "Turn camera on"
            },
            if off { Icon::VideoOff } else { Icon::Video },
            56.,
            if off { theme::text() } else { theme::raised() },
            if off { theme::panel() } else { theme::text() },
        );
        Some(button.on_press(move |s: &mut Wasabi| s.turn_camera(seq, !on)))
    }

    fn share_button(&self, call: &Call) -> Option<El> {
        if !call.can_send_video() || call.phase != Phase::Connected {
            return None;
        }
        let (seq, on) = (call.seq, call.sharing);
        let choosing = self.calls.windows.is_some();
        let button = round_action(
            "call-share",
            if on {
                "Stop sharing your screen"
            } else {
                "Share your screen"
            },
            Icon::MonitorUp,
            56.,
            if on || choosing {
                theme::accent()
            } else {
                theme::raised()
            },
            if on || choosing {
                theme::panel()
            } else {
                theme::text()
            },
        );
        Some(button.on_press(move |s: &mut Wasabi| {
            if on {
                s.share(seq, false, None);
            } else if s.calls.windows.take().is_none() {
                s.choose_window(seq);
            }
        }))
    }

    fn share(&mut self, seq: u64, on: bool, window: Option<String>) {
        self.calls.windows = None;
        self.call_command(CallCommand::Share { seq, on, window });
    }

    /// Ask which window to share, or share the screen where there is no
    /// choice.
    fn choose_window(&mut self, seq: u64) {
        self.work(camera::windows, move |s, windows, _tx| {
            let now = s.calls.call.as_ref();
            if !now.is_some_and(|c| c.seq == seq && c.active() && !c.sharing) {
                return;
            }
            if windows.is_empty() {
                s.share(seq, true, None);
            } else {
                s.calls.reacting = false;
                s.calls.windows = Some(windows);
            }
        })
        .detach();
    }

    /// The windows to pick from.
    fn window_list(&self, seq: u64, windows: &[Window], height: f32) -> El {
        let choice = |key: String, name: &str, glyph, window: Option<String>| {
            list_row()
                .key(key)
                .h(44.)
                .label(name.to_owned())
                .hover_fill(color(theme::selected()))
                .child(icon(glyph, 18.).color(color(theme::muted())))
                .child(
                    col().grow(1.).min_w(0.).child(
                        text(name.to_owned())
                            .font(BODY)
                            .color(color(theme::text()))
                            .truncate(),
                    ),
                )
                .on_press(move |s: &mut Wasabi| s.share(seq, true, window.clone()))
        };
        col()
            .key("call-windows")
            .transition(Transition::offset(0., 8.).combined(Transition::opacity()))
            .w(360.)
            .max_h((height * 0.4).max(120.))
            .padding(8.)
            .radius(16.)
            .fill(color(theme::raised()))
            .label("What to share")
            .scroll(rune::ScrollSpec::default())
            .child(choice(
                "share-screen".into(),
                "The whole screen",
                Icon::MonitorUp,
                None,
            ))
            .children(windows.iter().map(|w| {
                choice(
                    format!("share-{}", w.id),
                    &w.title,
                    Icon::AppWindow,
                    Some(w.id.clone()),
                )
            }))
    }

    /// The hand and the reactions, in a call with several people.
    fn group_buttons(&self, call: &Call) -> Vec<El> {
        if call.group.is_none() || call.phase != Phase::Connected {
            return Vec::new();
        }
        let (seq, up, open) = (call.seq, call.hand, self.calls.reacting);
        let button = |key, label, name, on: bool| {
            let (fill, tint) = if on {
                (theme::accent(), theme::panel())
            } else {
                (theme::raised(), theme::text())
            };
            round_action(key, label, name, 56., fill, tint)
        };
        let label = if up {
            "Lower your hand"
        } else {
            "Raise your hand"
        };
        vec![
            button("call-hand", label, Icon::Hand, up).on_press(move |s: &mut Wasabi| {
                s.call_command(CallCommand::Hand { seq, on: !up });
            }),
            button("call-react", "React", Icon::FaceSlightlySmiling, open).on_press(
                |s: &mut Wasabi| {
                    s.calls.reacting = !s.calls.reacting;
                    s.calls.windows = None;
                },
            ),
        ]
    }

    /// The reactions to pick from.
    fn reaction_row(&self, seq: u64) -> El {
        row()
            .key("call-reactions")
            .transition(Transition::offset(0., 8.).combined(Transition::opacity()))
            .h(54.)
            .px(8.)
            .gap(4.)
            .radius(27.)
            .center_y()
            .fill(color(theme::raised()))
            .children(QUICK_REACTIONS.into_iter().enumerate().map(|(ix, emoji)| {
                el().key(format!("call-reaction-{ix}"))
                    .role("button")
                    .label(emoji)
                    .focusable(true)
                    .size(40., 40.)
                    .radius(20.)
                    .center()
                    .cursor(Cursor::Pointer)
                    .hover_scale(1.15)
                    .press_scale(0.96)
                    .child(emoji_text(emoji, 24.))
                    .on_press(move |s: &mut Wasabi| {
                        s.calls.reacting = false;
                        s.call_command(CallCommand::React {
                            seq,
                            emoji: emoji.to_owned(),
                        });
                    })
            }))
    }

    /// Someone waits to be let in.
    fn knock(&self, seq: u64, knocking: &[Knock]) -> Option<El> {
        let first = knocking.first()?;
        let line = match knocking.len() - 1 {
            0 => format!("{} wants to join", first.name),
            more => format!("{} wants to join, and {more} more", first.name),
        };
        let answer = |key, label, fill, yes: bool| {
            let id = first.id.clone();
            pill_button(key, label, fill).on_press(move |s: &mut Wasabi, _: &mut Tx| {
                let id = id.clone();
                s.call_command(CallCommand::Admit { seq, id, yes });
            })
        };
        Some(
            row()
                .key("call-knock")
                .gap(12.)
                .center_y()
                .justify_center()
                .flex_wrap()
                .px(16.)
                .py(8.)
                .radius(20.)
                .fill(color(theme::raised()))
                .child(text(line).font(BODY).color(color(theme::text())))
                .child(answer("call-deny", "Deny", None, false))
                .child(answer("call-admit", "Let in", Some(theme::accent()), true)),
        )
    }

    fn call_tile(&self, tile: Tile, portrait: f32) -> El {
        let line = if tile.ours && tile.screen {
            "You’re sharing your screen".to_owned()
        } else if tile.screen {
            format!("{} is sharing their screen", tile.name)
        } else {
            tile.name.to_owned()
        };
        el().key(tile.key)
            .grow(1.)
            .flex_basis(0.)
            .min_w(0.)
            .min_h(0.)
            .radius(12.)
            .clip_rounded(12.)
            .fill(color(0x1f2326))
            .label(line.clone())
            .child(match &tile.picture {
                Some(pixels) => el().pin(Some(0.), Some(0.), Some(0.), Some(0.)).pixels_fit(
                    pixels,
                    if tile.screen {
                        SurfaceFit::Fit
                    } else {
                        SurfaceFit::Fill
                    },
                ),
                None => el()
                    .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                    .center()
                    .child(if tile.ours && tile.screen {
                        icon(Icon::MonitorUp, portrait * 0.6).color(color(0xffffff))
                    } else {
                        self.portrait(tile.chat, tile.name, portrait)
                    }),
            })
            .child(
                el().pin(Some(8.), None, None, Some(8.))
                    .px(8.)
                    .py(3.)
                    .radius(8.)
                    .fill(color(0x000000).alpha(0.55))
                    .child(text(line).font(SMALL).color(color(0xffffff)).truncate()),
            )
            // Over the picture, which would cover a border.
            .when(tile.speaking, |d| {
                d.child(
                    el().key("speaking")
                        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                        .radius(12.)
                        .border(3., color(SPEAKING))
                        .label(format!("{} is speaking", tile.name))
                        .transition(Transition::opacity()),
                )
            })
            .when(tile.hand, |d| {
                d.child(
                    el().pin(None, Some(8.), Some(8.), None)
                        .size(32., 32.)
                        .radius(16.)
                        .center()
                        .fill(color(theme::accent()))
                        .label(format!("{} raised a hand", tile.name))
                        .child(icon(Icon::Hand, 18.).color(color(theme::panel()))),
                )
            })
            .when_some(tile.reaction, |d, r| {
                d.child(
                    el().pin(Some(8.), Some(8.), None, None)
                        .child(emoji_text(&r.emoji, 32.)),
                )
            })
    }

    /// Everyone in a call with several people, a shared screen large above
    /// the others.
    fn group_stage(&self, call: &Call, group: &Group) -> El {
        let screens = self.calls.screens.as_ref().filter(|s| s.0 == call.seq);
        let speaking = self.speaking(call);
        let mut tiles: Vec<Tile> = group
            .people
            .iter()
            .filter(|p| p.here)
            .map(|p| Tile {
                key: format!("tile-{}", p.id),
                name: &p.name,
                chat: &p.chat,
                picture: screens.and_then(|(_, s)| s.person(&p.id)),
                hand: p.hand,
                reaction: p.reaction.as_ref(),
                screen: p.sharing,
                ours: false,
                speaking: speaking.people.contains(&p.id),
            })
            .collect();
        tiles.push(Tile {
            key: "tile-ours".into(),
            name: "You",
            chat: self.own_jid.as_deref().unwrap_or_default(),
            picture: screens
                .map(|(_, s)| s.ours.clone())
                .filter(|p| p.size().0 > 0 && call.camera && !call.sharing),
            hand: call.hand,
            reaction: call.reaction.as_ref(),
            screen: call.sharing,
            ours: true,
            speaking: speaking.ours,
        });
        // Theirs, not ours: we see our own screen already.
        let shared = tiles.iter().position(|t| t.screen && !t.ours);
        let shared = shared.map(|at| tiles.remove(at));
        let room = if shared.is_some() { 6 } else { TILES };
        let hidden = if tiles.len() > room {
            // Ours stays, being last.
            let extra = tiles.len() - room + 1;
            tiles.drain(room - 2..room - 2 + extra);
            extra
        } else {
            0
        };
        let more = (hidden > 0).then(|| {
            el().key("tile-more")
                .grow(1.)
                .flex_basis(0.)
                .radius(12.)
                .center()
                .fill(color(0x1f2326))
                .child(
                    text(format!("+{hidden}"))
                        .font(style(20., 600.))
                        .color(color(0xffffff)),
                )
        });
        let stage = col()
            .key("call-stage")
            .grow(1.)
            .min_h(0.)
            .padding(12.)
            .gap(8.)
            .fill(color(0x000000));
        let line = || row().grow(1.).flex_basis(0.).min_h(0.).gap(8.);
        match shared {
            Some(screen) => stage
                .child(line().child(self.call_tile(screen, 96.)))
                .child(
                    row()
                        .key("call-strip")
                        .h(STRIP)
                        .gap(8.)
                        .children(tiles.into_iter().map(|t| self.call_tile(t, 48.)))
                        .children(more),
                ),
            None => {
                let count = tiles.len() + usize::from(more.is_some());
                let portrait = if count > 6 { 64. } else { 96. };
                let mut all = tiles
                    .into_iter()
                    .map(|t| self.call_tile(t, portrait))
                    .chain(more);
                stage.children(
                    rows_of(count)
                        .into_iter()
                        .map(|n| line().children(all.by_ref().take(n)))
                        .collect::<Vec<El>>(),
                )
            }
        }
    }

    /// Their picture, or who they are, with ours in a corner.
    fn call_stage(&self, call: &Call, name: &str, width: f32) -> (El, bool, bool) {
        if let Some(group) = &call.group
            && call.phase == Phase::Connected
            && group.people.iter().any(|p| p.here)
        {
            let screens = self.calls.screens.as_ref().filter(|s| s.0 == call.seq);
            let picture = group
                .people
                .iter()
                .any(|p| p.here && screens.is_some_and(|(_, s)| s.person(&p.id).is_some()));
            return (self.group_stage(call, group), true, picture);
        }
        let screens = self
            .calls
            .screens
            .as_ref()
            .filter(|s| s.0 == call.seq)
            .map(|s| &s.1);
        let drawn = |p: &&rune::Pixels| p.size().0 > 0;
        let theirs = screens
            .map(|s| &s.theirs)
            .filter(drawn)
            .filter(|_| call.active() && call.their_camera);
        let ours = screens
            .map(|s| &s.ours)
            .filter(drawn)
            .filter(|_| call.camera && !call.sharing);
        // A video call is black behind, so that pictures stand by themselves.
        let dark = call.active() && (call.video_on || call.camera);
        let (strong, quiet) = if dark {
            (0xffffff, color(0xffffff).alpha(0.7))
        } else {
            (theme::text(), color(theme::muted()))
        };
        let body = match theirs {
            Some(pixels) => el()
                .key("call-theirs")
                .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                .label(format!("Video of {name}"))
                .pixels_fit(pixels, SurfaceFit::Fit),
            None => {
                let off = call.active() && call.video_on && !call.their_camera;
                let line = if off && call.phase == Phase::Connected {
                    format!("Camera off · {}", status(call, now()))
                } else {
                    status(call, now())
                };
                col()
                    .key("call-who")
                    .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                    .center()
                    .gap(12.)
                    .child(
                        el().size(176., 176.)
                            .radius(88.)
                            .center()
                            .when(self.speaking(call).theirs, |d| {
                                d.border(4., color(SPEAKING))
                                    .label(format!("{name} is speaking"))
                            })
                            .child(self.portrait(&call.chat, name, 160.)),
                    )
                    .child(
                        text(name.to_owned())
                            .font(style(24., 600.))
                            .color(color(strong))
                            .truncate(),
                    )
                    .child(text(line).font(style(16., 400.)).color(quiet))
            }
        };
        let corner = (width * 0.24).clamp(128., 240.);
        let stage = el()
            .key("call-stage")
            .grow(1.)
            .min_h(0.)
            .when(dark, |d| d.fill(color(0x000000)))
            .child(body)
            .when_some(ours, |d, pixels| {
                d.child(
                    el().key("call-ours")
                        .pin(None, None, Some(16.), Some(16.))
                        .size(corner, corner * 9. / 16.)
                        .radius(12.)
                        .border(1., color(0xffffff).alpha(0.3))
                        .label("Your camera")
                        .pixels_fit(pixels, SurfaceFit::Fill),
                )
            });
        (stage, theirs.is_some(), theirs.is_some() || ours.is_some())
    }

    /// Their asking to switch to video, or ours.
    fn video_question(&self, call: &Call, name: &str) -> Option<El> {
        let seq = call.seq;
        let ask = call.ask?;
        let line = match ask {
            Ask::Ours => "Asking to switch to video…".to_owned(),
            Ask::Theirs => format!("{name} wants to switch to video"),
        };
        Some(
            row()
                .key("call-ask")
                .gap(12.)
                .center_y()
                .justify_center()
                .flex_wrap()
                .px(16.)
                .py(8.)
                .radius(20.)
                .fill(color(theme::raised()))
                .child(text(line).font(BODY).color(color(theme::text())))
                .when(ask == Ask::Theirs, |d| {
                    d.child(pill_button("call-video-no", "Not now", None).on_press(
                        move |s: &mut Wasabi, _: &mut Tx| {
                            s.call_command(CallCommand::RefuseVideo(seq));
                        },
                    ))
                    .child(
                        pill_button("call-video-yes", "Accept", Some(theme::accent()))
                            .on_press(move |s: &mut Wasabi, _: &mut Tx| s.turn_camera(seq, true)),
                    )
                }),
        )
    }

    /// The call over the whole window.
    pub(super) fn call_screen(&self, width: f32, height: f32) -> Option<El> {
        if !self.calls.open {
            return None;
        }
        let call = self.calls.call.as_ref()?;
        let name = self.call_title(call);
        let problem = match (call.no_microphone, call.no_speaker) {
            _ if !call.active() => None,
            (true, true) => Some("No microphone or speaker found. Plug one in."),
            (true, false) => Some("No microphone: they can't hear you."),
            (false, true) => Some("No speaker: you can't hear them."),
            (false, false) => None,
        };
        let (stage, watching, picture) = self.call_stage(call, &name, width);
        // Over a picture the controls leave while the pointer rests.
        let resting = picture
            && !self.calls.reacting
            && self.calls.windows.is_none()
            && call.phase == Phase::Connected
            && self.calls.moved.is_none_or(|at| at.elapsed() >= REST);
        let shown = if resting { 0. } else { 1. };
        let top =
            row()
                .key("call-top")
                .h(64.)
                .px(12.)
                .gap(8.)
                .center_y()
                .opacity(shown)
                .transition(Transition::opacity())
                .child(
                    super::rt::round_button("call-back", "Back to chats", Icon::ArrowLeft)
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                            s.minimize_call(tx);
                        }),
                )
                // Under their picture nothing else says who and how long.
                .when(watching, |d| {
                    d.child(
                        text(format!("{name} · {}", status(call, now())))
                            .font(style(16., 600.))
                            .color(color(theme::text()))
                            .truncate(),
                    )
                })
                .child(frame::drag(el().grow(1.).h_full()))
                .when(call.phase == Phase::Connected, |d| {
                    let seq = call.seq;
                    d.child(
                        super::rt::round_button("call-add", "Add someone", Icon::UserPlus)
                            .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                                s.open_picker(PickerMode::AddToCall(seq), tx);
                            }),
                    )
                    // The window's own buttons are in that corner.
                    .child(el().w(WINDOW_BUTTONS))
                });
        let quiet = |line: String| text(line).font(BODY).color(color(theme::muted()));
        // Whoever speaks into a muted microphone wants to know.
        let heard = self.calls.speaking.as_ref();
        let unheard = heard.is_some_and(|(seq, s)| *seq == call.seq && s.ours);
        let microphone = match (self.settings.push_to_talk, call.muted) {
            _ if call.phase != Phase::Connected => None,
            // Always a line, or the pictures would jump at every press.
            (true, true) => Some("Hold Space to talk"),
            (true, false) => Some("They can hear you"),
            (false, muted) => (muted && unheard).then_some("You’re muted"),
        };
        let inviting = call.inviting.as_ref();
        let inviting = inviting.map(|i| quiet(format!("Calling {}…", i.name)));
        let note = (!self.settings.headphones_noted && call.active()).then(|| {
            row()
                .key("call-headphones")
                .gap(16.)
                .center_y()
                .px(16.)
                .py(8.)
                .radius(16.)
                .fill(color(theme::raised()))
                .child(
                    text("Use headphones for the best sound")
                        .font(BODY)
                        .color(color(theme::text())),
                )
                .child(pill_button("call-headphones-ok", "Got it", None).on_press(
                    |s: &mut Wasabi, _: &mut Tx| {
                        s.settings.headphones_noted = true;
                        s.save_settings();
                    },
                ))
        });
        let danger = |line: &'static str| text(line).font(BODY).color(color(theme::danger()));
        let controls = row()
            .key("call-controls")
            .h(96.)
            .justify_center()
            .center_y()
            .gap(if width < 560. { 12. } else { 24. })
            .opacity(shown)
            .transition(Transition::opacity())
            .when(call.active(), |d| {
                d.child(self.mute_button(call, 56.))
                    .children(self.camera_button(call))
                    .children(self.share_button(call))
                    .children(self.group_buttons(call))
                    .child(self.hang_up_button(call.seq, 56.))
            });
        Some(
            col()
                .key("call-screen")
                .size(width, height)
                .hit()
                .fill(color(theme::chrome()))
                .on_pointer_move(|s: &mut Wasabi, _| s.calls.moved = Some(Instant::now()))
                .child(top)
                .child(stage)
                .child(
                    col()
                        .key("call-notes")
                        .gap(8.)
                        .pt(8.)
                        .items_center()
                        .children(self.video_question(call, &name))
                        .children(
                            call.group
                                .as_ref()
                                .filter(|_| call.phase == Phase::Connected)
                                .and_then(|g| self.knock(call.seq, &g.knocking)),
                        )
                        .children(
                            (self.calls.reacting
                                && call.group.is_some()
                                && call.phase == Phase::Connected)
                                .then(|| self.reaction_row(call.seq)),
                        )
                        .children(
                            self.calls
                                .windows
                                .as_deref()
                                .filter(|_| call.phase == Phase::Connected)
                                .map(|w| self.window_list(call.seq, w, height)),
                        )
                        .children(inviting)
                        .children(microphone.map(|m| quiet(m.to_owned())))
                        .children(problem.map(danger))
                        .children(call.problem.map(danger))
                        .children(note),
                )
                .child(controls),
        )
    }

    /// The card over the app while someone rings.
    pub(super) fn call_card(&self, width: f32, height: f32) -> Option<El> {
        let call = self.calls.call.as_ref()?;
        let unanswered = call.direction == Direction::Incoming && call.connected.is_none();
        let showing = call.phase == Phase::Incoming || (unanswered && !call.active());
        if self.calls.open || !showing {
            return None;
        }
        let name = self.call_title(call);
        let seq = call.seq;
        let action = |button: El, label: &'static str| {
            col()
                .gap(6.)
                .items_center()
                .child(button)
                .child(text(label).font(SMALL).color(color(theme::muted())))
        };
        let decline = action(
            round_action(
                "call-decline",
                "Decline",
                Icon::PhoneOff,
                56.,
                theme::danger(),
                0xffffff,
            )
            .on_press(move |s: &mut Wasabi| s.decline_call(seq)),
            "Decline",
        );
        let accept = |key, label, name, camera: bool| {
            round_action(key, label, name, 56., theme::accent(), theme::panel())
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.answer_call(seq, camera, tx))
        };
        let card = col()
            .key("call-card")
            .w(320.)
            .py(28.)
            .px(20.)
            .gap(10.)
            .items_center()
            .radius(24.)
            .fill(color(theme::panel()))
            .border(1., color(theme::border()))
            .shadow(8., 24., color(0x000000).alpha(0.3))
            .role("dialog")
            .label("Incoming call")
            .child(self.portrait(&call.chat, &name, 96.))
            .child(
                text(name)
                    .font(style(20., 600.))
                    .color(color(theme::text()))
                    .truncate(),
            )
            .child(
                text(status(call, now()))
                    .font(BODY)
                    .color(color(theme::muted())),
            )
            .when(call.active(), |d| {
                let answers = row().gap(if call.video { 36. } else { 56. }).child(decline);
                d.child(if call.video {
                    answers
                        .child(action(
                            round_action(
                                "call-accept-quiet",
                                "Answer with camera off",
                                Icon::VideoOff,
                                56.,
                                theme::raised(),
                                theme::text(),
                            )
                            .on_press(
                                move |s: &mut Wasabi, tx: &mut Tx| s.answer_call(seq, false, tx),
                            ),
                            "Camera off",
                        ))
                        .child(action(
                            accept("call-accept", "Answer with video", Icon::Video, true),
                            "Accept",
                        ))
                } else {
                    answers.child(action(
                        accept("call-accept", "Accept", Icon::Phone, false),
                        "Accept",
                    ))
                })
            });
        Some(
            col()
                .key("call-card-layer")
                .size(width, height)
                .center()
                .hit()
                .fill(color(0x000000).alpha(0.4))
                .child(card),
        )
    }
}

/// An emoji by itself. The heart has no colour of its own.
fn emoji_text(emoji: &str, size: f32) -> El {
    let tint = if emoji == "❤️" {
        0xe3404b
    } else {
        0xffffff
    };
    text(emoji.to_owned())
        .font(style(size, 400.))
        .color(color(tint))
}

/// A round button of a call's controls.
pub(super) fn round_action(
    key: &'static str,
    label: &'static str,
    name: Icon,
    size: f32,
    fill: u32,
    tint: u32,
) -> El {
    el().key(key)
        .size(size, size)
        .radius(999.)
        .center()
        .fill(color(fill))
        .border(1., color(theme::border()))
        .hover_brightness(1.08)
        .press_scale(0.96)
        .cursor(Cursor::Pointer)
        .role("button")
        .label(label)
        .focusable(true)
        .child(icon(name, (size * 0.43).max(16.)).color(color(tint)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calls::Calls;

    fn ringing() -> Call {
        let mut calls = Calls::default();
        calls.offer("X".into(), "a@lid".into(), false, 100);
        calls.current().unwrap().clone()
    }

    #[test]
    fn ringing_is_silent_only_with_notifications_off() {
        let mut call = ringing();
        assert_eq!(tone_for(&call, true), Some(Tone::Ring));
        assert_eq!(tone_for(&call, false), None);
        call.direction = Direction::Outgoing;
        call.phase = Phase::Ringing;
        assert_eq!(tone_for(&call, false), Some(Tone::Ringback));
        for phase in [Phase::Calling, Phase::Connecting, Phase::Connected] {
            call.phase = phase;
            assert_eq!(tone_for(&call, true), None);
        }
    }

    #[test]
    fn tiles_fill_rows_evenly() {
        assert_eq!(rows_of(1), [1]);
        assert_eq!(rows_of(2), [2]);
        assert_eq!(rows_of(3), [2, 1]);
        assert_eq!(rows_of(5), [3, 2]);
        assert_eq!(rows_of(12), [4, 4, 4]);
        for n in 0..40 {
            assert_eq!(rows_of(n).iter().sum::<usize>(), n);
        }
    }

    #[test]
    fn a_group_call_says_who_is_there() {
        let mut call = ringing();
        call.group = Some(Group::default());
        assert_eq!(status(&call, 100), "Incoming group voice call");
        call.phase = Phase::Connected;
        call.connected = Some(100);
        assert_eq!(status(&call, 160), "Waiting for others to join");
        let person = |here| crate::calls::Person {
            here,
            ..Default::default()
        };
        call.group.as_mut().unwrap().people = vec![person(true), person(false)];
        assert_eq!(status(&call, 160), "1:00 · 2 people");
    }

    #[test]
    fn the_status_line_says_where_a_call_is() {
        let mut call = ringing();
        assert_eq!(status(&call, 100), "Incoming voice call");
        call.video = true;
        assert_eq!(status(&call, 100), "Incoming video call");
        call.phase = Phase::Connected;
        call.connected = Some(100);
        assert_eq!(status(&call, 175), "1:15");
        call.phase = Phase::Ended(End::Elsewhere);
        assert_eq!(status(&call, 175), "Answered on another device");
        assert!(!gone_at_once(&call));
        call.phase = Phase::Ended(End::Missed);
        assert!(gone_at_once(&call));
    }
}
