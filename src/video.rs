//! Playing a video in-process. `ffmpeg` decodes (see [`crate::ffmpeg`]): one child writes
//! raw frames to a pipe, another the sound for cpal. Sound is the clock;
//! without it a monotonic clock is. Everything queued is bounded, and
//! dropping the [`Playback`] kills the children.
//!
//! The bytes are someone else's: they go to a file with no name, the
//! demuxer is forced from their first bytes (so a playlist can't name other
//! files), and ffmpeg may open nothing but that and its pipe.
use std::collections::VecDeque;
use std::io::Read;
use std::process::{Child, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

// Where the video's bytes are kept, and how ffmpeg reads them.
#[cfg_attr(target_os = "linux", path = "video/linux.rs")]
#[cfg_attr(not(target_os = "linux"), path = "video/handed.rs")]
mod input;
pub use input::Private;
#[cfg(not(target_os = "linux"))]
pub use input::sweep;
use input::{INPUT, PROTOCOLS};

/// Frames are never bigger than this, long side by short side.
pub const MAX_LONG: u32 = 1280;
const MAX_SHORT: u32 = 720;
const MAX_FPS: f64 = 30.;
/// Decoded frames waiting to be shown.
const FRAMES_AHEAD: usize = 3;
/// How long ffmpeg may say nothing before the file counts as broken.
const STALL: Duration = Duration::from_secs(10);

/// The ffmpeg demuxer for these first bytes.
fn demuxer(head: &[u8]) -> Option<&'static str> {
    if head.get(4..8) == Some(b"ftyp") {
        Some("mov")
    } else if head.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        Some("matroska")
    } else {
        None
    }
}

/// The same for a file that is only sound.
fn sound_demuxer(head: &[u8]) -> Option<&'static str> {
    let starts = |magic: &[u8]| head.starts_with(magic);
    demuxer(head).or(if starts(b"ID3") {
        Some("mp3")
    } else if starts(b"OggS") {
        Some("ogg")
    } else if starts(b"fLaC") {
        Some("flac")
    } else if starts(b"#!AMR") {
        Some("amr")
    } else if starts(b"RIFF") && head.get(8..12) == Some(b"WAVE") {
        Some("wav")
    } else if let [0xff, second, ..] = head {
        // Sync bits, then the layer: none for AAC, some for MP3.
        match second & 0xf6 {
            0xf0 => Some("aac"),
            v if v & 0xe0 == 0xe0 => Some("mp3"),
            _ => None,
        }
    } else {
        None
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Info {
    /// The size frames are decoded at.
    pub width: u32,
    pub height: u32,
    /// Zero if the file doesn't say.
    pub duration: f64,
    pub fps: f64,
    pub audio: bool,
}

impl Info {
    /// Decoded no larger than `longest`.
    fn within(mut self, longest: u32) -> Self {
        let scale = (f64::from(longest) / f64::from(self.width.max(self.height))).min(1.);
        let side = |v: u32| (f64::from(v) * scale).round().max(2.) as u32;
        (self.width, self.height) = (side(self.width), side(self.height));
        self
    }
}

/// Fit inside the largest frame, keeping the shape and never enlarging.
fn fit(width: f64, height: f64) -> (u32, u32) {
    let (long, short) = (width.max(height), width.min(height));
    let scale = (f64::from(MAX_LONG) / long)
        .min(f64::from(MAX_SHORT) / short)
        .min(1.);
    let side = |v: f64| (v * scale).round().max(2.) as u32;
    (side(width), side(height))
}

/// "30000/1001" or "4:3" as a number.
fn ratio(value: &str) -> Option<f64> {
    let (a, b) = value.split_once(['/', ':'])?;
    let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
    (a > 0. && b > 0.).then_some(a / b)
}

/// Read what `ffprobe` printed about the file.
fn parse_probe(out: &str) -> Option<Info> {
    #[derive(Default)]
    struct Stream<'a> {
        kind: &'a str,
        width: f64,
        height: f64,
        aspect: Option<f64>,
        fps: Option<f64>,
        turned: bool,
        cover: bool,
    }
    let mut video: Option<Stream> = None;
    let mut stream = Stream::default();
    let (mut audio, mut duration) = (false, 0f64);
    for line in out.lines() {
        if line == "[/STREAM]" {
            let done = std::mem::take(&mut stream);
            audio |= done.kind == "audio";
            if done.kind == "video" && !done.cover && video.is_none() {
                video = Some(done);
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "codec_type" => stream.kind = value,
            "width" => stream.width = value.parse().unwrap_or(0.),
            "height" => stream.height = value.parse().unwrap_or(0.),
            "sample_aspect_ratio" => stream.aspect = ratio(value),
            "avg_frame_rate" => stream.fps = ratio(value),
            "rotation" => stream.turned = value.parse::<i32>().is_ok_and(|d| d % 180 != 0),
            "DISPOSITION:attached_pic" => stream.cover = value == "1",
            "duration" => duration = value.parse().unwrap_or(0.),
            _ => {}
        }
    }
    let v = video?;
    if !(v.width >= 1. && v.height >= 1.) {
        return None;
    }
    let shown = v.width * v.aspect.unwrap_or(1.).clamp(0.1, 10.);
    let (width, height) = if v.turned {
        fit(v.height, shown)
    } else {
        fit(shown, v.height)
    };
    Some(Info {
        width,
        height,
        duration: if duration.is_finite() {
            duration.max(0.)
        } else {
            0.
        },
        fps: v.fps.unwrap_or(MAX_FPS).clamp(1., MAX_FPS),
        audio,
    })
}

/// What every ffmpeg and ffprobe run starts with.
const SAFE: [&str; 6] = [
    "-v",
    "error",
    "-protocol_whitelist",
    PROTOCOLS,
    "-max_pixels",
    "36000000",
];

fn probe_args(demuxer: &str) -> Vec<String> {
    let mut args: Vec<String> = SAFE.map(String::from).into();
    args.extend(
        [
            "-show_entries",
            "stream=codec_type,width,height,avg_frame_rate,sample_aspect_ratio\
             :stream_disposition=attached_pic:stream_side_data=rotation:format=duration",
            "-f",
            demuxer,
            "-i",
            INPUT,
        ]
        .map(String::from),
    );
    args
}

/// The start of a decoding command: where to start reading, and from what.
fn input_args(demuxer: &str, at: f64, looped: bool) -> Vec<String> {
    let mut args: Vec<String> = vec!["-nostdin".into()];
    args.extend(SAFE.map(String::from));
    args.extend(["-threads".into(), "2".into()]);
    if looped {
        args.extend(["-stream_loop".into(), "-1".into()]);
    }
    args.extend(["-ss".into(), format!("{:.3}", at.max(0.))]);
    args.extend(["-f", demuxer, "-i", INPUT].map(String::from));
    args
}

/// Frames at a steady `fps` of the file's own time, so frame `i` is at
/// `at + i / fps`.
fn video_args(demuxer: &str, at: f64, looped: bool, fps: f64, info: &Info) -> Vec<String> {
    let mut args = input_args(demuxer, at, looped);
    let filter = format!("fps={fps:.4},scale={}:{}", info.width, info.height);
    args.extend(
        [
            "-map", "0:V:0", "-an", "-sn", "-dn", "-vf", &filter, "-pix_fmt", "rgba", "-f",
            "rawvideo", "pipe:1",
        ]
        .map(String::from),
    );
    args
}

fn audio_args(demuxer: &str, at: f64, speed: f64, channels: u16, rate: u32) -> Vec<String> {
    let mut args = input_args(demuxer, at, false);
    let filter = format!("aresample=async=1:first_pts=0,atempo={speed}");
    let (channels, rate) = (channels.to_string(), rate.to_string());
    args.extend(
        [
            "-map", "0:a:0", "-vn", "-sn", "-dn", "-af", &filter, "-ac", &channels, "-ar", &rate,
            "-f", "f32le", "pipe:1",
        ]
        .map(String::from),
    );
    args
}

/// The running children, so that closing can kill them at once.
#[derive(Default)]
struct Procs(Mutex<Children>);

#[derive(Default)]
struct Children {
    stopped: bool,
    next: u64,
    running: Vec<(u64, Child)>,
}

/// One child; dropping it kills and reaps it.
struct Proc(Arc<Procs>, u64);

impl Drop for Proc {
    fn drop(&mut self) {
        let mut children = lock(&self.0.0);
        if let Some(i) = children.running.iter().position(|(id, _)| *id == self.1) {
            end(children.running.swap_remove(i).1);
        }
    }
}

fn end(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Procs {
    fn spawn(
        self: &Arc<Self>,
        program: &str,
        args: Vec<String>,
        file: &Private,
    ) -> Result<(ChildStdout, Proc)> {
        let mut children = lock(&self.0);
        ensure!(!children.stopped, "Closed");
        let mut child = crate::ffmpeg::command(program)
            .args(args)
            .stdin(file.stdin()?)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("This can't be played here")?;
        let out = child.stdout.take().context("No output")?;
        children.next += 1;
        let id = children.next;
        children.running.push((id, child));
        Ok((out, Proc(self.clone(), id)))
    }

    fn stop(&self) {
        let mut children = lock(&self.0);
        children.stopped = true;
        children.running.drain(..).for_each(|(_, child)| end(child));
    }
}

fn probe(procs: &Arc<Procs>, file: &Private, demuxer: &str) -> Result<Info> {
    let (out, proc) = procs.spawn("ffprobe", probe_args(demuxer), file)?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = out.take(64 << 10).read_to_string(&mut text);
        let _ = tx.send(text);
    });
    let text = rx.recv_timeout(STALL);
    drop(proc);
    parse_probe(&text.context("This video couldn't be read")?)
        .context("This video couldn't be read")
}

/// What a video being sent says about itself.
pub struct Glimpse {
    pub seconds: u32,
    pub width: u32,
    pub height: u32,
    /// Its first picture, RGBA, as wide and high as the above.
    pub picture: Vec<u8>,
}

/// Look at a video before it is sent.
pub fn glimpse(bytes: &[u8]) -> Result<Glimpse> {
    let file = Private::new(bytes, None).or_else(|_| {
        // Without memory to hold it, a nameless file among the temporary ones.
        Private::new(bytes, Some(&std::env::temp_dir()))
    })?;
    let demuxer = demuxer(&file.head()?).context("This isn't a video wasabi can read")?;
    let procs = Arc::<Procs>::default();
    let info = probe(&procs, &file, demuxer)?;
    let mut args = video_args(demuxer, 0., false, info.fps, &info);
    let output = args.pop().context("no output")?;
    args.extend(["-frames:v".into(), "1".into(), output]);
    let (out, proc) = procs.spawn("ffmpeg", args, &file)?;
    let size = info.width as usize * info.height as usize * 4;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut picture = Vec::new();
        let _ = out.take(size as u64).read_to_end(&mut picture);
        let _ = tx.send(picture);
    });
    let picture = rx.recv_timeout(STALL);
    drop(proc);
    let picture = picture.context("This video couldn't be read")?;
    ensure!(picture.len() == size, "This video couldn't be read");
    Ok(Glimpse {
        seconds: info.duration.round() as u32,
        width: info.width,
        height: info.height,
        picture,
    })
}

/// How loud, set from the UI and read by the sound thread.
struct Gain {
    paused: AtomicBool,
    muted: AtomicBool,
    /// 0 to 1000.
    volume: AtomicU64,
}

/// Sound decoded and not yet played.
#[derive(Default)]
struct Ring {
    queue: Mutex<VecDeque<f32>>,
    /// Samples the device has taken.
    taken: AtomicU64,
    /// The last lot it took: how many, and when. It plays them until it
    /// takes the next.
    lot: Mutex<Option<(u64, Instant)>>,
    /// Not to be heard before the first picture.
    held: AtomicBool,
    ended: AtomicBool,
    closed: AtomicBool,
    failed: AtomicBool,
}

struct Sound {
    ring: Arc<Ring>,
    _stream: cpal::Stream,
    _proc: Proc,
    per_second: f64,
    /// What `taken` was, and when it last moved.
    seen: (u64, Instant),
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.ring.closed.store(true, Relaxed);
    }
}

impl Sound {
    /// Decode from `at` to the default output. Fails with no device.
    fn start(shared: &Arc<Shared>, demuxer: &str, at: f64, speed: f64) -> Result<Sound> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let device = cpal::default_host()
            .default_output_device()
            .context("No sound output found")?;
        let supported = device.default_output_config()?;
        let config = supported.config();
        let ring = Arc::new(Ring::default());
        ring.held.store(true, Relaxed);
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => output::<f32>(&device, config, shared, &ring),
            cpal::SampleFormat::I16 => output::<i16>(&device, config, shared, &ring),
            cpal::SampleFormat::I32 => output::<i32>(&device, config, shared, &ring),
            cpal::SampleFormat::U16 => output::<u16>(&device, config, shared, &ring),
            other => bail!("Sound output format {other} isn't supported"),
        }?;
        stream.play()?;
        let args = audio_args(demuxer, at, speed, config.channels, config.sample_rate);
        let (mut out, proc) = shared.procs.spawn("ffmpeg", args, &shared.file)?;
        let per_second = f64::from(config.sample_rate) * f64::from(config.channels);
        // Half a second ahead is plenty.
        let room = per_second as usize / 2;
        let filling = ring.clone();
        std::thread::spawn(move || {
            let mut bytes = [0u8; 8192];
            let mut left = 0;
            while !filling.closed.load(Relaxed) {
                if lock(&filling.queue).len() >= room {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                let Ok(n @ 1..) = out.read(&mut bytes[left..]) else {
                    break;
                };
                let whole = (left + n) / 4 * 4;
                lock(&filling.queue).extend(
                    bytes[..whole]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes(*b)),
                );
                bytes.copy_within(whole..left + n, 0);
                left = left + n - whole;
            }
            filling.ended.store(true, Relaxed);
        });
        Ok(Sound {
            ring,
            _stream: stream,
            _proc: proc,
            per_second,
            seen: (0, Instant::now()),
        })
    }

    /// Seconds of sound played.
    fn played(&self) -> f64 {
        let lot = lock(&self.ring.lot);
        let taken = self.ring.taken.load(Relaxed) as f64 / self.per_second;
        let Some((samples, at)) = *lot else {
            return taken;
        };
        let lasts = samples as f64 / self.per_second;
        taken - (lasts - at.elapsed().as_secs_f64()).max(0.)
    }

    /// Nothing more will play.
    fn finished(&self) -> bool {
        self.ring.ended.load(Relaxed) && lock(&self.ring.queue).is_empty()
    }

    /// The device failed, or is taking nothing though there's sound for it.
    fn stuck(&mut self, paused: bool) -> bool {
        let taken = self.ring.taken.load(Relaxed);
        if paused || self.ring.held.load(Relaxed) || taken != self.seen.0 {
            self.seen = (taken, Instant::now());
        }
        self.ring.failed.load(Relaxed)
            || self.seen.1.elapsed() > Duration::from_secs(1) && !lock(&self.ring.queue).is_empty()
    }
}

fn output<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    shared: &Arc<Shared>,
    ring: &Arc<Ring>,
) -> Result<cpal::Stream> {
    use cpal::traits::DeviceTrait;
    let channels = usize::from(config.channels).max(1);
    let (gain, ring, failed) = (shared.gain.clone(), ring.clone(), ring.clone());
    Ok(device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            out.fill(T::from_sample(0.));
            if gain.paused.load(Relaxed) || ring.held.load(Relaxed) {
                return;
            }
            let loud = if gain.muted.load(Relaxed) {
                0.
            } else {
                gain.volume.load(Relaxed) as f32 / 1000.
            };
            let mut queue = lock(&ring.queue);
            // Whole frames only, or the channels would swap.
            let n = out.len().min(queue.len()) / channels * channels;
            for (slot, sample) in out.iter_mut().zip(queue.drain(..n)) {
                *slot = T::from_sample(sample * loud);
            }
            if n > 0 {
                let mut lot = lock(&ring.lot);
                ring.taken.fetch_add(n as u64, Relaxed);
                *lot = Some((n as u64, Instant::now()));
            }
        },
        move |e| {
            log::warn!("sound output: {e}");
            failed.failed.store(true, Relaxed);
        },
        None,
    )?)
}

/// Time without sound: from `base`, running since `since`.
struct Clock {
    base: f64,
    since: Option<Instant>,
}

impl Clock {
    fn now(&mut self, now: Instant, running: bool, speed: f64) -> f64 {
        if let Some(since) = self.since {
            self.base += now.saturating_duration_since(since).as_secs_f64() * speed;
        }
        self.since = running.then_some(now);
        self.base
    }
}

/// Whether the frame at `pts` should be skipped, its successor being due too.
fn late(pts: f64, step: f64, now: f64) -> bool {
    pts + step <= now
}

/// What the UI draws.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Known once the file has been looked at.
    pub info: Option<Info>,
    pub position: f64,
    /// A picture has been shown.
    pub ready: bool,
    pub ended: bool,
    pub error: Option<String>,
}

struct Shared {
    file: Arc<Private>,
    procs: Arc<Procs>,
    gain: Arc<Gain>,
    status: Mutex<Status>,
    /// Speed in halves: 2 is 1×.
    speed: AtomicU64,
}

enum Order {
    Seek(f64),
    /// Start decoding again where it is, at the new speed.
    Restart,
    Wake,
}

/// A video playing. Dropping it stops it, children and all.
pub struct Playback {
    shared: Arc<Shared>,
    orders: mpsc::Sender<Order>,
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.procs.stop();
        let _ = self.orders.send(Order::Wake);
    }
}

pub struct Options {
    /// A GIF: loops, without sound.
    pub looped: bool,
    pub volume: f32,
    pub muted: bool,
    /// The longer side is decoded no larger than this.
    pub longest: u32,
}

/// Play `file`, giving each frame as RGBA to `show`. `changed` is called
/// when [`Playback::status`] has something new.
pub fn play(
    file: Arc<Private>,
    options: Options,
    show: impl FnMut(u32, u32, Vec<u8>) + Send + 'static,
    changed: impl Fn() + Send + 'static,
) -> Playback {
    let shared = Arc::new(Shared {
        file,
        procs: Default::default(),
        gain: Arc::new(Gain {
            paused: AtomicBool::new(false),
            muted: AtomicBool::new(options.muted),
            volume: AtomicU64::new((options.volume.clamp(0., 1.) * 1000.) as u64),
        }),
        status: Default::default(),
        speed: AtomicU64::new(2),
    });
    let (orders, inbox) = mpsc::channel();
    let running = shared.clone();
    std::thread::spawn(move || {
        if let Err(error) = run(&running, &inbox, &options, show, &changed)
            && !lock(&running.procs.0).stopped
        {
            log::warn!("video: {error:#}");
            // The outermost reason is the one written to be read.
            lock(&running.status).error = Some(error.to_string());
            changed();
        }
        running.procs.stop();
    });
    Playback { shared, orders }
}

/// Play a sound file to the end (true) or until told to stop. Decoded as
/// it plays, so a long one takes no more memory than a short one.
pub fn play_sound(bytes: &[u8], stop: &mpsc::Receiver<()>) -> Result<bool> {
    let demuxer = sound_demuxer(bytes).context("This format can't be played here")?;
    let shared = Arc::new(Shared {
        file: Arc::new(Private::new(bytes, None)?),
        procs: Default::default(),
        gain: Arc::new(Gain {
            paused: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            volume: AtomicU64::new(1000),
        }),
        status: Default::default(),
        speed: AtomicU64::new(2),
    });
    let mut sound = Sound::start(&shared, demuxer, 0., 1.)?;
    sound.ring.held.store(false, Relaxed);
    let began = Instant::now();
    loop {
        if sound.finished() {
            ensure!(
                sound.ring.taken.load(Relaxed) > 0,
                "This file couldn't be played"
            );
            // Let the device play what it has buffered.
            std::thread::sleep(Duration::from_millis(250));
            return Ok(true);
        }
        ensure!(!sound.stuck(false), "Sound output stopped working");
        ensure!(
            sound.ring.taken.load(Relaxed) > 0 || began.elapsed() < STALL,
            "This file couldn't be played"
        );
        if !matches!(
            stop.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            return Ok(false);
        }
    }
}

impl Playback {
    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }

    pub fn paused(&self) -> bool {
        self.shared.gain.paused.load(Relaxed)
    }

    pub fn set_paused(&self, on: bool) {
        if self.shared.gain.paused.swap(on, Relaxed) != on {
            let _ = self.orders.send(Order::Wake);
        }
    }

    /// Pause or go on; at the end, start again.
    pub fn toggle(&self) {
        let status = self.status();
        if status.ended {
            self.seek(0.);
            self.shared.gain.paused.store(false, Relaxed);
        } else {
            self.shared.gain.paused.fetch_xor(true, Relaxed);
        }
        let _ = self.orders.send(Order::Wake);
    }

    pub fn seek(&self, seconds: f64) {
        let mut status = lock(&self.shared.status);
        let last = status.info.map_or(0., |i| i.duration - 0.1).max(0.);
        status.position = seconds.clamp(0., last);
        status.ended = false;
        let _ = self.orders.send(Order::Seek(status.position));
    }

    pub fn speed(&self) -> f32 {
        self.shared.speed.load(Relaxed) as f32 / 2.
    }

    /// 1× → 1.5× → 2× → 1×, as for voice notes.
    pub fn cycle_speed(&self) {
        let next = match self.shared.speed.load(Relaxed) {
            2 => 3,
            3 => 4,
            _ => 2,
        };
        self.shared.speed.store(next, Relaxed);
        let _ = self.orders.send(Order::Restart);
    }

    pub fn volume(&self) -> f32 {
        self.shared.gain.volume.load(Relaxed) as f32 / 1000.
    }

    pub fn muted(&self) -> bool {
        self.shared.gain.muted.load(Relaxed)
    }

    pub fn set_volume(&self, volume: f32) {
        let gain = &self.shared.gain;
        gain.volume
            .store((volume.clamp(0., 1.) * 1000.) as u64, Relaxed);
        gain.muted.store(false, Relaxed);
    }

    pub fn toggle_mute(&self) {
        self.shared.gain.muted.fetch_xor(true, Relaxed);
    }
}

/// The frames from one place in the file, and their sound.
struct Run {
    frames: mpsc::Receiver<Vec<u8>>,
    sound: Option<Sound>,
    _proc: Proc,
    clock: Clock,
    start: f64,
    /// Seconds of the file between frames.
    step: f64,
    /// How many frames have been used.
    used: u64,
    next: Option<Vec<u8>>,
    decoded: bool,
    heard: Instant,
}

impl Run {
    fn start(
        shared: &Arc<Shared>,
        demuxer: &str,
        info: &Info,
        at: f64,
        looped: bool,
    ) -> Result<Run> {
        let speed = shared.speed.load(Relaxed) as f64 / 2.;
        // Faster playback asks for fewer of the file's frames, not more work.
        let fps = info.fps / speed;
        let args = video_args(demuxer, at, looped, fps, info);
        let (mut out, proc) = shared.procs.spawn("ffmpeg", args, &shared.file)?;
        let size = info.width as usize * info.height as usize * 4;
        let (tx, frames) = mpsc::sync_channel(FRAMES_AHEAD);
        std::thread::spawn(move || {
            loop {
                let mut frame = vec![0; size];
                if out.read_exact(&mut frame).is_err() || tx.send(frame).is_err() {
                    break;
                }
            }
        });
        let sound = if info.audio && !looped {
            Sound::start(shared, demuxer, at, speed)
                .inspect_err(|e| log::warn!("video without sound: {e:#}"))
                .ok()
        } else {
            None
        };
        Ok(Run {
            frames,
            sound,
            _proc: proc,
            clock: Clock {
                base: at,
                since: None,
            },
            start: at,
            step: 1. / fps,
            used: 0,
            next: None,
            decoded: false,
            heard: Instant::now(),
        })
    }

    /// Where playback is, in the file's time.
    fn now(&mut self, paused: bool, speed: f64) -> f64 {
        let started = self.used > 0;
        if let Some(sound) = self.sound.as_mut() {
            sound.ring.held.store(!started, Relaxed);
            let t = self.start + sound.played() * speed;
            if !sound.finished() && !sound.stuck(paused) {
                return t;
            }
            // Carry on by the other clock.
            self.clock.base = t.max(self.clock.base);
            self.sound = None;
        }
        self.clock.now(Instant::now(), started && !paused, speed)
    }

    fn pts(&self) -> f64 {
        self.start + self.used as f64 * self.step
    }

    fn fetch(&mut self) {
        if self.next.is_none() && !self.decoded {
            match self.frames.try_recv() {
                Ok(frame) => {
                    self.next = Some(frame);
                    self.heard = Instant::now();
                }
                Err(mpsc::TryRecvError::Disconnected) => self.decoded = true,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    /// The frame to show at `now`, if a new one is due. Late ones are
    /// dropped; the first is shown at once.
    fn due(&mut self, now: f64) -> Option<Vec<u8>> {
        self.fetch();
        if self.used > 0 && self.pts() > now {
            return None;
        }
        let mut frame = self.next.take()?;
        while self.used > 0 && late(self.pts(), self.step, now) {
            self.fetch();
            let Some(newer) = self.next.take() else { break };
            frame = newer;
            self.used += 1;
        }
        self.used += 1;
        Some(frame)
    }

    fn over(&self, now: f64) -> bool {
        self.decoded && self.next.is_none() && self.sound.is_none() && now >= self.pts()
    }
}

fn run(
    shared: &Arc<Shared>,
    orders: &mpsc::Receiver<Order>,
    options: &Options,
    mut show: impl FnMut(u32, u32, Vec<u8>),
    changed: &dyn Fn(),
) -> Result<()> {
    let head = shared.file.head()?;
    let demuxer = demuxer(&head).context("This format can't be played here")?;
    let looped = options.looped;
    let info = probe(&shared.procs, &shared.file, demuxer)?.within(options.longest);
    lock(&shared.status).info = Some(info);
    changed();
    let mut at = 0.;
    // None once it has played to the end.
    let mut current = Some(Run::start(shared, demuxer, &info, at, looped)?);
    // The clock's tenths when the UI was last told.
    let mut told = u64::MAX;
    loop {
        if lock(&shared.procs.0).stopped {
            return Ok(());
        }
        let paused = shared.gain.paused.load(Relaxed);
        let speed = shared.speed.load(Relaxed) as f64 / 2.;
        let mut wait = Duration::from_millis(100);
        if let Some(run) = current.as_mut() {
            let now = run.now(paused, speed);
            let first = run.used == 0;
            if (first || !paused)
                && let Some(frame) = run.due(now)
            {
                show(info.width, info.height, frame);
                if first {
                    lock(&shared.status).ready = true;
                    told = u64::MAX;
                }
            }
            if paused {
                run.heard = Instant::now();
            } else {
                let ahead = ((run.pts() - now) / speed).clamp(0.002, 0.02);
                wait = Duration::from_secs_f64(ahead);
            }
            ensure!(
                run.decoded || run.next.is_some() || run.heard.elapsed() < STALL,
                "This video stopped decoding"
            );
            let position = if looped && info.duration > 0. {
                now % info.duration
            } else if info.duration > 0. {
                now.min(info.duration)
            } else {
                now
            };
            let over = run.over(now);
            if run.decoded && run.used == 0 && run.next.is_none() {
                ensure!(run.start > 0., "This video couldn't be decoded");
            }
            {
                let mut status = lock(&shared.status);
                // A seek not yet taken up keeps its place.
                if !status.ended {
                    status.position = position;
                }
                if over || (run.decoded && run.used == 0 && run.next.is_none()) {
                    status.ended = true;
                    status.position = info.duration.max(position);
                    shared.gain.paused.store(true, Relaxed);
                    at = 0.;
                    current = None;
                    told = u64::MAX;
                }
            }
        }
        let tenths = (lock(&shared.status).position * 5.) as u64;
        if tenths != told {
            told = tenths;
            changed();
        }
        let restart = match orders.recv_timeout(wait) {
            Ok(Order::Seek(to)) => {
                at = to;
                true
            }
            Ok(Order::Restart) if current.is_some() => {
                at = lock(&shared.status).position;
                true
            }
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => false,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        };
        if restart {
            // The old children go before new ones start.
            drop(current.take());
            current = Some(Run::start(shared, demuxer, &info, at, looped)?);
            told = u64::MAX;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const PROBED: &str = "[STREAM]\ncodec_type=video\nwidth=1920\nheight=1080\n\
        sample_aspect_ratio=1:1\navg_frame_rate=60/1\nDISPOSITION:attached_pic=0\n\
        [SIDE_DATA]\nrotation=-90\n[/SIDE_DATA]\n[/STREAM]\n[STREAM]\ncodec_type=audio\n\
        avg_frame_rate=0/0\n[/STREAM]\n[FORMAT]\nduration=12.500000\n[/FORMAT]\n";

    #[test]
    fn probing_reads_size_rotation_rate_and_sound() {
        let info = parse_probe(PROBED).unwrap();
        assert_eq!(
            info,
            Info {
                width: 720,
                height: 1280,
                duration: 12.5,
                fps: 30.,
                audio: true
            }
        );
        assert!(parse_probe("[FORMAT]\nduration=3\n[/FORMAT]\n").is_none());
        assert!(parse_probe("[STREAM]\ncodec_type=video\nwidth=0\n[/STREAM]\n").is_none());
    }

    #[test]
    fn frames_are_capped_and_never_enlarged() {
        assert_eq!(fit(3840., 2160.), (1280, 720));
        assert_eq!(fit(1080., 1920.), (720, 1280));
        assert_eq!(fit(320., 240.), (320, 240));
        assert_eq!(fit(4000., 100.), (1280, 32));
        let info = parse_probe(PROBED).unwrap();
        let small = info.within(576);
        assert_eq!((small.width, small.height), (324, 576));
        assert_eq!(info.within(MAX_LONG), info);
    }

    #[test]
    fn only_known_containers_are_demuxed() {
        assert_eq!(demuxer(b"\0\0\0\x18ftypmp42"), Some("mov"));
        assert_eq!(demuxer(&[0x1a, 0x45, 0xdf, 0xa3]), Some("matroska"));
        assert_eq!(demuxer(b"#EXTM3U\n"), None);
        assert_eq!(demuxer(b"ffconcat version 1.0"), None);
    }

    #[test]
    fn decoding_is_fixed_to_the_private_file() {
        let info = parse_probe(PROBED).unwrap();
        for args in [
            video_args("mov", 2.5, false, 30., &info),
            audio_args("mov", 2.5, 1.5, 2, 48000),
        ] {
            let joined = args.join(" ");
            assert!(joined.starts_with("-nostdin "));
            assert!(joined.contains(&format!("-protocol_whitelist {PROTOCOLS}")));
            assert!(joined.contains(&format!("-ss 2.500 -f mov -i {INPUT}")));
            assert!(joined.ends_with("pipe:1"));
        }
        assert!(
            video_args("mov", 0., true, 30., &info)
                .join(" ")
                .contains("-stream_loop -1")
        );
    }

    #[test]
    fn the_clock_stops_while_paused_and_late_frames_drop() {
        let start = Instant::now();
        let mut clock = Clock {
            base: 3.,
            since: None,
        };
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(clock.now(at(0), true, 2.), 3.);
        assert_eq!(clock.now(at(500), false, 2.), 4.);
        assert_eq!(clock.now(at(5000), false, 2.), 4.);
        assert!(!late(1., 0.1, 1.05));
        assert!(late(1., 0.1, 1.2));
    }

    #[test]
    fn sound_files_are_told_apart() {
        for (head, name) in [
            (&b"ID3\x04"[..], "mp3"),
            (&[0xff, 0xfb, 0x90, 0], "mp3"),
            (&[0xff, 0xf3, 0x90, 0], "mp3"),
            (&[0xff, 0xf1, 0x50, 0x80], "aac"),
            (&[0xff, 0xf9, 0x50, 0x80], "aac"),
            (b"fLaC", "flac"),
            (b"#!AMR\n", "amr"),
            (b"RIFF\0\0\0\0WAVE", "wav"),
            (b"\0\0\0\x18ftypM4A ", "mov"),
        ] {
            assert_eq!(sound_demuxer(head), Some(name), "{head:?}");
        }
        assert_eq!(sound_demuxer(b"RIFF\0\0\0\0AVI "), None);
        assert_eq!(sound_demuxer(b"#EXTM3U"), None);
        assert_eq!(sound_demuxer(&[0xff]), None);
    }

    fn has_ffmpeg() -> bool {
        ["ffmpeg", "ffprobe"].iter().all(|p| {
            Command::new(p)
                .arg("-version")
                .stdout(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    }

    #[test]
    fn a_real_clip_plays_to_the_end() {
        if !has_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp4");
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=160x90:rate=10:duration=1")
            .args(["-pix_fmt", "yuv420p"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let file = Private::new(&std::fs::read(&path).unwrap(), None).unwrap();
        let (tx, frames) = mpsc::channel();
        let playing = play(
            Arc::new(file),
            Options {
                looped: false,
                volume: 1.,
                muted: true,
                longest: MAX_LONG,
            },
            move |w, h, rgba| {
                let _ = tx.send((w, h, rgba));
            },
            || {},
        );
        let wait = Duration::from_secs(10);
        let (w, h, first) = frames.recv_timeout(wait).unwrap();
        assert_eq!((w, h, first.len()), (160, 90, 160 * 90 * 4));
        // The picture moves on.
        let mut last = first.clone();
        while let Ok((_, _, frame)) = frames.recv_timeout(Duration::from_millis(600)) {
            last = frame;
        }
        assert_ne!(first, last);
        let status = playing.status();
        assert!(status.ended && status.error.is_none(), "{status:?}");
        // Seeking starts the decoder again, part of the way in.
        playing.seek(0.5);
        assert!(frames.recv_timeout(wait).is_ok());
    }

    #[test]
    fn a_video_is_looked_at_before_it_is_sent() {
        if !has_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp4");
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=size=90x160:rate=10:duration=3")
            .args(["-pix_fmt", "yuv420p"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let seen = glimpse(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((seen.seconds, seen.width, seen.height), (3, 90, 160));
        assert_eq!(seen.picture.len(), 90 * 160 * 4);
        // A picture, not a blank.
        assert!(seen.picture.chunks(4).any(|p| p[..3] != seen.picture[..3]));

        let ready = crate::media::prepare_status(path).unwrap();
        assert_eq!(ready.seconds, Some(3));
        assert!(crate::media::decode(&ready.thumbnail).is_some());
    }

    #[test]
    fn a_broken_file_fails_without_hanging() {
        if !has_ffmpeg() {
            return;
        }
        let file = Private::new(b"\0\0\0\x18ftypmp42 and then nonsense", None).unwrap();
        let options = Options {
            looped: false,
            volume: 1.,
            muted: true,
            longest: MAX_LONG,
        };
        let playing = play(Arc::new(file), options, |_, _, _| {}, || {});
        let began = Instant::now();
        while playing.status().error.is_none() {
            assert!(began.elapsed() < Duration::from_secs(15));
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
