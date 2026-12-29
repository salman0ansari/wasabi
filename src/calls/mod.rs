//! The one call there can be at a time, and its rules. No UI, no devices and
//! nothing from the library: what happens goes in, what to do comes out, so
//! every order of events can be tested.

pub mod audio;
pub mod camera;
pub mod check;
pub mod picture;
pub mod voice;
pub mod wall;

/// How long a call may ring, or take to connect, before we give up.
pub const RING_SECS: u64 = 45;

/// How long our asking to switch to video waits. The library gives up after
/// five seconds (`VIDEO_UPGRADE_TIMEOUT`), so this is only a little more.
pub const ASKING_SECS: u64 = 6;

/// How long their asking stays up if we don't hear that they gave up.
pub const ASKED_SECS: u64 = 30;

/// How long to wait for the network to come back to a call that lost it.
pub const BACK_SECS: u64 = 60;

/// After that, how long to wait for word that the other side has hung up in
/// the meantime.
pub const AGAIN_SECS: u64 = 2;

/// How long before the connection its sound may stop, for both to have gone
/// by the same change of network.
const TOGETHER: i64 = 45;

/// How long a reaction stays up.
pub const REACTION_SECS: u64 = 5;

const NOT_SWITCHED: &str = "They didn't switch to video";

/// Signals kept while our own offer has no call id yet.
const EARLY: usize = 8;

/// How far apart our record of a call and WhatsApp's may be, besides the
/// length of the call itself.
const RECORD_SLACK: i64 = 120;

/// The start of the message id of a call record wasabi wrote itself. Such a
/// row is no message: WhatsApp is never told about it.
pub const RECORD_ID: &str = "call:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Outgoing,
    Incoming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Our offer is on its way.
    Calling,
    /// Their phone says it is ringing.
    Ringing,
    /// Ringing here.
    Incoming,
    /// Answered, the sound not yet through.
    Connecting,
    Connected,
    /// The network went while connected. Once it is back they are called
    /// again, or the link's call joined again.
    Reconnecting,
    /// Over, and why. The next call may start.
    Ended(End),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Ended,
    Declined,
    NoAnswer,
    Failed,
    /// Answered on another of our devices.
    Elsewhere,
    DeclinedElsewhere,
    /// The connection to WhatsApp went.
    Lost,
    /// They called and gave up, or it rang out.
    Missed,
}

impl End {
    pub fn label(self) -> &'static str {
        match self {
            End::Ended => "Call ended",
            End::Declined => "Call declined",
            End::NoAnswer => "No answer",
            End::Failed => "Couldn't connect",
            End::Elsewhere => "Answered on another device",
            End::DeclinedElsewhere => "Declined on another device",
            End::Lost => "Connection lost",
            End::Missed => "Missed call",
        }
    }
}

/// A question about switching a voice call to video that has no answer yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// We turned our camera on and wait for them.
    Ours,
    /// They want to, and wait for us.
    Theirs,
}

/// Someone in a call with several people, besides us.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Person {
    /// Their address in the call.
    pub id: String,
    /// The chat they are known by here.
    pub chat: String,
    pub name: String,
    /// In the call now, rather than rung or gone.
    pub here: bool,
    pub hand: bool,
    pub sharing: bool,
    pub reaction: Option<Reaction>,
}

/// Numbered, so a late timer takes away only its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    pub emoji: String,
    number: u32,
}

/// Someone waiting for us to let them into a call made by link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Knock {
    pub id: String,
    pub name: String,
}

/// What a call with several people has besides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    pub people: Vec<Person>,
    pub knocking: Vec<Knock>,
    /// Who rang us.
    pub caller: Option<String>,
    /// Joined by a link: it belongs to no chat.
    pub link: bool,
}

/// Someone being rung into the call by us.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub chat: String,
    pub name: String,
    number: u32,
}

/// Who is heard at the moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Speaking {
    /// Our microphone hears a voice, muted or not.
    pub ours: bool,
    /// The one person of a call for two.
    pub theirs: bool,
    /// Those of a call with several, by their address in it.
    pub people: Vec<String>,
}

/// The current call, or the one just over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// wasabi's own number for it: what the screens and timers name it by.
    pub seq: u64,
    /// WhatsApp's id, unknown while our offer is being made.
    pub id: Option<String>,
    /// The chat it is with; empty for a call joined by link.
    pub chat: String,
    /// Set for a call with several people.
    pub group: Option<Group>,
    /// The link it was joined by.
    link: Option<String>,
    pub direction: Direction,
    /// A video call: offered as one, or switched to one since.
    pub video: bool,
    pub phase: Phase,
    pub muted: bool,
    /// Unix seconds.
    pub started: i64,
    pub connected: Option<i64>,
    /// The microphone or speaker can't be used just now.
    pub no_microphone: bool,
    pub no_speaker: bool,
    /// The call shows video: it was offered so, or both agreed to switch.
    pub video_on: bool,
    /// Our camera, or our screen in its place, is meant to be on. Only ever
    /// set by a press.
    pub camera: bool,
    /// What we send is our screen.
    pub sharing: bool,
    /// Our hand is up.
    pub hand: bool,
    pub reaction: Option<Reaction>,
    reactions: u32,
    pub inviting: Option<Invite>,
    invites: u32,
    pub their_camera: bool,
    pub ask: Option<Ask>,
    /// Numbers the questions, so a late timer ends only its own.
    asks: u32,
    /// What went wrong with a picture, to show.
    pub problem: Option<&'static str>,
}

impl Call {
    /// They agreed to video, or began sending it.
    fn show_video(&mut self) {
        self.video = true;
        self.video_on = true;
        self.their_camera = true;
    }

    /// Neither camera nor screen is sent any more.
    fn video_off(&mut self) {
        self.camera = false;
        self.sharing = false;
    }

    /// Whether the camera or screen can be turned on. A group's voice call
    /// can't be switched to video.
    pub fn can_send_video(&self) -> bool {
        !matches!(self.phase, Phase::Incoming | Phase::Reconnecting)
            && (self.video_on || (self.phase == Phase::Connected && self.group.is_none()))
    }

    /// Whether it can be taken up again after a loss. A group's call can't:
    /// that would ring everyone.
    fn resumes(&self) -> bool {
        self.phase == Phase::Connected && (self.group.is_none() || self.link.is_some())
    }

    pub fn active(&self) -> bool {
        !matches!(self.phase, Phase::Ended(_))
    }

    /// How long it has been connected.
    pub fn seconds(&self, now: i64) -> u32 {
        self.connected.map_or(0, |at| {
            now.saturating_sub(at).clamp(0, u32::MAX.into()) as u32
        })
    }
}

/// How a call went, for the line it leaves in the chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Answered(u32),
    Missed,
    NoAnswer,
    Declined,
    Failed,
    Elsewhere,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub chat: String,
    /// The message id to keep it under.
    pub id: String,
    /// When the call began.
    pub ts: i64,
    pub from_me: bool,
    /// Who rang, where that isn't the chat itself.
    pub caller: Option<String>,
    pub video: bool,
    pub outcome: Outcome,
}

/// `m:ss`, or `h:mm:ss` from an hour on.
pub fn clock(seconds: u32) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// The words of a call's line in the chat.
pub fn describe(video: bool, outcome: Outcome) -> String {
    let (kind, lower) = if video {
        ("Video call", "video call")
    } else {
        ("Voice call", "voice call")
    };
    match outcome {
        Outcome::Answered(0) => kind.to_owned(),
        Outcome::Answered(secs) => format!("{kind} · {}", clock(secs)),
        Outcome::Missed => format!("Missed {lower}"),
        Outcome::NoAnswer => format!("{kind} · No answer"),
        Outcome::Declined => format!("{kind} · Declined"),
        Outcome::Failed => format!("{kind} · Couldn't connect"),
        Outcome::Elsewhere => format!("{kind} · Answered on another device"),
    }
}

/// Whether a call's line says that nobody took it.
pub fn is_missed(body: &str) -> bool {
    body.starts_with("Missed ")
}

/// Whether a call's line names a video call.
fn is_video(body: &str) -> bool {
    body.to_lowercase().contains("video")
}

/// The length a call's line names, if it names one.
fn length(body: &str) -> i64 {
    let Some((_, time)) = body.rsplit_once(" · ") else {
        return 0;
    };
    time.split(':')
        .try_fold(0i64, |sum, part| Some(sum * 60 + part.parse::<i64>().ok()?))
        .unwrap_or(0)
}

/// Whether two call lines, one ours and one WhatsApp's, are the same call.
pub fn same_record(a_ts: i64, a_body: &str, b_ts: i64, b_body: &str) -> bool {
    let slack = RECORD_SLACK + length(a_body).max(length(b_body));
    is_video(a_body) == is_video(b_body) && a_ts.abs_diff(b_ts) <= slack as u64
}

/// Which wait a timer is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Ring,
    Connect,
    /// The question to switch to video with this number.
    Ask(u32),
    /// The reaction with this number.
    Reaction(u32),
    /// The person rung with this number.
    Invite(u32),
    /// The network, to come back.
    Back,
    /// A moment before calling again.
    Again,
}

impl Wait {
    pub fn secs(self, ask: Option<Ask>) -> u64 {
        match self {
            Wait::Ring | Wait::Connect | Wait::Invite(_) => RING_SECS,
            Wait::Ask(_) if ask == Some(Ask::Theirs) => ASKED_SECS,
            Wait::Ask(_) => ASKING_SECS,
            Wait::Reaction(_) => REACTION_SECS,
            Wait::Back => BACK_SECS,
            Wait::Again => AGAIN_SECS,
        }
    }
}

/// What the other side did about video in a call under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerVideo {
    /// Asks to switch the call to video.
    Asks,
    /// Agreed to our asking.
    Accepts,
    /// Said no to it.
    Refuses,
    /// Their camera is on.
    On,
    /// Their camera is off; the call still shows video.
    Off,
    /// Video is over for both, or their asking is withdrawn.
    Ended,
}

/// Something the other side said about a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Ringing,
    Accepted,
    Declined,
    /// They hung up, or gave up calling.
    Ended,
    AnsweredElsewhere,
    DeclinedElsewhere,
}

/// What the caller of these rules has to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Open the sound devices and send our offer.
    Place {
        seq: u64,
        chat: String,
        video: bool,
    },
    /// Open the sound devices and join the call this link leads to.
    Join {
        seq: u64,
        link: String,
        video: bool,
    },
    /// Open the sound devices and accept the offer.
    Answer {
        seq: u64,
    },
    /// Decline the offer with this WhatsApp id.
    Reject {
        id: String,
    },
    /// Hang up, telling the other side.
    Terminate {
        seq: u64,
    },
    /// Let go of what belongs to this call, saying nothing.
    Release {
        seq: u64,
    },
    Mute {
        seq: u64,
        on: bool,
    },
    /// Turn our camera on or off, and tell the other side. `ask` when turning
    /// it on first needs them to agree. Only a press leads to `on`.
    Camera {
        seq: u64,
        on: bool,
        ask: bool,
    },
    /// Send our screen where the camera's picture would go. Only a press
    /// leads here.
    Screen {
        seq: u64,
        ask: bool,
        /// One window, by its number; the whole screen without.
        window: Option<String>,
    },
    Hand {
        seq: u64,
        on: bool,
    },
    React {
        seq: u64,
        emoji: String,
    },
    /// Ring this person into the call; `again` when they belong to it already
    /// and aren't there.
    Invite {
        seq: u64,
        chat: String,
        again: bool,
        number: u32,
    },
    /// Call [`Calls::timeout`] after [`Wait::secs`].
    Timer {
        seq: u64,
        wait: Wait,
    },
    Record(Record),
}

#[derive(Default)]
pub struct Calls {
    current: Option<Call>,
    last_seq: u64,
    early: Vec<(String, Signal)>,
    /// A call whose sound stopped, and when: the connection may follow.
    stopped: Option<(Call, i64)>,
    /// The connection is back, for the call that waits for it.
    back: bool,
}

impl Calls {
    pub fn current(&self) -> Option<&Call> {
        self.current.as_ref()
    }

    /// The call under way, if there is one.
    pub fn active(&self) -> Option<&Call> {
        self.current.as_ref().filter(|c| c.active())
    }

    /// Forget everything, as after unlinking.
    pub fn clear(&mut self) {
        *self = Self {
            last_seq: self.last_seq,
            ..Self::default()
        };
    }

    fn begin(
        &mut self,
        id: Option<String>,
        chat: String,
        direction: Direction,
        video: bool,
        now: i64,
    ) -> u64 {
        self.last_seq += 1;
        self.early.clear();
        self.stopped = None;
        self.current = Some(Call {
            seq: self.last_seq,
            id,
            group: is_group(&chat).then(Group::default),
            link: None,
            chat,
            direction,
            video,
            phase: match direction {
                Direction::Outgoing => Phase::Calling,
                Direction::Incoming => Phase::Incoming,
            },
            muted: false,
            started: now,
            connected: None,
            no_microphone: false,
            no_speaker: false,
            video_on: video,
            // Ringing here, nothing is opened until the user answers.
            camera: video && direction == Direction::Outgoing,
            sharing: false,
            hand: false,
            reaction: None,
            reactions: 0,
            inviting: None,
            invites: 0,
            their_camera: video,
            ask: None,
            asks: 0,
            problem: None,
        });
        self.last_seq
    }

    fn call(&mut self, seq: u64) -> Option<&mut Call> {
        self.current.as_mut().filter(|c| c.seq == seq && c.active())
    }

    /// End the current call, leaving its line.
    fn end(&mut self, end: End, outcome: Outcome, out: &mut Vec<Effect>) {
        let Some(call) = self.current.as_mut().filter(|c| c.active()) else {
            return;
        };
        let before = std::mem::replace(&mut call.phase, Phase::Ended(end));
        call.video_off();
        call.hand = false;
        call.reaction = None;
        call.inviting = None;
        call.their_camera = false;
        call.ask = None;
        call.problem = None;
        self.early.clear();
        // A call by link has no chat to leave a line in, and one that waits
        // for the network has left its line.
        if call.chat.is_empty() || before == Phase::Reconnecting {
            return;
        }
        out.push(Effect::Record(Record {
            chat: call.chat.clone(),
            caller: call.group.as_ref().and_then(|g| g.caller.clone()),
            id: match &call.id {
                Some(id) => format!("{RECORD_ID}{id}"),
                None => format!("{RECORD_ID}{}-{}", call.started, call.seq),
            },
            ts: call.started,
            from_me: call.direction == Direction::Outgoing,
            video: call.video,
            outcome,
        }));
    }

    /// The user rings someone. Nothing happens while a call is under way.
    pub fn start(&mut self, chat: String, video: bool, now: i64) -> Vec<Effect> {
        if self.active().is_some() {
            return Vec::new();
        }
        let seq = self.begin(None, chat.clone(), Direction::Outgoing, video, now);
        let mut out = Vec::new();
        if video {
            // Ahead of the offer, which takes the camera's pictures.
            out.push(Effect::Camera {
                seq,
                on: true,
                ask: false,
            });
        }
        out.push(Effect::Place { seq, chat, video });
        out.push(Effect::Timer {
            seq,
            wait: Wait::Ring,
        });
        out
    }

    /// Join the call a link leads to, our camera off. It has no ringing, and
    /// no end to the wait: someone may have to let us in.
    pub fn join(&mut self, link: String, video: bool, now: i64) -> Vec<Effect> {
        if self.active().is_some() {
            return Vec::new();
        }
        let seq = self.begin(None, String::new(), Direction::Outgoing, video, now);
        if let Some(call) = self.call(seq) {
            call.phase = Phase::Connecting;
            call.link = Some(link.clone());
            call.camera = false;
            call.group = Some(Group {
                link: true,
                ..Group::default()
            });
        }
        vec![Effect::Join { seq, link, video }]
    }

    /// Someone rings us, alone.
    pub fn offer(&mut self, id: String, chat: String, video: bool, now: i64) -> Vec<Effect> {
        self.offered(id, chat, None, video, now)
    }

    /// `caller` rings us into a call with several people.
    pub fn offer_group(
        &mut self,
        id: String,
        chat: String,
        caller: String,
        video: bool,
        now: i64,
    ) -> Vec<Effect> {
        self.offered(id, chat, Some(caller), video, now)
    }

    /// A second caller is declined and noted as missed.
    fn offered(
        &mut self,
        id: String,
        chat: String,
        caller: Option<String>,
        video: bool,
        now: i64,
    ) -> Vec<Effect> {
        // The same offer again.
        if self
            .current
            .as_ref()
            .is_some_and(|c| c.id.as_deref() == Some(id.as_str()))
        {
            return Vec::new();
        }
        // A call that waits for the network gives way: it may be them.
        if self
            .active()
            .is_some_and(|c| c.phase != Phase::Reconnecting)
        {
            return vec![
                Effect::Reject { id: id.clone() },
                Effect::Record(Record {
                    chat,
                    caller,
                    id: format!("{RECORD_ID}{id}"),
                    ts: now,
                    from_me: false,
                    video,
                    outcome: Outcome::Missed,
                }),
            ];
        }
        let seq = self.begin(Some(id), chat, Direction::Incoming, video, now);
        if let (Some(call), Some(caller)) = (self.current.as_mut(), caller) {
            call.group = Some(Group {
                caller: Some(caller),
                ..Group::default()
            });
        }
        vec![Effect::Timer {
            seq,
            wait: Wait::Ring,
        }]
    }

    /// The library has our call under way: it has an id from now on.
    pub fn placed(&mut self, seq: u64, id: String, now: i64) -> Vec<Effect> {
        let Some(call) = self.call(seq) else {
            // Hung up while it was being set up: it must not go on.
            return vec![Effect::Terminate { seq }];
        };
        call.id = Some(id.clone());
        let mut out = Vec::new();
        if call.muted {
            out.push(Effect::Mute { seq, on: true });
        }
        out.extend(camera_off(call));
        for (early_id, signal) in std::mem::take(&mut self.early) {
            if early_id == id {
                out.extend(self.signal(&early_id, signal, now));
            }
        }
        out
    }

    /// Answer the call ringing, with our camera on if it is a video call and
    /// the user chose that.
    pub fn accept(&mut self, seq: u64, camera: bool) -> Vec<Effect> {
        match self.call(seq) {
            Some(call) if call.phase == Phase::Incoming => {
                call.phase = Phase::Connecting;
                call.camera = camera && call.video;
                let mut out = Vec::new();
                if call.camera {
                    out.push(Effect::Camera {
                        seq,
                        on: true,
                        ask: false,
                    });
                }
                out.push(Effect::Answer { seq });
                out.push(Effect::Timer {
                    seq,
                    wait: Wait::Connect,
                });
                out
            }
            _ => Vec::new(),
        }
    }

    pub fn decline(&mut self, seq: u64) -> Vec<Effect> {
        let mut out = Vec::new();
        if let Some(call) = self.call(seq)
            && call.phase == Phase::Incoming
            && let Some(id) = call.id.clone()
        {
            out.push(Effect::Reject { id });
            self.end(End::Declined, Outcome::Declined, &mut out);
        }
        out
    }

    /// The user hangs up, or wasabi is closing.
    pub fn hang_up(&mut self, seq: u64, now: i64) -> Vec<Effect> {
        let Some(call) = self.call(seq) else {
            return Vec::new();
        };
        let outcome = match call.phase {
            Phase::Incoming => return self.decline(seq),
            Phase::Connected => Outcome::Answered(call.seconds(now)),
            Phase::Connecting => Outcome::Failed,
            _ => Outcome::NoAnswer,
        };
        let mut out = vec![Effect::Terminate { seq }];
        self.end(End::Ended, outcome, &mut out);
        out
    }

    /// wasabi is quitting or unlinking. A call still ringing here is left to
    /// ring on our other devices.
    pub fn shut_down(&mut self, now: i64) -> Vec<Effect> {
        match self.active().map(|c| (c.seq, c.phase)) {
            Some((seq, Phase::Incoming)) => {
                let mut out = vec![Effect::Release { seq }];
                self.end(End::Missed, Outcome::Missed, &mut out);
                out
            }
            Some((seq, _)) => self.hang_up(seq, now),
            None => Vec::new(),
        }
    }

    /// The connection to WhatsApp dropped, which takes the call with it. One
    /// that was connected waits to be taken up again.
    pub fn lost(&mut self, now: i64) -> Vec<Effect> {
        let Some(call) = self.active() else {
            // Its sound went a moment before, by the same change of network.
            let stopped = self.stopped.take();
            return match stopped.filter(|(_, at)| now.saturating_sub(*at) <= TOGETHER) {
                Some((call, _)) => self.wait_for_network(call),
                None => Vec::new(),
            };
        };
        if call.phase == Phase::Reconnecting {
            self.back = false;
            return Vec::new();
        }
        let resume = call.resumes().then(|| call.clone());
        let (end, outcome) = match call.phase {
            Phase::Incoming => (End::Missed, Outcome::Missed),
            Phase::Connected => (End::Lost, Outcome::Answered(call.seconds(now))),
            _ => (End::Lost, Outcome::Failed),
        };
        let mut out = vec![Effect::Release { seq: call.seq }];
        self.end(end, outcome, &mut out);
        if let Some(call) = resume {
            out.extend(self.wait_for_network(call));
        }
        out
    }

    /// Show that the call is to go on. It gets a number of its own, so that
    /// nothing still said about the old one reaches it.
    fn wait_for_network(&mut self, call: Call) -> Vec<Effect> {
        let seq = self.begin(
            call.id,
            call.chat,
            Direction::Outgoing,
            // As it was sent: a camera that was off stays off.
            call.camera && !call.sharing,
            call.started,
        );
        self.back = false;
        if let Some(new) = &mut self.current {
            new.phase = Phase::Reconnecting;
            new.muted = call.muted;
            new.group = call.group.map(|_| Group {
                link: true,
                ..Group::default()
            });
            new.link = call.link;
            new.video_on = false;
            new.their_camera = false;
            new.camera = false;
        }
        vec![Effect::Timer {
            seq,
            wait: Wait::Back,
        }]
    }

    /// Connected to WhatsApp again.
    pub fn online(&mut self) -> Vec<Effect> {
        match self.active() {
            Some(call) if call.phase == Phase::Reconnecting => {
                let seq = call.seq;
                self.back = true;
                vec![Effect::Timer {
                    seq,
                    wait: Wait::Again,
                }]
            }
            _ => Vec::new(),
        }
    }

    /// Take up the call that waited: they are rung, or the link followed.
    fn again(&mut self, now: i64) -> Vec<Effect> {
        let Some(old) = self.current.take() else {
            return Vec::new();
        };
        let out = match old.link {
            Some(link) => self.join(link, old.video, now),
            None => self.start(old.chat, old.video, now),
        };
        if let Some(call) = &mut self.current {
            // Said to them once it has an id, by `placed`.
            call.muted = old.muted;
        }
        out
    }

    /// The other side, about the call with WhatsApp's `id`.
    pub fn signal(&mut self, id: &str, signal: Signal, now: i64) -> Vec<Effect> {
        if signal == Signal::Ended {
            // It was they who ended it, not the network.
            self.stopped
                .take_if(|(call, _)| call.id.as_deref() == Some(id));
        }
        let Some(call) = self.current.as_mut().filter(|c| c.active()) else {
            return Vec::new();
        };
        if call.id.as_deref() != Some(id) {
            // It can answer before the library has told us our call's id.
            if call.id.is_none() && self.early.len() < EARLY {
                self.early.push((id.to_owned(), signal));
            }
            return Vec::new();
        }
        let (seq, phase, direction) = (call.seq, call.phase, call.direction);
        let outgoing = direction == Direction::Outgoing;
        // One person of several speaks for themselves: who is there says
        // whether the call is on.
        let group = call.group.is_some();
        let unanswered = matches!(phase, Phase::Calling | Phase::Ringing);
        let mut out = Vec::new();
        match signal {
            Signal::Ringing => {
                if phase == Phase::Calling {
                    call.phase = Phase::Ringing;
                }
            }
            Signal::Accepted => {
                if outgoing && unanswered && !group {
                    call.phase = Phase::Connecting;
                    out.push(Effect::Timer {
                        seq,
                        wait: Wait::Connect,
                    });
                }
            }
            Signal::Declined => {
                if outgoing && phase != Phase::Connected && !group {
                    out.push(Effect::Release { seq });
                    self.end(End::Declined, Outcome::Declined, &mut out);
                }
            }
            Signal::Ended => {
                let (end, outcome) = match phase {
                    Phase::Incoming => (End::Missed, Outcome::Missed),
                    Phase::Connected => (End::Ended, Outcome::Answered(call.seconds(now))),
                    Phase::Connecting => (End::Failed, Outcome::Failed),
                    Phase::Reconnecting => (End::Ended, Outcome::Failed),
                    _ if group => (End::NoAnswer, Outcome::NoAnswer),
                    _ => (End::Declined, Outcome::Declined),
                };
                out.push(Effect::Release { seq });
                self.end(end, outcome, &mut out);
            }
            Signal::AnsweredElsewhere | Signal::DeclinedElsewhere => {
                if !outgoing && phase != Phase::Connected {
                    let (end, outcome) = if signal == Signal::AnsweredElsewhere {
                        (End::Elsewhere, Outcome::Elsewhere)
                    } else {
                        (End::DeclinedElsewhere, Outcome::Declined)
                    };
                    out.push(Effect::Release { seq });
                    self.end(end, outcome, &mut out);
                }
            }
        }
        out
    }

    /// The way for sound is open. In a call with several people we placed,
    /// that is so while it still rings.
    pub fn reachable(&mut self, seq: u64, now: i64) -> Vec<Effect> {
        match self.call(seq) {
            Some(call) if call.group.is_some() && call.phase == Phase::Connecting => {
                self.connected(seq, now)
            }
            _ => Vec::new(),
        }
    }

    /// The user rings someone into the call. A call for two becomes one with
    /// several that way.
    pub fn invite(&mut self, seq: u64, chat: String, name: String) -> Vec<Effect> {
        let Some(call) = self.call(seq).filter(|c| c.phase == Phase::Connected) else {
            return Vec::new();
        };
        let people = call.group.as_ref().map_or(&[][..], |g| &g.people);
        let known = people.iter().find(|p| p.chat == chat);
        if known.is_some_and(|p| p.here) || (call.group.is_none() && call.chat == chat) {
            call.problem = Some("They’re already in the call");
            return Vec::new();
        }
        let again = known.is_some();
        call.problem = None;
        call.invites += 1;
        let number = call.invites;
        call.inviting = Some(Invite {
            chat: chat.clone(),
            name,
            number,
        });
        vec![
            Effect::Invite {
                seq,
                chat,
                again,
                number,
            },
            Effect::Timer {
                seq,
                wait: Wait::Invite(number),
            },
        ]
    }

    /// They couldn't be rung.
    pub fn invite_failed(&mut self, seq: u64, number: u32) {
        if let Some(call) = self.call(seq)
            && call.inviting.take_if(|i| i.number == number).is_some()
        {
            call.problem = Some("They couldn’t be added to the call");
        }
    }

    /// Someone was added to a call for two, by us or by them.
    pub fn becomes_group(&mut self, seq: u64) {
        if let Some(call) = self.call(seq)
            && call.group.is_none()
        {
            call.group = Some(Group::default());
            call.ask = None;
        }
    }

    /// Who is in the call, and who waits to be let in.
    pub fn roster(
        &mut self,
        seq: u64,
        mut people: Vec<Person>,
        knocking: Vec<Knock>,
        now: i64,
    ) -> Vec<Effect> {
        let Some(call) = self.call(seq) else {
            return Vec::new();
        };
        let phase = call.phase;
        let Some(group) = &mut call.group else {
            return Vec::new();
        };
        for person in &mut people {
            person.reaction = group
                .people
                .iter()
                .find(|p| p.id == person.id)
                .and_then(|p| p.reaction.clone());
        }
        let answered = people.iter().any(|p| p.here);
        call.inviting
            .take_if(|i| people.iter().any(|p| p.here && p.chat == i.chat));
        group.people = people;
        group.knocking = knocking;
        if answered && matches!(phase, Phase::Calling | Phase::Ringing) {
            return self.connected(seq, now);
        }
        Vec::new()
    }

    /// Put our hand up or down, in a call with several people.
    pub fn hand(&mut self, seq: u64, on: bool) -> Vec<Effect> {
        match self.call(seq) {
            Some(call)
                if call.group.is_some() && call.phase == Phase::Connected && call.hand != on =>
            {
                call.hand = on;
                vec![Effect::Hand { seq, on }]
            }
            _ => Vec::new(),
        }
    }

    /// The others weren't told of it.
    pub fn hand_failed(&mut self, seq: u64, on: bool) {
        if let Some(call) = self.call(seq)
            && call.hand == on
        {
            call.hand = !on;
            call.problem = Some("Your hand couldn’t be raised or lowered");
        }
    }

    pub fn react(&mut self, seq: u64, emoji: String) -> Vec<Effect> {
        match self.call(seq) {
            Some(call) if call.group.is_some() && call.phase == Phase::Connected => {
                call.reactions += 1;
                let number = call.reactions;
                call.reaction = Some(Reaction {
                    emoji: emoji.clone(),
                    number,
                });
                vec![
                    Effect::React { seq, emoji },
                    Effect::Timer {
                        seq,
                        wait: Wait::Reaction(number),
                    },
                ]
            }
            _ => Vec::new(),
        }
    }

    /// Someone reacted, or (None) took it back.
    pub fn reacted(&mut self, seq: u64, id: &str, emoji: Option<String>) -> Vec<Effect> {
        let Some(call) = self.call(seq) else {
            return Vec::new();
        };
        let person = call
            .group
            .as_mut()
            .and_then(|g| g.people.iter_mut().find(|p| p.id == id));
        let Some(person) = person else {
            return Vec::new();
        };
        let Some(emoji) = emoji else {
            person.reaction = None;
            return Vec::new();
        };
        call.reactions += 1;
        let number = call.reactions;
        person.reaction = Some(Reaction { emoji, number });
        vec![Effect::Timer {
            seq,
            wait: Wait::Reaction(number),
        }]
    }

    /// Sound can pass: the call is on.
    pub fn connected(&mut self, seq: u64, now: i64) -> Vec<Effect> {
        match self.call(seq) {
            Some(call)
                if !matches!(
                    call.phase,
                    Phase::Incoming | Phase::Connected | Phase::Reconnecting
                ) =>
            {
                call.phase = Phase::Connected;
                call.connected = Some(now);
                // A mute or camera off chosen while it rang has to be said
                // again.
                let mute = call.muted.then_some(Effect::Mute { seq, on: true });
                mute.into_iter().chain(camera_off(call)).collect()
            }
            _ => Vec::new(),
        }
    }

    /// The library couldn't set the call up, or its media stopped.
    pub fn broke(&mut self, seq: u64, now: i64) -> Vec<Effect> {
        let Some(call) = self.call(seq) else {
            return Vec::new();
        };
        let (end, outcome) = match call.phase {
            // Nothing of ours runs yet for a call that only rings.
            Phase::Incoming | Phase::Reconnecting => return Vec::new(),
            Phase::Connected => (End::Ended, Outcome::Answered(call.seconds(now))),
            _ => (End::Failed, Outcome::Failed),
        };
        // Most often they hung up; if it was the network, `lost` comes next.
        let stopped = call.resumes().then(|| (call.clone(), now));
        let mut out = vec![Effect::Terminate { seq }];
        self.end(end, outcome, &mut out);
        self.stopped = stopped;
        out
    }

    /// The user's camera button. In a voice call it asks them to switch; when
    /// they have asked, it is the yes.
    pub fn camera(&mut self, seq: u64, on: bool) -> Vec<Effect> {
        let Some(call) = self
            .call(seq)
            .filter(|c| !matches!(c.phase, Phase::Incoming | Phase::Reconnecting))
        else {
            return Vec::new();
        };
        if !on {
            if !call.camera {
                return Vec::new();
            }
            call.problem = None;
            call.ask = None;
            call.video_off();
            return vec![Effect::Camera {
                seq,
                on: false,
                ask: false,
            }];
        }
        self.send_video(seq, false, None)
    }

    /// Show the others our screen, or one window of it, in place of our
    /// camera, or stop. Stopping
    /// leaves the camera off, whatever it was.
    pub fn share(&mut self, seq: u64, on: bool, window: Option<String>) -> Vec<Effect> {
        match self.call(seq) {
            Some(call) if call.sharing != on => {}
            _ => return Vec::new(),
        }
        if on {
            self.send_video(seq, true, window)
        } else {
            self.camera(seq, false)
        }
    }

    /// Send our camera, or our screen, instead of whatever is sent now.
    fn send_video(&mut self, seq: u64, screen: bool, window: Option<String>) -> Vec<Effect> {
        let Some(call) = self.call(seq) else {
            return Vec::new();
        };
        // While they are being asked about one, it isn't swapped for the other.
        if call.ask == Some(Ask::Ours) || (call.camera && call.sharing == screen) {
            return Vec::new();
        }
        if call.ask == Some(Ask::Theirs) {
            call.ask = None;
            call.show_video();
        }
        // There is nothing to ask until the call is on.
        if !call.can_send_video() {
            return Vec::new();
        }
        call.problem = None;
        call.camera = true;
        call.sharing = screen;
        let ask = !call.video_on;
        let mut out = vec![if screen {
            Effect::Screen { seq, ask, window }
        } else {
            Effect::Camera { seq, on: true, ask }
        }];
        if ask {
            call.ask = Some(Ask::Ours);
            call.asks += 1;
            out.push(Effect::Timer {
                seq,
                wait: Wait::Ask(call.asks),
            });
        }
        out
    }

    /// "Not now" to their asking. There is no way to say so: theirs runs out.
    pub fn refuse(&mut self, seq: u64) {
        if let Some(call) = self.call(seq)
            && call.ask == Some(Ask::Theirs)
        {
            call.ask = None;
        }
    }

    /// The other side, about video.
    pub fn peer_video(&mut self, seq: u64, what: PeerVideo) -> Vec<Effect> {
        let Some(call) = self
            .call(seq)
            .filter(|c| !matches!(c.phase, Phase::Incoming | Phase::Reconnecting))
        else {
            return Vec::new();
        };
        let ours = call.ask == Some(Ask::Ours);
        let mut out = Vec::new();
        match what {
            // Both asking at once is a yes to each other.
            PeerVideo::Asks if ours => return self.peer_video(seq, PeerVideo::Accepts),
            PeerVideo::Asks => {
                if !call.video_on && call.ask.is_none() {
                    call.ask = Some(Ask::Theirs);
                    call.asks += 1;
                    out.push(Effect::Timer {
                        seq,
                        wait: Wait::Ask(call.asks),
                    });
                }
            }
            PeerVideo::Accepts => {
                if ours {
                    call.ask = None;
                    call.show_video();
                }
            }
            PeerVideo::On => {
                call.ask = None;
                call.show_video();
            }
            PeerVideo::Off => {
                call.their_camera = false;
                if call.ask == Some(Ask::Theirs) {
                    call.ask = None;
                }
            }
            PeerVideo::Refuses => {
                if ours {
                    out.extend(not_switched(call));
                }
            }
            PeerVideo::Ended => {
                if ours {
                    out.extend(not_switched(call));
                } else if call.camera {
                    call.video_off();
                    out.push(Effect::Camera {
                        seq,
                        on: false,
                        ask: false,
                    });
                }
                call.ask = None;
                call.video_on = false;
                call.their_camera = false;
            }
        }
        out
    }

    /// Our camera can't be used, or (no words) the call let go of it. The call
    /// goes on without our picture.
    pub fn camera_failed(&mut self, seq: u64, why: Option<&'static str>) -> Vec<Effect> {
        let Some(call) = self.call(seq).filter(|c| c.camera) else {
            return Vec::new();
        };
        let why = why.or((call.ask == Some(Ask::Ours)).then_some(NOT_SWITCHED));
        if call.ask == Some(Ask::Ours) {
            call.ask = None;
        }
        call.video_off();
        call.problem = why;
        vec![Effect::Camera {
            seq,
            on: false,
            ask: false,
        }]
    }

    /// Their picture can't be decoded here.
    pub fn picture_failed(&mut self, seq: u64) {
        if let Some(call) = self.call(seq) {
            call.problem = Some("Their video can't be shown");
        }
    }

    pub fn timeout(&mut self, seq: u64, wait: Wait, now: i64) -> Vec<Effect> {
        let back = self.back;
        let Some(call) = self.call(seq) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        match (wait, call.phase) {
            (Wait::Ring, Phase::Calling | Phase::Ringing) => {
                out.push(Effect::Terminate { seq });
                self.end(End::NoAnswer, Outcome::NoAnswer, &mut out);
            }
            (Wait::Ring, Phase::Incoming) => {
                out.push(Effect::Release { seq });
                self.end(End::Missed, Outcome::Missed, &mut out);
            }
            (Wait::Connect, Phase::Connecting) => {
                out.push(Effect::Terminate { seq });
                self.end(End::Failed, Outcome::Failed, &mut out);
            }
            (Wait::Back, Phase::Reconnecting) => {
                self.end(End::Lost, Outcome::Failed, &mut out);
            }
            // Unless it went again.
            (Wait::Again, Phase::Reconnecting) if back => return self.again(now),
            (Wait::Reaction(n), _) => {
                let old = |r: &mut Reaction| r.number == n;
                call.reaction.take_if(old);
                for person in call.group.iter_mut().flat_map(|g| &mut g.people) {
                    person.reaction.take_if(old);
                }
            }
            (Wait::Invite(n), _) if call.inviting.take_if(|i| i.number == n).is_some() => {
                call.problem = Some("They didn’t answer");
            }
            (Wait::Ask(n), _) if n == call.asks => match call.ask {
                Some(Ask::Ours) => out.extend(not_switched(call)),
                _ => call.ask = None,
            },
            _ => {}
        }
        out
    }

    pub fn mute(&mut self, seq: u64, on: bool) -> Vec<Effect> {
        match self.call(seq) {
            Some(call) if call.phase != Phase::Incoming && call.muted != on => {
                call.muted = on;
                // Without an id there is nothing to tell yet: `placed` does.
                match call.id {
                    Some(_) => vec![Effect::Mute { seq, on }],
                    None => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    /// Whether the sound devices can be used.
    pub fn devices(&mut self, seq: u64, microphone: bool, speaker: bool) {
        if let Some(call) = self.call(seq) {
            call.no_microphone = !microphone;
            call.no_speaker = !speaker;
        }
    }
}

/// Whether this chat is a group.
pub fn is_group(chat: &str) -> bool {
    chat.ends_with("@g.us")
}

/// The media and address of a call link, which WhatsApp has written both ways
/// for voice.
pub fn read_link(link: &str) -> Option<(bool, &str)> {
    let link = link.trim();
    let link = link.strip_prefix("https://").unwrap_or(link);
    let path = link.strip_prefix("call.whatsapp.com/")?;
    let path = path.split(['?', '#']).next()?.trim_end_matches('/');
    let (kind, token) = path.split_once('/')?;
    let video = match kind {
        "video" => true,
        "voice" | "audio" => false,
        _ => return None,
    };
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    (!token.is_empty() && token.chars().all(plain)).then_some((video, token))
}

/// The link to give people for a call.
pub fn write_link(video: bool, token: &str) -> String {
    let kind = if video { "video" } else { "voice" };
    format!("https://call.whatsapp.com/{kind}/{token}")
}

/// Our camera is off in a call that shows video: say so to the other side.
fn camera_off(call: &Call) -> Option<Effect> {
    (call.video_on && !call.camera).then_some(Effect::Camera {
        seq: call.seq,
        on: false,
        ask: false,
    })
}

/// Our asking to switch came to nothing.
fn not_switched(call: &mut Call) -> Option<Effect> {
    call.ask = None;
    call.problem = Some(NOT_SWITCHED);
    call.sharing = false;
    std::mem::take(&mut call.camera).then_some(Effect::Camera {
        seq: call.seq,
        on: false,
        ask: false,
    })
}

#[cfg(test)]
mod tests;
