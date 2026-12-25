//! Our camera: frames from V4L2 for the preview, and H.264 access units for
//! the call. Two `ffmpeg` children: one holds the camera and gives raw frames,
//! the other encodes them. A keyframe on demand is a new encoder (its first
//! frame is one), which leaves the camera alone.
//!
//! The camera is opened by [`Capture::start`] and nothing else, and dropping
//! the [`Capture`] has released it by the time it returns. Nothing of the
//! picture is ever logged.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use wacore::voip::h264::{au_has_idr, nal_unit_type, split_annexb};
use whatsapp_rust::async_channel;
use whatsapp_rust::voip::{TimedVideoFrame, VideoSource};

use super::picture::{Frame, Latest, Proc};

/// What is sent: well within what WhatsApp takes (1280x720 at 20 fps).
pub const WIDTH: u32 = 640;
pub const HEIGHT: u32 = 360;
pub const FPS: u32 = 20;
const BITRATE: &str = "600k";
/// A keyframe this often even if nobody asks, in frames.
const KEYFRAME_EVERY: &str = "40";
/// Access units waiting for the call to take them.
const UNITS: usize = 2;
/// The encoder isn't restarted for a keyframe more often than this.
const RESTART_EVERY: Duration = Duration::from_millis(500);
/// How long a camera may take to give its first frame.
const OPENING: Duration = Duration::from_secs(4);
const MAX_TAG: usize = 4 * 1024 * 1024;

const NO_CAMERA: &str = "No camera found";
const NO_FFMPEG: &str = "Sending video needs ffmpeg with camera support and an H.264 encoder";
const NOT_OPENED: &str = "The camera couldn’t be opened";
const STOPPED: &str = "The camera stopped";
const NOT_ENCODED: &str = "Video couldn’t be encoded";

pub struct Camera {
    pub name: String,
    pub path: PathBuf,
}

/// The cameras plugged in. Looks only at what the system says about them:
/// none is opened.
pub fn cameras() -> Vec<Camera> {
    cameras_in(Path::new("/sys/class/video4linux"), Path::new("/dev"))
}

fn cameras_in(system: &Path, devices: &Path) -> Vec<Camera> {
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    let mut found: Vec<(u32, Camera)> = std::fs::read_dir(system)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            let number = file.strip_prefix("video")?.parse().ok()?;
            // A camera's further nodes carry only data about its pictures.
            if read(entry.path().join("index")).trim() != "0" {
                return None;
            }
            let path = devices.join(&file);
            path.exists().then(|| {
                let name = read(entry.path().join("name")).trim().to_owned();
                (number, Camera { name, path })
            })
        })
        .collect();
    found.sort_by_key(|(number, _)| *number);
    found.into_iter().map(|(_, camera)| camera).collect()
}

/// The camera by this name, or whichever works if it isn't there.
pub fn choice(name: &str) -> Choice {
    cameras()
        .into_iter()
        .find(|c| c.name == name)
        .map_or(Choice::Default, |c| Choice::Device(c.path))
}

/// Which camera to open.
pub enum Choice {
    /// The first that works.
    Default,
    Device(PathBuf),
    /// A test picture in place of a camera.
    #[cfg_attr(not(test), allow(dead_code))]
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

    fn deliver(&self, data: Vec<u8>) {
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
        let shared = Arc::new(Shared {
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

/// Open the camera and find what encodes for it.
fn ready(shared: &Arc<Shared>, choice: Choice) -> Result<(OsString, Encoder), &'static str> {
    let inputs: Vec<Option<PathBuf>> = match choice {
        Choice::Default => cameras().into_iter().map(|c| Some(c.path)).collect(),
        Choice::Device(path) => vec![Some(path)],
        Choice::Test => vec![None],
    };
    let real = inputs.first().ok_or(NO_CAMERA)?.is_some();
    let (program, encoder) = tools(real).ok_or(NO_FFMPEG)?;
    for input in inputs {
        match open(shared, &program, input.as_deref()) {
            Ok(()) => return Ok((program, encoder)),
            // Turned off meanwhile: no other camera may be opened.
            Err(_) if shared.closed.load(Relaxed) => break,
            Err(e) => {
                log::warn!("call camera: {e:#}");
                shared.camera.kill();
            }
        }
    }
    Err(NOT_OPENED)
}

fn camera_args(input: Option<&Path>) -> Vec<OsString> {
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
    match input {
        // A size every camera has; it gives the nearest it can.
        Some(path) => {
            args.extend(
                [
                    "-f",
                    "v4l2",
                    "-framerate",
                    "30",
                    "-video_size",
                    "640x480",
                    "-i",
                ]
                .map(OsString::from),
            );
            args.push(path.into());
        }
        None => args.extend(
            ["-re", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30"].map(OsString::from),
        ),
    }
    let filter = format!(
        "scale={WIDTH}:{HEIGHT}:force_original_aspect_ratio=increase,crop={WIDTH}:{HEIGHT}"
    );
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

/// Start the camera and wait for its first frame.
fn open(shared: &Arc<Shared>, program: &OsStr, input: Option<&Path>) -> Result<()> {
    let mut command = Command::new(program);
    command.args(camera_args(input));
    let (_, mut output, mut errors) = shared.camera.spawn(command, false)?;
    thread::spawn(move || io::copy(&mut errors, &mut io::sink()));
    let (first, opened) = mpsc::sync_channel(1);
    let camera = shared.clone();
    thread::spawn(move || {
        // When the next frame to use is due: cameras give more than we send.
        let mut due = Instant::now();
        let mut open = false;
        loop {
            let mut rgba = vec![0; (WIDTH * HEIGHT * 4) as usize];
            if output.read_exact(&mut rgba).is_err() {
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
            (camera.on_event)(Event::Preview(Frame {
                width: WIDTH,
                height: HEIGHT,
                rgba: rgba.clone(),
            }));
            camera.raw.put(rgba);
        }
        if open {
            camera.give_up(Some(STOPPED));
        }
    });
    opened.recv_timeout(OPENING).context(NOT_OPENED)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Encoder {
    X264,
    OpenH264,
    Nvenc,
    Vaapi,
}

/// Least delay first.
const ENCODERS: [Encoder; 4] = [
    Encoder::X264,
    Encoder::OpenH264,
    Encoder::Nvenc,
    Encoder::Vaapi,
];
const RENDER_DEVICE: &str = "/dev/dri/renderD128";

impl Encoder {
    fn name(self) -> &'static str {
        match self {
            Encoder::X264 => "libx264",
            Encoder::OpenH264 => "libopenh264",
            Encoder::Nvenc => "h264_nvenc",
            Encoder::Vaapi => "h264_vaapi",
        }
    }

    /// Options ahead of the input.
    fn device(self) -> &'static [&'static str] {
        match self {
            Encoder::Vaapi => &["-vaapi_device", RENDER_DEVICE],
            _ => &[],
        }
    }

    fn args(self) -> Vec<&'static str> {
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
        };
        let mut args = vec!["-c:v", self.name()];
        args.extend(own);
        args.extend([
            "-b:v",
            BITRATE,
            "-maxrate",
            BITRATE,
            "-bufsize",
            "300k",
            "-g",
            KEYFRAME_EVERY,
            "-bf",
            "0",
        ]);
        args
    }

    /// Whether it really encodes here: being built in says nothing about the
    /// hardware.
    fn works(self, program: &OsStr) -> bool {
        Command::new(program)
            .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
            .args(self.device())
            .args(["-f", "lavfi", "-i", "color=size=640x360:rate=20"])
            .args(["-frames:v", "3"])
            .args(self.args())
            .args(["-f", "flv", "-"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|out| out.status.success() && !out.stdout.is_empty())
    }
}

/// Whether `ffmpeg -<list>` names `word`.
fn lists(program: &OsStr, list: &str, word: &str) -> bool {
    Command::new(program)
        .args(["-hide_banner", list])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains(word))
}

/// An `ffmpeg` that can do this: ours only decodes, so the system's is tried
/// after it.
fn tools(camera: bool) -> Option<(OsString, Encoder)> {
    let ours = crate::ffmpeg::command("ffmpeg").get_program().to_owned();
    [ours, "ffmpeg".into()].into_iter().find_map(|program| {
        if camera && !lists(&program, "-devices", "v4l2") {
            return None;
        }
        let encoder = ENCODERS
            .into_iter()
            .find(|e| lists(&program, "-encoders", e.name()) && e.works(&program))?;
        Some((program, encoder))
    })
}

fn encoder_args(encoder: Encoder) -> Vec<String> {
    let mut args = vec!["-hide_banner", "-loglevel", "error", "-nostdin"];
    args.extend(encoder.device());
    let size = format!("{WIDTH}x{HEIGHT}");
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
    args.extend(encoder.args());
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
    command.args(encoder_args(encoder));
    let (input, output, mut errors) = shared.encoder.spawn(command, true)?;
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
            0 => (sets, length) = parameter_sets(&body[5..])?,
            1 => {
                if let Some(au) = annex_b(&body[5..], length, &sets) {
                    unit(au);
                }
            }
            _ => {}
        }
    }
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

// Written around a Linux camera so far.
#[cfg(all(test, target_os = "linux"))]
#[path = "camera_tests.rs"]
mod tests;
