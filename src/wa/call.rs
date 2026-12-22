//! Calls, between the library and the rules in [`crate::calls`]: client
//! events and the user's choices go in, the library is told what the rules
//! say, and the screens hear what the call is now.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use rune::Pixels;

use anyhow::Result;
use futures::channel::mpsc::UnboundedSender as UiSender;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use whatsapp_rust::async_channel;
use whatsapp_rust::prelude::*;
use whatsapp_rust::voip::{
    CallEvent, CallHandle, KeyframeUrgency, VideoFrame, VideoState, VideoUpgradeToken,
};
use whatsapp_rust::wacore::types::call::{
    CallAction, ElsewhereOutcome, IncomingCall, MissedReason,
};
use whatsapp_rust::{CallError, Jid, Server};

use super::{Update, jid};
use crate::calls::picture::{self, Frame, Picture};
use crate::calls::{
    self, Effect, Outcome, PeerVideo, Phase, RECORD_ID, Record, Signal, Wait, audio, camera,
};
use crate::model::{Kind, Status};
use crate::store::{ME, NewMessage, Store};

/// What the user asks of a call.
#[derive(Debug)]
pub enum CallCommand {
    Start {
        chat: String,
        video: bool,
    },
    /// `camera` answers a video call with ours on.
    Accept {
        seq: u64,
        camera: bool,
    },
    Decline(u64),
    HangUp(u64),
    Mute {
        seq: u64,
        on: bool,
    },
    /// The camera button: on in a voice call asks them to switch.
    Camera {
        seq: u64,
        on: bool,
    },
    /// "Not now" to their asking to switch.
    RefuseVideo(u64),
    /// The camera to use from now on, by name; empty for any.
    ChooseCamera(String),
    /// wasabi is quitting: hang up, then say so.
    ShutDown(std::sync::mpsc::Sender<()>),
}

/// How long the library's own teardown is given to be explained by a signal
/// (they declined, they hung up) before it counts as a broken call.
const EXPLAIN: Duration = Duration::from_millis(700);
/// The longest quitting waits for the other side to be told.
const GOODBYE: Duration = Duration::from_secs(1);

/// Where a call's pictures go. The call writes to them from other threads,
/// which redraws what shows them without building the view again.
#[derive(Clone, Debug, Default)]
pub struct Screens {
    pub theirs: Pixels,
    /// Ours, mirrored, as people expect to see themselves.
    pub ours: Pixels,
}

/// A camera that is on. Dropping it turns it off.
pub(super) trait Lens: Send {
    fn keyframe(&self);
}

impl Lens for camera::Capture {
    fn keyframe(&self) {
        camera::Capture::keyframe(self);
    }
}

type OnCamera = Box<dyn Fn(camera::Event) + Send + Sync>;
/// Opens the camera of this name.
type Eye = fn(&str, OnCamera) -> (Box<dyn Lens>, camera::Source);

fn real_eye(name: &str, on_event: OnCamera) -> (Box<dyn Lens>, camera::Source) {
    let (capture, source) = camera::Capture::start(camera::choice(name), on_event);
    (Box::new(capture), source)
}

/// What is asked of the library about video, one at a time and in order.
enum VideoOp {
    On {
        source: camera::Source,
        sink: async_channel::Sender<VideoFrame>,
        /// Whether they have to agree first.
        ask: bool,
        /// Their request, if this answers one.
        request: Option<VideoUpgradeToken>,
        camera: u64,
    },
    Off,
}

/// News from the work done on a call's behalf.
pub(super) enum Note {
    Started {
        seq: u64,
        handle: Result<CallHandle, CallError>,
    },
    /// None: its media is gone.
    Media {
        seq: u64,
        event: Option<CallEvent>,
    },
    Timer {
        seq: u64,
        wait: Wait,
    },
    Devices {
        seq: u64,
        microphone: bool,
        speaker: bool,
    },
    /// The camera numbered so can't go on; `None` if the call let go of it.
    CameraStopped {
        seq: u64,
        camera: u64,
        why: Option<&'static str>,
    },
    /// Their picture needs a keyframe.
    NeedKeyframe(u64),
    NoPicture(u64),
}

type Report = Box<dyn Fn(bool, bool) + Send>;
type Sound = fn(Report) -> audio::Endpoints;

fn real_sound(report: Report) -> audio::Endpoints {
    audio::start(report)
}

pub(super) struct Calls {
    rules: calls::Calls,
    client: Arc<Client>,
    ui: UiSender<Update>,
    notes: UnboundedSender<Note>,
    /// The offer ringing here, needed to answer or decline it.
    offer: Option<(u64, Box<IncomingCall>)>,
    handle: Option<(u64, CallHandle)>,
    /// The open devices; dropped with the call.
    audio: Option<audio::Audio>,
    sound: Sound,
    eye: Eye,
    /// The camera while it is on, numbered; dropping it releases it.
    camera: Option<(u64, Box<dyn Lens>)>,
    cameras: u64,
    /// The number of the camera whose pictures are still wanted.
    live: Arc<AtomicU64>,
    /// Its pictures, until the library takes them.
    source: Option<camera::Source>,
    /// The name of the camera to use.
    device: String,
    /// Decodes their picture; dropped with the call.
    picture: Option<Picture>,
    /// The pictures of the call with this number.
    screens: (u64, Screens),
    /// Video requests to the call with this number.
    video: Option<(u64, UnboundedSender<VideoOp>)>,
    /// Their request to switch to video.
    request: Option<VideoUpgradeToken>,
    /// What the screens were last told.
    shown: Option<calls::Call>,
    /// The last hang-up being sent.
    goodbye: Option<tokio::task::JoinHandle<()>>,
}

impl Calls {
    pub(super) fn new(
        client: Arc<Client>,
        ui: UiSender<Update>,
    ) -> (Self, UnboundedReceiver<Note>) {
        let (notes, heard) = unbounded_channel();
        let calls = Self {
            rules: Default::default(),
            client,
            ui,
            notes,
            offer: None,
            handle: None,
            audio: None,
            sound: real_sound,
            eye: real_eye,
            camera: None,
            cameras: 0,
            live: Default::default(),
            source: None,
            device: String::new(),
            picture: None,
            screens: Default::default(),
            video: None,
            request: None,
            shown: None,
            goodbye: None,
        };
        (calls, heard)
    }

    pub(super) fn command(
        &mut self,
        command: CallCommand,
        online: bool,
        store: &mut Store,
    ) -> Result<()> {
        let now = now();
        let effects = match command {
            CallCommand::Start { chat, video } => {
                if !online {
                    let _ = self.ui.unbounded_send(Update::Problem(
                        "You're offline. Calls need a connection.".into(),
                    ));
                    return Ok(());
                }
                self.rules.start(chat, video, now)
            }
            CallCommand::Accept { seq, camera } => self.rules.accept(seq, camera),
            CallCommand::Camera { seq, on } => self.rules.camera(seq, on),
            CallCommand::RefuseVideo(seq) => {
                self.rules.refuse(seq);
                Vec::new()
            }
            CallCommand::ChooseCamera(name) => {
                self.device = name;
                return Ok(());
            }
            CallCommand::Decline(seq) => self.rules.decline(seq),
            CallCommand::HangUp(seq) => self.rules.hang_up(seq, now),
            CallCommand::Mute { seq, on } => self.rules.mute(seq, on),
            CallCommand::ShutDown(done) => {
                let effects = self.rules.shut_down(now);
                self.run(effects, None, store)?;
                let goodbye = self.goodbye.take();
                tokio::spawn(async move {
                    if let Some(goodbye) = goodbye {
                        let _ = tokio::time::timeout(GOODBYE, goodbye).await;
                    }
                    let _ = done.send(());
                });
                return Ok(());
            }
        };
        self.run(effects, None, store)
    }

    /// The connection dropped, or the account is being unlinked.
    pub(super) fn lost(&mut self, store: &mut Store) -> Result<()> {
        let effects = self.rules.lost(now());
        self.run(effects, None, store)
    }

    /// Everything about the account is gone.
    pub(super) fn clear(&mut self) {
        self.rules.clear();
        self.release();
        if let Some((_, handle)) = self.handle.take() {
            tokio::spawn(async move { handle.hangup_local().await });
        }
        self.publish();
    }

    pub(super) fn event(&mut self, event: &Event, store: &mut Store) -> Result<()> {
        let now = now();
        match event {
            Event::IncomingCall(call) => self.incoming(call, store),
            Event::CallEndedElsewhere(e) => {
                let signal = match e.outcome {
                    ElsewhereOutcome::Accepted => Signal::AnsweredElsewhere,
                    _ => Signal::DeclinedElsewhere,
                };
                let effects = self.rules.signal(&e.call_id, signal, now);
                self.run(effects, None, store)
            }
            Event::MissedCall(m) => match m.reason {
                // Rang while we were away: a line in the chat, no ringing.
                MissedReason::Offline => {
                    let current = self.rules.current().and_then(|c| c.id.as_deref());
                    if m.from.server == Server::Group || current == Some(m.call_id.as_str()) {
                        return Ok(());
                    }
                    let Some(chat) = caller(store, &m.from, None)? else {
                        return Ok(());
                    };
                    self.record(
                        store,
                        Record {
                            chat,
                            id: format!("{RECORD_ID}{}", m.call_id),
                            ts: m.timestamp.as_secs(),
                            from_me: false,
                            // The library doesn't say.
                            video: false,
                            outcome: Outcome::Missed,
                        },
                    )
                }
                _ => {
                    let effects = self.rules.signal(&m.call_id, Signal::Ended, now);
                    self.run(effects, None, store)
                }
            },
            Event::Disconnected(_) => self.lost(store),
            _ => Ok(()),
        }
    }

    fn incoming(&mut self, call: &IncomingCall, store: &mut Store) -> Result<()> {
        let now = now();
        let id = call.action.call_id();
        let effects = match &call.action {
            CallAction::Offer {
                is_video,
                group_jid,
                caller_pn,
                ..
            } => {
                // One-to-one only; group calls ring on the phone.
                if call.offline || call.group.is_some() || group_jid.is_some() {
                    return Ok(());
                }
                let Some(chat) = caller(store, &call.from, caller_pn.as_ref())? else {
                    return Ok(());
                };
                let effects = self.rules.offer(id.to_owned(), chat, *is_video, now);
                if let Some(current) = self.rules.current()
                    && current.id.as_deref() == Some(id)
                    && current.phase == Phase::Incoming
                {
                    self.offer = Some((current.seq, Box::new(call.clone())));
                }
                effects
            }
            CallAction::PreAccept { .. } => self.rules.signal(id, Signal::Ringing, now),
            CallAction::Accept { .. } => self.rules.signal(id, Signal::Accepted, now),
            // `busy` and `enc` speak for one of their devices only.
            CallAction::Reject { reason, .. } => match reason.as_deref() {
                Some("busy" | "enc") => Vec::new(),
                _ => self.rules.signal(id, Signal::Declined, now),
            },
            CallAction::Terminate { reason, .. } => {
                let signal = match reason.as_deref() {
                    Some("accepted_elsewhere") => Signal::AnsweredElsewhere,
                    Some("rejected_elsewhere") => Signal::DeclinedElsewhere,
                    _ => Signal::Ended,
                };
                self.rules.signal(id, signal, now)
            }
            _ => Vec::new(),
        };
        self.run(effects, Some(call), store)
    }

    pub(super) fn note(&mut self, note: Note, store: &mut Store) -> Result<()> {
        let now = now();
        let effects = match note {
            Note::Started { seq, handle } => {
                let wanted = self.rules.active().is_some_and(|c| c.seq == seq);
                match handle {
                    Ok(handle) if !wanted => {
                        // Hung up while it was being set up.
                        self.goodbye = Some(tokio::spawn(async move {
                            handle.terminate().await;
                        }));
                        Vec::new()
                    }
                    Ok(handle) => {
                        let id = handle.call_id().to_owned();
                        self.watch(seq, handle.clone());
                        self.video = Some((seq, self.drive_video(seq, handle.clone())));
                        self.handle = Some((seq, handle));
                        // A camera turned on while the call was being set up.
                        self.attach(seq, false);
                        self.rules.placed(seq, id, now)
                    }
                    Err(e) => {
                        log::warn!("could not set up a call: {}", redact(&e.to_string()));
                        self.rules.broke(seq, now)
                    }
                }
            }
            Note::Media { seq, event } => match event {
                Some(CallEvent::MediaConnected) => self.rules.connected(seq, now),
                Some(
                    CallEvent::RelayAllocateFailed(_)
                    | CallEvent::RelayAllocateTimedOut
                    | CallEvent::MediaSetupFailed(_)
                    | CallEvent::RelayReconnectTimedOut,
                )
                | None => self.rules.broke(seq, now),
                Some(CallEvent::VideoKeyframeNeeded) => {
                    if let Some((_, lens)) = &self.camera {
                        lens.keyframe();
                    }
                    Vec::new()
                }
                Some(CallEvent::PeerVideoStateChanged {
                    state,
                    upgrade_token,
                    ..
                }) => self.their_video(seq, state, upgrade_token),
                Some(_) => Vec::new(),
            },
            Note::Timer { seq, wait } => self.rules.timeout(seq, wait),
            Note::Devices {
                seq,
                microphone,
                speaker,
            } => {
                self.rules.devices(seq, microphone, speaker);
                Vec::new()
            }
            // Of a camera already turned off, it says nothing.
            Note::CameraStopped { seq, camera, why } => match &self.camera {
                Some((on, _)) if *on == camera => self.rules.camera_failed(seq, why),
                _ => Vec::new(),
            },
            Note::NeedKeyframe(seq) => {
                if let Some((_, handle)) = self.handle.as_ref().filter(|h| h.0 == seq) {
                    handle.request_peer_keyframe(KeyframeUrgency::Coalesced);
                }
                Vec::new()
            }
            Note::NoPicture(seq) => {
                self.rules.picture_failed(seq);
                Vec::new()
            }
        };
        self.run(effects, None, store)
    }

    fn their_video(
        &mut self,
        seq: u64,
        state: VideoState,
        request: Option<VideoUpgradeToken>,
    ) -> Vec<Effect> {
        let what = match state {
            VideoState::UpgradeRequest | VideoState::UpgradeRequestV2 => match request {
                Some(request) => {
                    self.request = Some(request);
                    PeerVideo::Asks
                }
                // We were asking too: the library has agreed for both.
                None => PeerVideo::Accepts,
            },
            VideoState::UpgradeAccept => PeerVideo::Accepts,
            VideoState::Enabled => PeerVideo::On,
            VideoState::Stopped | VideoState::Paused => PeerVideo::Off,
            VideoState::UpgradeReject | VideoState::UpgradeRejectByTimeout => PeerVideo::Refuses,
            VideoState::Disabled
            | VideoState::UpgradeCancel
            | VideoState::UpgradeCancelByTimeout
            | VideoState::Error => PeerVideo::Ended,
            _ => return Vec::new(),
        };
        let effects = self.rules.peer_video(seq, what);
        // Their old picture must not show when the camera comes back.
        if self
            .rules
            .active()
            .is_some_and(|c| c.seq == seq && !c.their_camera)
        {
            self.screens(seq).theirs.set(0, 0, Vec::new());
        }
        effects
    }

    /// The pictures of the call with this number.
    fn screens(&mut self, seq: u64) -> Screens {
        if self.screens.0 != seq {
            self.screens = (seq, Screens::default());
        }
        self.screens.1.clone()
    }

    /// Where the call puts their pictures, decoding them.
    fn picture_sink(&mut self, seq: u64) -> async_channel::Sender<VideoFrame> {
        let screens = self.screens(seq);
        let (ui, notes) = (self.ui.clone(), self.notes.clone());
        self.picture
            .get_or_insert_with(|| {
                Picture::start(move |event| match event {
                    picture::Event::Frame(frame) => {
                        show(&screens.theirs, frame, seq, &screens, &ui);
                    }
                    picture::Event::NeedKeyframe => {
                        let _ = notes.send(Note::NeedKeyframe(seq));
                    }
                    picture::Event::Unavailable => {
                        let _ = notes.send(Note::NoPicture(seq));
                    }
                })
            })
            .sink()
    }

    fn open_camera(&mut self, seq: u64) {
        self.cameras += 1;
        let number = self.cameras;
        let live = self.live.clone();
        live.store(number, Relaxed);
        let screens = self.screens(seq);
        let (ui, notes) = (self.ui.clone(), self.notes.clone());
        let (lens, source) = (self.eye)(
            &self.device,
            Box::new(move |event| match event {
                camera::Event::Preview(mut frame) if live.load(Relaxed) == number => {
                    mirror(&mut frame);
                    show(&screens.ours, frame, seq, &screens, &ui);
                }
                camera::Event::Preview(_) => {}
                camera::Event::Stopped(why) => {
                    let _ = notes.send(Note::CameraStopped {
                        seq,
                        camera: number,
                        why,
                    });
                }
            }),
        );
        self.camera = Some((number, lens));
        self.source = Some(source);
    }

    fn close_camera(&mut self) {
        self.live.store(0, Relaxed);
        self.camera = None;
        self.source = None;
    }

    /// Give the library a camera it hasn't got yet, if it can take it now.
    fn attach(&mut self, seq: u64, ask: bool) {
        if !self.video.as_ref().is_some_and(|v| v.0 == seq) {
            return;
        }
        let (Some(source), Some((camera, _))) = (self.source.take(), &self.camera) else {
            return;
        };
        let op = VideoOp::On {
            source,
            camera: *camera,
            sink: self.picture_sink(seq),
            ask,
            request: self.request.take(),
        };
        if let Some((_, video)) = &self.video {
            let _ = video.send(op);
        }
    }

    /// Does the video requests of a call, until the call is let go of.
    fn drive_video(&self, seq: u64, handle: CallHandle) -> UnboundedSender<VideoOp> {
        let (ops, mut asked) = unbounded_channel();
        let notes = self.notes.clone();
        tokio::spawn(async move {
            while let Some(op) = asked.recv().await {
                match op {
                    VideoOp::On {
                        source,
                        sink,
                        ask,
                        request,
                        camera,
                    } => {
                        if let Err(e) = turn_on(&handle, source, sink, ask, request).await {
                            log::warn!("video: {}", redact(&e.to_string()));
                            let _ = notes.send(Note::CameraStopped {
                                seq,
                                camera,
                                why: Some("Video couldn’t be turned on"),
                            });
                        }
                    }
                    VideoOp::Off => {
                        let sending = handle
                            .video_states()
                            .is_some_and(|(ours, _)| !ours.is_inactive_for_call_mode());
                        if sending && let Err(e) = handle.stop_video().await {
                            log::warn!("video off: {}", redact(&e.to_string()));
                        }
                    }
                }
            }
        });
        ops
    }

    /// Let go of the devices and decoder, at once.
    fn release(&mut self) {
        // The microphone and camera go first: nothing may delay it.
        self.audio = None;
        self.close_camera();
        self.picture = None;
        self.video = None;
        self.request = None;
        self.offer = None;
    }

    /// Pass on what the call's media says, and when it is over.
    fn watch(&self, seq: u64, handle: CallHandle) {
        let events = handle.take_events();
        let notes = self.notes.clone();
        tokio::spawn(async move {
            let ended = async {
                let Some(mut events) = events else {
                    return handle.wait_ended().await;
                };
                loop {
                    tokio::select! {
                        () = handle.wait_ended() => return,
                        event = events.recv() => match event {
                            // The end is told below, once a signal has had
                            // its chance to say why.
                            Ok(CallEvent::Closed(_)) | Err(_) => return handle.wait_ended().await,
                            Ok(event) => {
                                let _ = notes.send(Note::Media { seq, event: Some(event) });
                            }
                        },
                    }
                }
            };
            ended.await;
            tokio::time::sleep(EXPLAIN).await;
            let _ = notes.send(Note::Media { seq, event: None });
        });
    }

    fn run(
        &mut self,
        effects: Vec<Effect>,
        offered: Option<&IncomingCall>,
        store: &mut Store,
    ) -> Result<()> {
        let mut records = Vec::new();
        for effect in effects {
            match effect {
                Effect::Place { seq, chat, video } => self.place(seq, &chat, video),
                Effect::Answer { seq } => self.answer(seq),
                Effect::Reject { id } => {
                    let offer = offered
                        .filter(|c| c.action.call_id() == id)
                        .or(self.offer.as_ref().map(|(_, c)| &**c))
                        .filter(|c| c.action.call_id() == id);
                    if let Some(offer) = offer.cloned() {
                        let client = self.client.clone();
                        self.goodbye = Some(tokio::spawn(async move {
                            if let Err(e) = client.voip().reject(&offer).await {
                                log::warn!("could not decline a call: {}", redact(&e.to_string()));
                            }
                        }));
                    }
                }
                Effect::Terminate { seq } => {
                    if let Some(handle) = self.take_handle(seq) {
                        self.goodbye = Some(tokio::spawn(async move {
                            handle.terminate().await;
                        }));
                    }
                }
                Effect::Release { seq } => {
                    if let Some(handle) = self.take_handle(seq) {
                        tokio::spawn(async move { handle.hangup_local().await });
                    }
                }
                Effect::Mute { seq, on } => {
                    if let Some((_, handle)) = self.handle.as_ref().filter(|h| h.0 == seq) {
                        let handle = handle.clone();
                        tokio::spawn(async move {
                            // The microphone is muted here even if they
                            // aren't told.
                            if let Err(e) = handle.set_muted(on).await {
                                log::warn!("mute: {}", redact(&e.to_string()));
                            }
                        });
                    }
                }
                Effect::Camera { seq, on: true, ask } => {
                    self.open_camera(seq);
                    self.attach(seq, ask);
                }
                Effect::Camera { seq, on: false, .. } => {
                    self.close_camera();
                    self.screens(seq).ours.set(0, 0, Vec::new());
                    if let Some((_, video)) = self.video.as_ref().filter(|v| v.0 == seq) {
                        let _ = video.send(VideoOp::Off);
                    }
                }
                Effect::Timer { seq, wait } => {
                    let notes = self.notes.clone();
                    let ask = self.rules.current().and_then(|c| c.ask);
                    let after = Duration::from_secs(wait.secs(ask));
                    tokio::spawn(async move {
                        tokio::time::sleep(after).await;
                        let _ = notes.send(Note::Timer { seq, wait });
                    });
                }
                Effect::Record(record) => records.push(record),
            }
        }
        if self.rules.active().is_none() {
            self.release();
        }
        self.publish();
        for record in records {
            self.record(store, record)?;
        }
        Ok(())
    }

    fn take_handle(&mut self, seq: u64) -> Option<CallHandle> {
        self.handle
            .take_if(|(held, _)| *held == seq)
            .map(|(_, handle)| handle)
    }

    fn open_sound(&mut self, seq: u64) -> audio::Endpoints {
        let notes = self.notes.clone();
        (self.sound)(Box::new(move |microphone, speaker| {
            let _ = notes.send(Note::Devices {
                seq,
                microphone,
                speaker,
            });
        }))
    }

    /// Our end of a video call: the camera's pictures, or none, and where
    /// theirs go.
    fn video_ends(&mut self, seq: u64) -> (camera::Source, async_channel::Sender<VideoFrame>) {
        let source = self.source.take().unwrap_or_else(camera::Source::silent);
        (source, self.picture_sink(seq))
    }

    fn place(&mut self, seq: u64, chat: &str, video: bool) {
        let Ok(peer) = chat.parse::<Jid>() else {
            let _ = self.notes.send(Note::Media { seq, event: None });
            return;
        };
        let sound = self.open_sound(seq);
        self.audio = Some(sound.audio);
        let ends = video.then(|| self.video_ends(seq));
        let (client, notes) = (self.client.clone(), self.notes.clone());
        tokio::spawn(async move {
            let voip = client.voip();
            let mut call = voip.call(&peer).audio(sound.microphone, sound.speaker);
            if let Some((source, sink)) = ends {
                call = call.video(source, sink);
            }
            let handle = call.start().await;
            let _ = notes.send(Note::Started { seq, handle });
        });
    }

    fn answer(&mut self, seq: u64) {
        let Some((_, offer)) = self.offer.as_ref().filter(|o| o.0 == seq) else {
            let _ = self.notes.send(Note::Media { seq, event: None });
            return;
        };
        let offer = offer.clone();
        let sound = self.open_sound(seq);
        self.audio = Some(sound.audio);
        let video = self.rules.active().is_some_and(|c| c.video);
        let ends = video.then(|| self.video_ends(seq));
        let (client, notes) = (self.client.clone(), self.notes.clone());
        tokio::spawn(async move {
            let voip = client.voip();
            let mut call = voip.accept(&offer).audio(sound.microphone, sound.speaker);
            if let Some((source, sink)) = ends {
                call = call.video(source, sink);
            }
            let handle = call.start().await;
            let _ = notes.send(Note::Started { seq, handle });
        });
    }

    fn publish(&mut self) {
        let now = self.rules.current();
        if now != self.shown.as_ref() {
            self.shown = now.cloned();
            let _ = self.ui.unbounded_send(Update::Call(self.shown.clone()));
        }
    }

    /// Write the call's line in its chat, and tell of a missed one.
    fn record(&mut self, store: &mut Store, record: Record) -> Result<()> {
        let missed = record.outcome == Outcome::Missed && !record.from_me;
        let message = NewMessage {
            chat_jid: record.chat.clone(),
            sender_jid: if record.from_me {
                ME.to_owned()
            } else {
                record.chat.clone()
            },
            msg_id: record.id,
            from_me: record.from_me,
            ts: record.ts,
            kind: Kind::Call,
            body: Some(calls::describe(record.video, record.outcome)),
            status: Status::Delivered,
            count_unread: missed,
            raw: None,
            quote: None,
            forwarded: false,
        };
        if !store.write(|w| w.insert_message(&message))? {
            return Ok(());
        }
        let _ = self.ui.unbounded_send(Update::DataChanged);
        if missed {
            let _ = self.ui.unbounded_send(Update::MissedCall {
                name: store.chat_name(&record.chat)?,
                chat: record.chat,
                video: record.video,
            });
        }
        Ok(())
    }
}

/// Start sending our camera, however the call's video stands.
async fn turn_on(
    handle: &CallHandle,
    source: camera::Source,
    sink: async_channel::Sender<VideoFrame>,
    ask: bool,
    request: Option<VideoUpgradeToken>,
) -> Result<(), CallError> {
    let (ours, theirs) = handle
        .video_states()
        .unwrap_or((VideoState::Disabled, VideoState::Disabled));
    match request {
        Some(request) if theirs.is_upgrade_request() => {
            handle.accept_video(request, source, sink).await
        }
        _ if ask && theirs.is_inactive_for_call_mode() => handle.start_video(source, sink).await,
        _ => {
            // Still holding an older camera: it has to go first.
            if ours == VideoState::Enabled {
                handle.stop_video().await?;
            }
            handle.resume_video(source, sink).await
        }
    }
}

/// Draw a picture, and have the view built again for the first one, which
/// takes its place from then on.
fn show(on: &Pixels, frame: Frame, seq: u64, screens: &Screens, ui: &UiSender<Update>) {
    let first = on.size().0 == 0;
    on.set(frame.width, frame.height, frame.rgba);
    if first {
        let _ = ui.unbounded_send(Update::CallScreens(seq, screens.clone()));
    }
}

/// Left for right.
fn mirror(frame: &mut Frame) {
    let row = frame.width as usize * 4;
    if row == 0 {
        return;
    }
    for line in frame.rgba.chunks_exact_mut(row) {
        line.as_chunks_mut::<4>().0.reverse();
    }
}

/// The chat a caller belongs to, or None for someone who is blocked. Also
/// notes that their two addresses are one person.
fn caller(store: &mut Store, from: &Jid, phone: Option<&Jid>) -> Result<Option<String>> {
    let from_id = jid(from);
    let phone = phone.map(jid);
    let chat = store.write(|w| {
        if let Some(phone) = &phone
            && from.is_lid()
        {
            w.add_alias(&from_id, phone)?;
        }
        w.resolve(&from_id)
    })?;
    let blocked = store.blocked()?;
    let is_blocked = [Some(&chat), Some(&from_id), phone.as_ref()]
        .into_iter()
        .flatten()
        .any(|id| blocked.contains(id));
    Ok((!is_blocked).then_some(chat))
}

/// Errors can name people: take out anything that looks like a number.
fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut digits = String::new();
    for c in text.chars().chain(std::iter::once('\0')) {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        if digits.len() >= 5 {
            out.push('…');
        } else {
            out.push_str(&digits);
        }
        digits.clear();
        if c != '\0' {
            out.push(c);
        }
    }
    out
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
#[path = "call_tests.rs"]
mod tests;
