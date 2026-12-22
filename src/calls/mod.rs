//! The one call there can be at a time, and its rules. No UI, no devices and
//! nothing from the library: what happens goes in, what to do comes out, so
//! every order of events can be tested.

pub mod audio;
pub mod camera;
pub mod picture;

/// How long a call may ring, or take to connect, before we give up.
pub const RING_SECS: u64 = 45;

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

/// The current call, or the one just over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// wasabi's own number for it: what the screens and timers name it by.
    pub seq: u64,
    /// WhatsApp's id, unknown while our offer is being made.
    pub id: Option<String>,
    /// The chat it is with.
    pub chat: String,
    pub direction: Direction,
    /// The offer was for a video call.
    pub video: bool,
    pub phase: Phase,
    pub muted: bool,
    /// Unix seconds.
    pub started: i64,
    pub connected: Option<i64>,
    /// The microphone or speaker can't be used just now.
    pub no_microphone: bool,
    pub no_speaker: bool,
}

impl Call {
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
    let video = |body: &str| body.to_lowercase().contains("video");
    let slack = RECORD_SLACK + length(a_body).max(length(b_body));
    video(a_body) == video(b_body) && a_ts.abs_diff(b_ts) <= slack as u64
}

/// Which wait a timer is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Ring,
    Connect,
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
    /// Call [`Calls::timeout`] after [`RING_SECS`].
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
        self.current = None;
        self.early.clear();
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
        self.current = Some(Call {
            seq: self.last_seq,
            id,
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
        call.phase = Phase::Ended(end);
        out.push(Effect::Record(Record {
            chat: call.chat.clone(),
            id: match &call.id {
                Some(id) => format!("{RECORD_ID}{id}"),
                None => format!("{RECORD_ID}{}-{}", call.started, call.seq),
            },
            ts: call.started,
            from_me: call.direction == Direction::Outgoing,
            video: call.video,
            outcome,
        }));
        self.early.clear();
    }

    /// The user rings someone. Nothing happens while a call is under way.
    pub fn start(&mut self, chat: String, video: bool, now: i64) -> Vec<Effect> {
        if self.active().is_some() {
            return Vec::new();
        }
        let seq = self.begin(None, chat.clone(), Direction::Outgoing, video, now);
        vec![
            Effect::Place { seq, chat, video },
            Effect::Timer {
                seq,
                wait: Wait::Ring,
            },
        ]
    }

    /// Someone rings us. A second caller is declined and noted as missed.
    pub fn offer(&mut self, id: String, chat: String, video: bool, now: i64) -> Vec<Effect> {
        // The same offer again.
        if self
            .current
            .as_ref()
            .is_some_and(|c| c.id.as_deref() == Some(id.as_str()))
        {
            return Vec::new();
        }
        if self.active().is_some() {
            return vec![
                Effect::Reject { id: id.clone() },
                Effect::Record(Record {
                    chat,
                    id: format!("{RECORD_ID}{id}"),
                    ts: now,
                    from_me: false,
                    video,
                    outcome: Outcome::Missed,
                }),
            ];
        }
        let seq = self.begin(Some(id), chat, Direction::Incoming, video, now);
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
        for (early_id, signal) in std::mem::take(&mut self.early) {
            if early_id == id {
                out.extend(self.signal(&early_id, signal, now));
            }
        }
        out
    }

    pub fn accept(&mut self, seq: u64) -> Vec<Effect> {
        match self.call(seq) {
            Some(call) if call.phase == Phase::Incoming => {
                call.phase = Phase::Connecting;
                vec![
                    Effect::Answer { seq },
                    Effect::Timer {
                        seq,
                        wait: Wait::Connect,
                    },
                ]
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

    /// The connection to WhatsApp dropped, which takes the call with it.
    pub fn lost(&mut self, now: i64) -> Vec<Effect> {
        let Some(call) = self.active() else {
            return Vec::new();
        };
        let (end, outcome) = match call.phase {
            Phase::Incoming => (End::Missed, Outcome::Missed),
            Phase::Connected => (End::Lost, Outcome::Answered(call.seconds(now))),
            _ => (End::Lost, Outcome::Failed),
        };
        let mut out = vec![Effect::Release { seq: call.seq }];
        self.end(end, outcome, &mut out);
        out
    }

    /// The other side, about the call with WhatsApp's `id`.
    pub fn signal(&mut self, id: &str, signal: Signal, now: i64) -> Vec<Effect> {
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
        let unanswered = matches!(phase, Phase::Calling | Phase::Ringing);
        let mut out = Vec::new();
        match signal {
            Signal::Ringing => {
                if phase == Phase::Calling {
                    call.phase = Phase::Ringing;
                }
            }
            Signal::Accepted => {
                if outgoing && unanswered {
                    call.phase = Phase::Connecting;
                    out.push(Effect::Timer {
                        seq,
                        wait: Wait::Connect,
                    });
                }
            }
            Signal::Declined => {
                if outgoing && phase != Phase::Connected {
                    out.push(Effect::Release { seq });
                    self.end(End::Declined, Outcome::Declined, &mut out);
                }
            }
            Signal::Ended => {
                let (end, outcome) = match phase {
                    Phase::Incoming => (End::Missed, Outcome::Missed),
                    Phase::Connected => (End::Ended, Outcome::Answered(call.seconds(now))),
                    Phase::Connecting => (End::Failed, Outcome::Failed),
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

    /// Sound can pass: the call is on.
    pub fn connected(&mut self, seq: u64, now: i64) -> Vec<Effect> {
        match self.call(seq) {
            Some(call) if !matches!(call.phase, Phase::Incoming | Phase::Connected) => {
                call.phase = Phase::Connected;
                call.connected = Some(now);
                // A mute chosen while it rang has to be said again.
                if call.muted {
                    vec![Effect::Mute { seq, on: true }]
                } else {
                    Vec::new()
                }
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
            Phase::Incoming => return Vec::new(),
            Phase::Connected => (End::Ended, Outcome::Answered(call.seconds(now))),
            _ => (End::Failed, Outcome::Failed),
        };
        let mut out = vec![Effect::Terminate { seq }];
        self.end(end, outcome, &mut out);
        out
    }

    pub fn timeout(&mut self, seq: u64, wait: Wait) -> Vec<Effect> {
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

#[cfg(test)]
mod tests;
