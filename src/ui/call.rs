//! The call screens: the card while someone rings, the full screen of a call,
//! and the bar that keeps it in reach while chatting.

use std::time::{Duration, Instant};

use rune::{Cursor, El, SurfaceFit, Transition, Tx, col, el, row, text};

use super::rt::{BODY, SMALL, Task, When, color, pill_button, style};
use super::{Icon, Wasabi, frame, icon, theme};
use crate::calls::audio::{self, Tone};
use crate::calls::{Ask, Call, Direction, End, Phase, clock};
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
}

fn kind_name(video: bool) -> &'static str {
    if video { "Video call" } else { "Voice call" }
}

/// The line under the name.
fn status(call: &Call, now: i64) -> String {
    match call.phase {
        Phase::Calling => "Calling…".into(),
        Phase::Ringing => "Ringing…".into(),
        Phase::Incoming => format!("Incoming {}", kind_name(call.video).to_lowercase()),
        Phase::Connecting => "Connecting…".into(),
        Phase::Connected => clock(call.seconds(now)),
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

    /// Whether a call can be started from this chat right now.
    pub(super) fn can_call(&self, chat: &str) -> bool {
        matches!(self.link, Link::Online)
            && (chat.ends_with("@s.whatsapp.net") || chat.ends_with("@lid"))
            && self.own_jid.as_deref() != Some(chat)
            && !self.is_blocked(chat)
            && !self.calls.call.as_ref().is_some_and(Call::active)
    }

    fn call_command(&self, command: CallCommand) {
        let _ = self.commands.send(Command::Call(command));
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

    fn hang_up(&mut self, seq: u64) {
        self.calls.tone = None;
        self.call_command(CallCommand::HangUp(seq));
    }

    /// The call changed.
    pub(super) fn show_call(&mut self, call: Option<Call>, tx: &mut Tx) {
        let Some(call) = call else {
            self.calls = State::default();
            return;
        };
        let fresh = self.calls.call.as_ref().is_none_or(|c| c.seq != call.seq);
        if fresh {
            self.calls = State {
                // They may be told just ahead of the call itself.
                screens: self.calls.screens.take(),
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
            let what = format!("Incoming {}", kind_name(call.video).to_lowercase());
            let shown = notify::call(
                &self.call_name(&call.chat),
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
        if gone_at_once(&call) {
            self.calls = State::default();
            return;
        }
        if !call.active() && self.calls.clear.is_none() {
            self.calls.clear = Some(self.after(LINGER, move |s, _| {
                if s.calls.call.as_ref().is_some_and(|c| c.seq == seq) {
                    s.calls = State::default();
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
            }
        })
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
        let name = self.call_name(&call.chat);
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
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                            s.calls.open = true;
                            s.make_way_for_call();
                            tx.blur();
                        }),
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
        let usable =
            call.phase != Phase::Incoming && (call.video_on || call.phase == Phase::Connected);
        if !usable {
            return None;
        }
        let (seq, on) = (call.seq, call.camera);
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

    /// Their picture, or who they are, with ours in a corner.
    fn call_stage(&self, call: &Call, name: &str, width: f32) -> (El, bool, bool) {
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
            .filter(|_| call.camera);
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
                    .child(self.portrait(&call.chat, name, 160.))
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
        let name = self.call_name(&call.chat);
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
            && call.phase == Phase::Connected
            && self.calls.moved.is_none_or(|at| at.elapsed() >= REST);
        let shown = if resting { 0. } else { 1. };
        let top = row()
            .key("call-top")
            .h(64.)
            .px(12.)
            .gap(8.)
            .center_y()
            .opacity(shown)
            .transition(Transition::opacity())
            .child(
                super::rt::round_button("call-back", "Back to chats", Icon::ArrowLeft).on_press(
                    |s: &mut Wasabi, tx: &mut Tx| {
                        s.minimize_call(tx);
                    },
                ),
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
            .child(frame::drag(el().grow(1.).h_full()));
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
            .gap(32.)
            .opacity(shown)
            .transition(Transition::opacity())
            .when(call.active(), |d| {
                d.child(self.mute_button(call, 56.))
                    .children(self.camera_button(call))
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
        let name = self.call_name(&call.chat);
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

/// A round button of a call's controls.
fn round_action(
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
