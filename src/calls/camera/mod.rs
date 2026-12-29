//! Our camera, or our screen in its place: frames for the preview, and H.264 access units for the call.
//! Two `ffmpeg` children: one holds the camera and gives raw frames, the other
//! encodes them. A keyframe on demand is a new encoder (its first frame is
//! one), which leaves the camera alone.
//!
//! How a camera is listed and asked for differs by system: one module each.
//!
//! The camera is opened by [`Capture::start`] and nothing else, and dropping
//! the [`Capture`] has released it by the time it returns. Nothing of the
//! picture is ever logged.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use wacore::voip::h264::{au_has_idr, nal_unit_type, split_annexb};
use whatsapp_rust::async_channel;
use whatsapp_rust::voip::{TimedVideoFrame, VideoSource};

use super::picture::{Frame, Latest, Proc, lock, start_child};

// The other systems' are built for the tests too: what they read of a list of
// cameras is checked everywhere.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod avfoundation;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod dshow;
#[cfg(not(any(windows, target_os = "macos")))]
mod linux;
#[cfg(any(windows, target_os = "macos", test))]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
mod listing;

#[cfg(target_os = "macos")]
use avfoundation as system;
#[cfg(windows)]
use dshow as system;
#[cfg(not(any(windows, target_os = "macos")))]
use linux as system;

/// What is sent: well within what WhatsApp takes (1280x720 at 20 fps).
pub const WIDTH: u32 = 640;
pub const HEIGHT: u32 = 360;
pub const FPS: u32 = 20;

/// The size and rate of what is sent, and how a source is made to fit it.
#[derive(Clone, Copy, Debug)]
struct Shape {
    width: u32,
    height: u32,
    bitrate: &'static str,
    /// Half a second of it, so that no picture is late.
    buffer: &'static str,
    /// Bars where the sides don't match, instead of cutting them off.
    whole: bool,
}

const CAMERA: Shape = Shape {
    width: WIDTH,
    height: HEIGHT,
    bitrate: "600k",
    buffer: "300k",
    whole: false,
};

/// As large as is taken, so that text can be read, and none of it cut off.
const SCREEN: Shape = Shape {
    width: 1280,
    height: 720,
    bitrate: "1500k",
    buffer: "750k",
    whole: true,
};

impl Shape {
    fn bytes(self) -> usize {
        (self.width * self.height * 4) as usize
    }

    fn filter(self) -> String {
        let (w, h) = (self.width, self.height);
        if self.whole {
            format!(
                "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2"
            )
        } else {
            format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}")
        }
    }
}

/// A keyframe this often even if nobody asks, in frames.
const KEYFRAME_EVERY: &str = "40";
/// Access units waiting for the call to take them.
const UNITS: usize = 2;
/// The encoder isn't restarted for a keyframe more often than this.
const RESTART_EVERY: Duration = Duration::from_millis(500);
/// As much of what a camera's `ffmpeg` says as is kept, to see why it failed.
const SAID: u64 = 16 * 1024;
/// As long as `ffmpeg` may take to answer a question or try an encoder.
const ANSWER: Duration = Duration::from_secs(15);
/// An encoder fed pictures that gives nothing for this long is stuck.
const STUCK: Duration = Duration::from_secs(5);
const MAX_TAG: usize = 4 * 1024 * 1024;

const NO_CAMERA: &str = "No camera found";
const NO_FFMPEG: &str = "Sending video needs ffmpeg with camera support and an H.264 encoder";
const NOT_OPENED: &str = "The camera couldn’t be opened";
const STOPPED: &str = "The camera stopped";
const NO_SCREEN_FFMPEG: &str =
    "Sharing the screen needs ffmpeg with screen capture and an H.264 encoder";
const SCREEN_STOPPED: &str = "Screen sharing stopped";
const NOT_ENCODED: &str = "Video couldn’t be encoded";

#[derive(Clone, Debug)]
pub struct Camera {
    pub name: String,
    /// What opens it.
    pub path: PathBuf,
}

/// The cameras plugged in: none is opened. Where finding out means running a
/// program, this is the last answer, looked up again in the background.
pub fn cameras() -> Vec<Camera> {
    system::cameras()
}

/// A window that can be shared by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    /// The system's number for it.
    pub id: String,
    pub title: String,
}

/// The windows open now, or none where one can't be captured by itself. It
/// runs a program, so not on the thread that draws.
pub fn windows() -> Vec<Window> {
    system::windows()
}

/// The camera by this name, or whichever works if it isn't there.
pub fn choice(name: &str) -> Choice {
    system::choice(name)
}

/// Which camera to open.
pub enum Choice {
    /// The first that works.
    Default,
    Device(PathBuf),
    /// One window, by the number [`windows`] gave it, or the whole screen.
    Screen(Option<String>),
    /// A test picture in place of a camera.
    #[allow(dead_code)]
    Test,
}

pub enum Event {
    /// What the camera sees, not mirrored.
    Preview(Frame),
    /// No more picture will be sent. `None` if the call let go of it.
    Stopped(Option<&'static str>),
}

/// The access units, as the library takes them.
pub struct Source(async_channel::Receiver<TimedVideoFrame>);

impl Source {
    /// A source that never sends: what a video call is given when our camera
    /// is off, so theirs still arrives.
    pub fn silent() -> Source {
        Source(async_channel::bounded(1).1)
    }
}

impl VideoSource for Source {
    fn frames(&self) -> async_channel::Receiver<Vec<u8>> {
        // Unused: the timed frames are.
        async_channel::bounded(1).1
    }

    fn timed_frames(&self) -> Option<async_channel::Receiver<TimedVideoFrame>> {
        Some(self.0.clone())
    }

    fn rtp_timestamp_stride(&self) -> u32 {
        90_000 / FPS
    }
}

struct Shared {
    shape: Shape,
    camera: Proc,
    encoder: Proc,
    raw: Latest<Vec<u8>>,
    units: async_channel::Sender<TimedVideoFrame>,
    keyframe: AtomicBool,
    closed: AtomicBool,
    /// Which encoder is current; an older one's output is stale.
    epoch: AtomicU64,
    /// A unit was lost, so those that build on it are no use.
    broken: AtomicBool,
    /// Encoders that stopped since one last gave a unit.
    failures: AtomicU32,
    started: Instant,
    /// When the encoder was started or last gave a unit.
    heard: Mutex<Instant>,
    on_event: Box<dyn Fn(Event) + Send + Sync>,
}

impl Shared {
    fn close(&self) {
        self.closed.store(true, Relaxed);
        self.camera.stop();
        self.encoder.stop();
        self.raw.close();
        self.units.close();
    }

    /// Close and say why, unless already closed.
    fn give_up(&self, why: Option<&'static str>) {
        if !self.closed.swap(true, Relaxed) {
            self.close();
            (self.on_event)(Event::Stopped(why));
        }
    }

    /// End an encoder that takes pictures and gives nothing: writing to it
    /// would wait with it. Another is started, or after a few, none.
    fn unstick(&self) {
        let mut heard = lock(&self.heard);
        if heard.elapsed() >= STUCK {
            *heard = Instant::now();
            drop(heard);
            if !self.closed.load(Relaxed) {
                log::warn!("call camera: the encoder gives nothing");
                self.encoder.kill();
            }
        }
    }

    fn deliver(&self, data: Vec<u8>) {
        *lock(&self.heard) = Instant::now();
        self.failures.store(0, Relaxed);
        if self.broken.load(Relaxed) && !au_has_idr(&data) {
            return;
        }
        let unit = TimedVideoFrame::builder()
            .data(data)
            .timestamp((self.started.elapsed().as_micros() * 9 / 100) as u32)
            .captured_at(wacore::time::Instant::now())
            .build();
        match self.units.try_send(unit) {
            Ok(()) => self.broken.store(false, Relaxed),
            // Start over from a keyframe; once is enough while it stays full.
            Err(async_channel::TrySendError::Full(_)) => {
                if !self.broken.swap(true, Relaxed) {
                    self.keyframe.store(true, Relaxed);
                }
            }
            // The call let go of the source: the camera goes too.
            Err(async_channel::TrySendError::Closed(_)) => self.give_up(None),
        }
    }
}

/// A camera that is on. Dropping it turns it off.
pub struct Capture {
    shared: Arc<Shared>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shared.close();
    }
}

impl Capture {
    /// Open the camera and start encoding. Returns at once: opening takes a
    /// moment (`ffmpeg` is asked what it can do, and a first frame waited
    /// for), and a failure comes as [`Event::Stopped`] with words to show.
    /// Dropping the [`Capture`] turns the camera off even while it opens.
    /// `on_event` is called from other threads.
    pub fn start(
        choice: Choice,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> (Capture, Source) {
        let (units, taken) = async_channel::bounded(UNITS);
        let shape = match choice {
            Choice::Screen(_) => SCREEN,
            _ => CAMERA,
        };
        let shared = Arc::new(Shared {
            shape,
            camera: Proc::default(),
            encoder: Proc::default(),
            raw: Latest::default(),
            units,
            keyframe: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            broken: AtomicBool::new(false),
            failures: AtomicU32::new(0),
            started: Instant::now(),
            heard: Mutex::new(Instant::now()),
            on_event: Box::new(on_event),
        });
        let opening = shared.clone();
        thread::spawn(move || match ready(&opening, choice) {
            Ok((program, encoder)) => encode(&opening, &program, encoder),
            Err(why) => opening.give_up(Some(why)),
        });
        (Capture { shared }, Source(taken))
    }

    /// The other side asked for a keyframe.
    pub fn keyframe(&self) {
        self.shared.keyframe.store(true, Relaxed);
    }
}

/// No console window for a child of a program that has none.
#[cfg(windows)]
fn quiet(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(rune::process::CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn quiet(_: &mut Command) {}

/// Open the camera and find what encodes for it.
fn ready(shared: &Arc<Shared>, choice: Choice) -> Result<(OsString, Encoder), &'static str> {
    let wanted = match choice {
        Choice::Default => None,
        Choice::Device(path) => Some(path),
        Choice::Screen(window) => {
            let input = system::screen(window.as_deref())?;
            let (program, encoder) = tools(Some(system::SCREEN_DEVICE)).ok_or(NO_SCREEN_FFMPEG)?;
            return match open(shared, &program, &input) {
                Ok(()) => Ok((program, encoder)),
                Err(failure) => {
                    log::warn!("call screen: {}", failure.said.trim());
                    Err(system::SCREEN_NOT_OPENED)
                }
            };
        }
        Choice::Test => {
            let (program, encoder) = tools(None).ok_or(NO_FFMPEG)?;
            return match open(shared, &program, &test_input()) {
                Ok(()) => Ok((program, encoder)),
                Err(_) => Err(NOT_OPENED),
            };
        }
    };
    let cameras = system::found(wanted).ok_or(NO_FFMPEG)?;
    if cameras.is_empty() {
        return Err(NO_CAMERA);
    }
    let (program, encoder) = tools(Some(system::DEVICE)).ok_or(NO_FFMPEG)?;
    let mut why = NOT_OPENED;
    for camera in cameras {
        let mut inputs = VecDeque::from(system::inputs(&camera));
        let mut again = true;
        while let Some(input) = inputs.pop_front() {
            // Turned off meanwhile: nothing more may be opened.
            if shared.closed.load(Relaxed) {
                return Err(why);
            }
            let Err(failure) = open(shared, &program, &input) else {
                return Ok((program, encoder));
            };
            let silent = if failure.timed_out {
                "no picture in time "
            } else {
                ""
            };
            log::warn!("call camera: {silent}{}", failure.said.trim());
            why = system::failed(&failure.said, failure.timed_out);
            // It never answered: asking another way would only wait again.
            if failure.timed_out {
                if system::NEXT_AFTER_SILENCE {
                    break;
                }
                return Err(why);
            }
            if again && let Some(other) = system::other_input(&camera, &failure.said) {
                inputs.push_front(other);
                again = false;
            }
        }
    }
    Err(why)
}

/// A test picture, at the rate a camera gives.
fn test_input() -> Vec<OsString> {
    ["-re", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30"]
        .map(OsString::from)
        .into()
}

fn camera_args(shape: Shape, input: &[OsString]) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-fflags",
        "nobuffer",
    ]
    .map(OsString::from)
    .into();
    args.extend_from_slice(input);
    let filter = shape.filter();
    args.extend(
        [
            "-an",
            "-vf",
            &filter,
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgba",
            // More than one thread holds a frame back.
            "-threads",
            "1",
            "-f",
            "rawvideo",
            "-flush_packets",
            "1",
            "pipe:1",
        ]
        .map(OsString::from),
    );
    args
}

/// Why a camera gave no picture.
struct Failure {
    said: String,
    timed_out: bool,
}

/// Start the camera and wait for its first frame.
fn open(shared: &Arc<Shared>, program: &OsStr, input: &[OsString]) -> Result<(), Failure> {
    let mut command = Command::new(program);
    command.args(camera_args(shared.shape, input));
    quiet(&mut command);
    let (_, mut output, errors) = shared.camera.spawn(command, false).map_err(|e| Failure {
        said: format!("{e:#}"),
        timed_out: false,
    })?;
    let said = Arc::new(Mutex::new(Vec::new()));
    let kept = said.clone();
    let (heard, all_said) = mpsc::sync_channel::<()>(1);
    thread::spawn(move || {
        let mut errors = errors;
        let mut start = (&mut errors).take(SAID);
        let mut piece = [0; 1024];
        while let Ok(n @ 1..) = start.read(&mut piece) {
            lock(&kept).extend_from_slice(&piece[..n]);
        }
        let _ = heard.send(());
        // The rest is drained, so it can't block.
        io::copy(&mut errors, &mut io::sink())
    });
    let (first, opened) = mpsc::sync_channel(1);
    let camera = shared.clone();
    let shape = shared.shape;
    let abandoned = Arc::new(AtomicBool::new(false));
    let given_up = abandoned.clone();
    thread::spawn(move || {
        // When the next frame to use is due: cameras give more than we send.
        let mut due = Instant::now();
        let mut open = false;
        loop {
            let mut rgba = vec![0; shape.bytes()];
            // Killing what was started isn't always enough: a launcher (as
            // Chocolatey's on Windows) leaves the real `ffmpeg` running until
            // its pipe closes, and so the camera on.
            if output.read_exact(&mut rgba).is_err()
                || camera.closed.load(Relaxed)
                || given_up.load(Relaxed)
            {
                break;
            }
            if !std::mem::replace(&mut open, true) {
                let _ = first.send(());
            }
            let now = Instant::now();
            let step = Duration::from_secs(1) / FPS;
            if now + step / 4 < due {
                continue;
            }
            due = (due + step).max(now);
            // A picture of the screen on the screen helps nobody.
            if !shape.whole {
                (camera.on_event)(Event::Preview(Frame {
                    width: shape.width,
                    height: shape.height,
                    rgba: rgba.clone(),
                }));
            }
            camera.raw.put(rgba);
            camera.unstick();
        }
        if open {
            camera.give_up(Some(if shape.whole { SCREEN_STOPPED } else { STOPPED }));
        }
    });
    let Err(e) = opened.recv_timeout(system::OPENING) else {
        return Ok(());
    };
    abandoned.store(true, Relaxed);
    shared.camera.kill();
    // Not waited for without end, for the same reason.
    let _ = all_said.recv_timeout(Duration::from_millis(500));
    let said = String::from_utf8_lossy(&lock(&said)).into_owned();
    Err(Failure {
        said,
        timed_out: e == mpsc::RecvTimeoutError::Timeout,
    })
}

/// Which of these are tried, and in what order, is each system's.
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(dead_code)]
enum Encoder {
    X264,
    OpenH264,
    Nvenc,
    Vaapi,
    Qsv,
    Amf,
    MediaFoundation,
    VideoToolbox,
}

const RENDER_DEVICE: &str = "/dev/dri/renderD128";

impl Encoder {
    fn name(self) -> &'static str {
        match self {
            Encoder::X264 => "libx264",
            Encoder::OpenH264 => "libopenh264",
            Encoder::Nvenc => "h264_nvenc",
            Encoder::Vaapi => "h264_vaapi",
            Encoder::Qsv => "h264_qsv",
            Encoder::Amf => "h264_amf",
            Encoder::MediaFoundation => "h264_mf",
            Encoder::VideoToolbox => "h264_videotoolbox",
        }
    }

    /// Options ahead of the input.
    fn device(self) -> &'static [&'static str] {
        match self {
            Encoder::Vaapi => &["-vaapi_device", RENDER_DEVICE],
            _ => &[],
        }
    }

    fn args(self, shape: Shape) -> Vec<&'static str> {
        let own: &[&str] = match self {
            Encoder::X264 => &[
                "-vf",
                "format=yuv420p",
                "-preset",
                "veryfast",
                "-tune",
                "zerolatency",
                "-profile:v",
                "baseline",
                "-level:v",
                "3.1",
                "-threads",
                "2",
            ],
            Encoder::OpenH264 => &[
                "-vf",
                "format=yuv420p",
                "-profile:v",
                "constrained_baseline",
                "-rc_mode",
                "bitrate",
                "-allow_skip_frames",
                "1",
            ],
            Encoder::Nvenc => &[
                "-vf",
                "format=yuv420p",
                "-preset",
                "p1",
                "-tune",
                "ull",
                "-zerolatency",
                "1",
                "-delay",
                "0",
                "-rc",
                "cbr",
                "-profile:v",
                "baseline",
            ],
            Encoder::Vaapi => &[
                "-vf",
                "format=nv12,hwupload",
                "-profile:v",
                "constrained_baseline",
                "-async_depth",
                "1",
            ],
            Encoder::Qsv => &[
                "-vf",
                "format=nv12",
                "-preset",
                "veryfast",
                "-profile:v",
                "baseline",
                "-async_depth",
                "1",
            ],
            Encoder::Amf => &[
                "-vf",
                "format=nv12",
                "-usage",
                "ultralowlatency",
                "-rc",
                "cbr",
                "-profile:v",
                "constrained_baseline",
            ],
            // Its profile is Baseline unless another is asked for.
            Encoder::MediaFoundation => &[
                "-vf",
                "format=nv12",
                "-rate_control",
                "cbr",
                "-flags",
                "+low_delay",
            ],
            // `allow_sw`: virtual machines and some old Macs have no other.
            Encoder::VideoToolbox => &[
                "-vf",
                "format=nv12",
                "-profile:v",
                "constrained_baseline",
                "-realtime",
                "1",
                "-allow_sw",
                "1",
            ],
        };
        let mut args = vec!["-c:v", self.name()];
        args.extend(own);
        args.extend(["-b:v", shape.bitrate]);
        // VideoToolbox takes a limit as a promise it can't always make.
        if self != Encoder::VideoToolbox {
            args.extend(["-maxrate", shape.bitrate, "-bufsize", shape.buffer]);
        }
        args.extend(["-g", KEYFRAME_EVERY, "-bf", "0"]);
        args
    }

    /// Whether it really encodes here: being built in says nothing about the
    /// hardware. It is run as for a call, on a few black pictures.
    fn works(self, program: &OsStr) -> bool {
        let mut keyframe = false;
        read_flv(&self.try_out(program, 3)[..], |au| {
            keyframe |= au_has_idr(&au)
        });
        keyframe
    }

    /// The FLV it makes of `frames` black pictures; empty if it can't.
    fn try_out(self, program: &OsStr, frames: usize) -> Vec<u8> {
        let mut command = Command::new(program);
        command.args(encoder_args(CAMERA, self));
        run(command, frames, ANSWER)
            .filter(|ran| ran.succeeded)
            .map_or_else(Vec::new, |ran| ran.out)
    }
}

/// What a child that ran to its end wrote.
struct Ran {
    succeeded: bool,
    out: Vec<u8>,
    /// Read only where the cameras are listed by asking.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    said: Vec<u8>,
}

/// Run a child to its end, feeding it `pictures` black ones; `None` if it
/// can't be started or hasn't ended within `limit`, when it is killed.
fn run(mut command: Command, pictures: usize, limit: Duration) -> Option<Ran> {
    let deadline = Instant::now() + limit;
    command
        .stdin(if pictures > 0 {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    quiet(&mut command);
    let mut child = start_child(&mut command).ok()?;
    if let Some(mut input) = child.stdin.take() {
        thread::spawn(move || {
            let picture = vec![0; CAMERA.bytes()];
            for _ in 0..pictures {
                if input.write_all(&picture).is_err() {
                    break;
                }
            }
        });
    }
    let out = all_of(child.stdout.take()?);
    let said = all_of(child.stderr.take()?);
    let left = || deadline.saturating_duration_since(Instant::now());
    let read = out
        .recv_timeout(left())
        .and_then(|out| Ok((out, said.recv_timeout(left())?)));
    let mut status = None;
    while read.is_ok() && status.is_none() && !left().is_zero() {
        status = child.try_wait().ok()?;
        if status.is_none() {
            thread::sleep(Duration::from_millis(2));
        }
    }
    let (Ok((out, said)), Some(status)) = (read, status) else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    Some(Ran {
        succeeded: status.success(),
        out,
        said,
    })
}

/// Everything a pipe gives, once it ends.
fn all_of(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (send, all) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        let _ = send.send(bytes);
    });
    all
}

/// Whether `ffmpeg -<list>` names `word`.
fn lists(program: &OsStr, list: &str, word: &str) -> bool {
    let mut command = Command::new(program);
    command.args(["-hide_banner", list]);
    run(command, 0, ANSWER).is_some_and(|ran| String::from_utf8_lossy(&ran.out).contains(word))
}

/// The `ffmpeg`s to try: ours, then the system's.
fn programs() -> [OsString; 2] {
    let ours = crate::ffmpeg::command("ffmpeg").get_program().to_owned();
    [ours, "ffmpeg".into()]
}

/// An `ffmpeg` that can do this: on Linux ours only decodes, so the system's
/// is tried after it.
fn tools(device: Option<&str>) -> Option<(OsString, Encoder)> {
    programs().into_iter().find_map(|program| {
        if device.is_some_and(|device| !lists(&program, "-devices", device)) {
            return None;
        }
        let encoder = system::ENCODERS
            .iter()
            .copied()
            .find(|e| lists(&program, "-encoders", e.name()) && e.works(&program))?;
        Some((program, encoder))
    })
}

fn encoder_args(shape: Shape, encoder: Encoder) -> Vec<String> {
    let mut args = vec!["-hide_banner", "-loglevel", "error", "-nostdin"];
    args.extend(encoder.device());
    let size = format!("{}x{}", shape.width, shape.height);
    let rate = FPS.to_string();
    args.extend([
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-fflags",
        "nobuffer",
        "-f",
        "rawvideo",
        "-pixel_format",
        "rgba",
        "-video_size",
        &size,
        "-framerate",
        &rate,
        "-i",
        "pipe:0",
    ]);
    args.extend(encoder.args(shape));
    // FLV says how long each picture is, so none waits for the next to be
    // known whole, as a bare H.264 stream would make it.
    args.extend([
        "-fps_mode",
        "passthrough",
        "-f",
        "flv",
        "-flvflags",
        "no_duration_filesize",
        "-flush_packets",
        "1",
        "pipe:1",
    ]);
    args.into_iter().map(String::from).collect()
}

/// Feed the encoder the newest frame, starting one when there is none or a
/// keyframe is wanted.
fn encode(shared: &Arc<Shared>, program: &OsStr, encoder: Encoder) {
    let mut input: Option<ChildStdin> = None;
    let mut started: Option<Instant> = None;
    while let Some(frame) = shared.raw.take() {
        let due = started.is_none_or(|at| at.elapsed() >= RESTART_EVERY);
        if due && shared.keyframe.swap(false, Relaxed) {
            input = None;
        }
        if input.is_none() {
            started = Some(Instant::now());
            input = spawn_encoder(shared, program, encoder)
                .inspect_err(|e| log::warn!("call camera: {e:#}"))
                .ok();
        }
        let written = input.as_mut().map(|input| input.write_all(&frame));
        if !matches!(written, Some(Ok(()))) {
            input = None;
            if shared.failures.fetch_add(1, Relaxed) >= 5 {
                return shared.give_up(Some(NOT_ENCODED));
            }
            thread::sleep(RESTART_EVERY);
        }
    }
}

fn spawn_encoder(shared: &Arc<Shared>, program: &OsStr, encoder: Encoder) -> Result<ChildStdin> {
    let epoch = shared.epoch.fetch_add(1, Relaxed) + 1;
    let mut command = Command::new(program);
    command.args(encoder_args(shared.shape, encoder));
    quiet(&mut command);
    let (input, output, mut errors) = shared.encoder.spawn(command, true)?;
    *lock(&shared.heard) = Instant::now();
    thread::spawn(move || io::copy(&mut errors, &mut io::sink()));
    let units = shared.clone();
    thread::spawn(move || {
        read_flv(io::BufReader::new(output), |unit| {
            if units.epoch.load(Relaxed) == epoch {
                units.deliver(unit);
            }
        })
    });
    input.context("No input")
}

/// Take the access units out of an FLV stream, each in Annex-B form with the
/// parameter sets ahead of every keyframe. Ends at the end of the stream or at
/// anything it doesn't understand.
pub(super) fn read_flv(mut from: impl Read, mut unit: impl FnMut(Vec<u8>)) -> Option<()> {
    let mut header = [0; 13];
    from.read_exact(&mut header).ok()?;
    if &header[..3] != b"FLV" {
        return None;
    }
    let mut sets = Vec::new();
    let mut length = 4;
    loop {
        let mut tag = [0; 11];
        from.read_exact(&mut tag).ok()?;
        let size = u32::from_be_bytes([0, tag[1], tag[2], tag[3]]) as usize;
        if size > MAX_TAG {
            return None;
        }
        // The data and the size that repeats after it.
        let mut body = vec![0; size + 4];
        from.read_exact(&mut body).ok()?;
        body.truncate(size);
        // Video, in H.264.
        if tag[0] != 9 || body.len() < 5 || body[0] & 0x0f != 7 {
            continue;
        }
        match body[1] {
            0 => {
                // An encoder that doesn't say its parameter sets at the start
                // leaves this empty, and another follows.
                if let Some(record) = parameter_sets(&body[5..]) {
                    (sets, length) = record;
                }
            }
            1 => {
                // With no record yet, the muxer passes such an encoder's
                // units on as they are, start codes and all.
                let au = if sets.is_empty() && starts_a_unit(&body[5..]) {
                    Some(four_byte_codes(&body[5..]))
                } else {
                    annex_b(&body[5..], length, &sets)
                };
                if let Some(au) = au {
                    unit(au);
                }
            }
            _ => {}
        }
    }
}

fn starts_a_unit(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

fn four_byte_codes(data: &[u8]) -> Vec<u8> {
    split_annexb(data)
        .flat_map(|nal| [&[0, 0, 0, 1], nal].concat())
        .collect()
}

/// The parameter sets (in Annex-B form) and the size of a length field, from
/// an AVC configuration record.
fn parameter_sets(record: &[u8]) -> Option<(Vec<u8>, usize)> {
    let length = usize::from(*record.get(4)? & 3) + 1;
    let mut sets = Vec::new();
    let mut at = 5;
    for mask in [0x1f, 0xff] {
        let count = record.get(at)? & mask;
        at += 1;
        for _ in 0..count {
            let size = usize::from(u16::from_be_bytes([*record.get(at)?, *record.get(at + 1)?]));
            sets.extend_from_slice(&[0, 0, 0, 1]);
            sets.extend_from_slice(record.get(at + 2..at + 2 + size)?);
            at += 2 + size;
        }
    }
    Some((sets, length))
}

/// Length-prefixed NAL units as an Annex-B access unit.
fn annex_b(mut units: &[u8], length: usize, sets: &[u8]) -> Option<Vec<u8>> {
    let mut au = Vec::with_capacity(units.len() + sets.len());
    while !units.is_empty() {
        let size = units
            .get(..length)?
            .iter()
            .fold(0, |n, &b| n << 8 | usize::from(b));
        let nal = units.get(length..length.checked_add(size)?)?;
        units = &units[length + size..];
        au.extend_from_slice(&[0, 0, 0, 1]);
        au.extend_from_slice(nal);
    }
    let types = || split_annexb(&au).map(nal_unit_type);
    if types().any(|t| t == 5) && !types().any(|t| t == 7) {
        au.splice(..0, sets.iter().copied());
    }
    (!au.is_empty()).then_some(au)
}

#[cfg(test)]
mod tests;
