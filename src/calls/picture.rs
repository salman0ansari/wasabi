//! The other side's camera: H.264 access units in, RGBA frames out, through a
//! long-running `ffmpeg` (see [`crate::ffmpeg`]) fed on stdin.
//!
//! The bytes are another person's. The demuxer is forced, only `pipe` may be
//! opened, the picture's size is read and limited here before a decoder is
//! started for it, and everything queued is bounded. Nothing of the picture is
//! ever logged. Delay never builds up: what can't be kept up with is dropped,
//! and decoding starts again at the next keyframe.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use wacore::voip::h264::{au_has_idr, nal_unit_type, split_annexb};
use whatsapp_rust::async_channel;
use whatsapp_rust::voip::VideoFrame;

/// The biggest picture decoded; WhatsApp sends at most 1280x720.
const MAX_LONG: u32 = 1920;
const MAX_SHORT: u32 = 1088;
const MAX_AU: usize = wacore::voip::h264::H264_MAX_AU_BYTES;
/// Access units waiting for the decoder before they're given up on.
const QUEUE: usize = 8;
/// Pictures a decoder may swallow without showing anything.
const UNANSWERED: u32 = 30;
/// Pictures behind at a keyframe, where a new decoder can take over.
const LAGGING: u32 = 4;
/// Not asked for a keyframe, or restarted, more often than this.
const ASK_EVERY: Duration = Duration::from_millis(500);
const RESTART_EVERY: Duration = Duration::from_millis(200);
/// Ends an access unit at once: without it the decoder waits for the next one
/// to know this one is whole, a frame's delay.
const DELIMITER: [u8; 6] = [0, 0, 0, 1, 0x09, 0xf0];

/// A picture to show.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub enum Event {
    Frame(Frame),
    /// Ask the other side for a keyframe.
    NeedKeyframe,
    /// There's no decoder to run, so there will be no picture.
    Unavailable,
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Start a child of a call, one at a time. macOS can't make a pipe closed to
/// other children in one step, so one starting meanwhile may take it along:
/// that pipe then never ends, and whoever reads or writes it waits for ever.
pub(super) fn start_child(command: &mut Command) -> io::Result<Child> {
    static SPAWNING: Mutex<()> = Mutex::new(());
    let _one = lock(&SPAWNING);
    command.spawn()
}

/// One running child, or none. Killed and reaped when replaced, stopped or
/// dropped; once stopped it can't be started again.
#[derive(Default)]
pub(super) struct Proc(Mutex<Slot>);

#[derive(Default)]
struct Slot {
    child: Option<Child>,
    stopped: bool,
}

impl Proc {
    pub(super) fn spawn(
        &self,
        mut command: Command,
        input: bool,
    ) -> Result<(Option<ChildStdin>, ChildStdout, ChildStderr)> {
        let mut slot = lock(&self.0);
        ensure!(!slot.stopped, "Closed");
        end(&mut slot.child);
        command
            .stdin(if input { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = start_child(&mut command).context("ffmpeg couldn't be started")?;
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        slot.child = Some(child);
        Ok((
            pipes.0,
            pipes.1.context("No output")?,
            pipes.2.context("No output")?,
        ))
    }

    fn running(&self) -> bool {
        lock(&self.0)
            .child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }

    pub(super) fn kill(&self) {
        end(&mut lock(&self.0).child);
    }

    pub(super) fn stop(&self) {
        let mut slot = lock(&self.0);
        slot.stopped = true;
        end(&mut slot.child);
    }

    #[cfg(test)]
    pub(super) fn id(&self) -> Option<u32> {
        lock(&self.0).child.as_ref().map(Child::id)
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        self.stop();
    }
}

fn end(child: &mut Option<Child>) {
    if let Some(mut child) = child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// A place for the newest of something: what wasn't taken in time is replaced.
pub(super) struct Latest<T> {
    slot: Mutex<(Option<T>, bool)>,
    changed: Condvar,
}

impl<T> Default for Latest<T> {
    fn default() -> Self {
        Self {
            slot: Mutex::new((None, false)),
            changed: Condvar::new(),
        }
    }
}

impl<T> Latest<T> {
    pub(super) fn put(&self, value: T) {
        lock(&self.slot).0 = Some(value);
        self.changed.notify_one();
    }

    pub(super) fn close(&self) {
        *lock(&self.slot) = (None, true);
        self.changed.notify_all();
    }

    /// The newest, waiting for one; `None` once closed.
    pub(super) fn take(&self) -> Option<T> {
        let mut slot = lock(&self.slot);
        loop {
            if slot.1 {
                return None;
            }
            if let Some(value) = slot.0.take() {
                return Some(value);
            }
            slot = self.changed.wait(slot).unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[derive(Default)]
struct Queue {
    units: VecDeque<Vec<u8>>,
    /// Some were dropped: nothing decodes until the next keyframe.
    lost: bool,
    closed: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    queued: Condvar,
    decoder: Proc,
    decoded: Latest<Frame>,
    /// Quarter turns clockwise to stand the picture up.
    orientation: AtomicU8,
    unanswered: AtomicU32,
    asked: Mutex<Option<Instant>>,
    on_event: Box<dyn Fn(Event) + Send + Sync>,
}

impl Shared {
    fn ask(&self) {
        let mut asked = lock(&self.asked);
        if asked.is_none_or(|at| at.elapsed() >= ASK_EVERY) {
            *asked = Some(Instant::now());
            drop(asked);
            (self.on_event)(Event::NeedKeyframe);
        }
    }

    fn push(&self, frame: VideoFrame) {
        self.orientation.store(frame.orientation & 3, Relaxed);
        if frame.data.len() > MAX_AU {
            return;
        }
        let mut queue = lock(&self.queue);
        if queue.units.len() >= QUEUE {
            queue.units.clear();
            queue.lost = true;
            // Behind and showing nothing: it's stuck, not slow.
            if self.unanswered.load(Relaxed) >= UNANSWERED {
                self.decoder.kill();
            }
        }
        queue.units.push_back(frame.data);
        drop(queue);
        self.queued.notify_one();
    }

    fn close(&self) {
        lock(&self.queue).closed = true;
        self.queued.notify_all();
        self.decoded.close();
        self.decoder.stop();
    }
}

/// Decoding one person's picture. Dropping it kills the decoder at once.
pub struct Picture {
    shared: Arc<Shared>,
    input: async_channel::Sender<VideoFrame>,
}

impl Picture {
    /// `on_event` is called from other threads.
    pub fn start(on_event: impl Fn(Event) + Send + Sync + 'static) -> Picture {
        let shared = Arc::new(Shared {
            queue: Default::default(),
            queued: Condvar::new(),
            decoder: Proc::default(),
            decoded: Latest::default(),
            orientation: AtomicU8::new(0),
            unanswered: AtomicU32::new(0),
            asked: Mutex::new(None),
            on_event: Box::new(on_event),
        });
        let (input, incoming) = async_channel::bounded::<VideoFrame>(QUEUE);
        // Taken off the channel at once, so the library never has to drop one
        // without our knowing.
        let intake = shared.clone();
        thread::spawn(move || {
            while let Ok(frame) = incoming.recv_blocking() {
                intake.push(frame);
            }
        });
        let feeder = shared.clone();
        thread::spawn(move || feed(&feeder));
        let presenter = shared.clone();
        thread::spawn(move || {
            while let Some(frame) = presenter.decoded.take() {
                let turns = presenter.orientation.load(Relaxed);
                (presenter.on_event)(Event::Frame(turned(frame, turns)));
            }
        });
        Picture { shared, input }
    }

    /// Where the call puts the access units: a `VideoSink` for the library.
    pub fn sink(&self) -> async_channel::Sender<VideoFrame> {
        self.input.clone()
    }

    #[cfg(test)]
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) fn decoder_id(&self) -> u32 {
        self.shared.decoder.id().unwrap_or_default()
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        self.input.close();
        self.shared.close();
    }
}

/// What the decoder has been told, between access units.
#[derive(Default)]
struct Stream {
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// What the last keyframe's parameter set said.
    set: Option<Sps>,
    /// The number of the last picture others build on.
    number: u32,
    decoder: Option<(ChildStdin, (u32, u32))>,
    synced: bool,
    started: Option<Instant>,
    unavailable: bool,
}

fn feed(shared: &Arc<Shared>) {
    let mut stream = Stream::default();
    loop {
        let (unit, lost) = {
            let mut queue = lock(&shared.queue);
            loop {
                if queue.closed {
                    return;
                }
                if let Some(unit) = queue.units.pop_front() {
                    break (unit, std::mem::take(&mut queue.lost));
                }
                queue = shared.queued.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
        };
        if lost {
            stream.synced = false;
        }
        decode(shared, &mut stream, &unit);
    }
}

fn decode(shared: &Arc<Shared>, stream: &mut Stream, unit: &[u8]) {
    if stream.unavailable {
        return;
    }
    let (mut has_sps, mut has_pps) = (false, false);
    for nal in split_annexb(unit) {
        // Parameter sets are tiny; anything longer is not one.
        match nal_unit_type(nal) {
            7 if nal.len() <= 1024 => {
                stream.sps = nal.to_vec();
                has_sps = true;
            }
            8 if nal.len() <= 1024 => {
                stream.pps = nal.to_vec();
                has_pps = true;
            }
            _ => {}
        }
    }
    let idr = au_has_idr(unit);
    if !stream.synced && !idr {
        shared.ask();
        return;
    }
    let slice = split_annexb(unit).find(|nal| matches!(nal_unit_type(nal), 1 | 5));
    // Shown a gap in the numbering, the decoder starts holding pictures back
    // and never stops. So it isn't shown one: wait for a keyframe instead.
    if let (false, Some(set), Some(slice)) = (idr, stream.set, slice) {
        match frame_number(slice, &set) {
            Some(number) if set.follows(stream.number, number) => {
                if slice[0] & 0x60 != 0 {
                    stream.number = number;
                }
            }
            _ => {
                stream.synced = false;
                shared.ask();
                return;
            }
        }
    }
    let behind = shared.unanswered.load(Relaxed);
    if behind >= UNANSWERED || (idr && behind >= LAGGING) {
        stream.decoder = None;
        shared.decoder.kill();
    }
    let mut start = Vec::new();
    if idr {
        stream.set = read_sps(&stream.sps);
        let Some(set) = stream.set else {
            stream.synced = false;
            shared.ask();
            return;
        };
        let size = (set.width, set.height);
        stream.number = 0;
        // One that died meanwhile would swallow this keyframe.
        let dead = !shared.decoder.running();
        if stream
            .decoder
            .as_ref()
            .is_none_or(|(_, at)| dead || *at != size)
        {
            stream.decoder = None;
            // A moment between starts, so that a size that keeps changing
            // can't start processes without end. Waited out rather than
            // dropped: this keyframe may be the only one.
            if let Some(at) = stream.started {
                thread::sleep(RESTART_EVERY.saturating_sub(at.elapsed()));
            }
            stream.started = Some(Instant::now());
            match spawn(shared, size) {
                Ok(input) => stream.decoder = Some((input, size)),
                Err(e) => {
                    log::warn!("call picture: {e:#}");
                    // Asking for keyframes would only go on failing.
                    stream.unavailable = true;
                    if !lock(&shared.queue).closed {
                        (shared.on_event)(Event::Unavailable);
                    }
                    return;
                }
            }
            for (set, present) in [(&stream.sps, has_sps), (&stream.pps, has_pps)] {
                if !present && !set.is_empty() {
                    start.extend_from_slice(&[0, 0, 0, 1]);
                    start.extend_from_slice(set);
                }
            }
        }
        stream.synced = true;
    }
    let Some((input, _)) = stream.decoder.as_mut() else {
        stream.synced = false;
        shared.ask();
        return;
    };
    if slice.is_some() {
        shared.unanswered.fetch_add(1, Relaxed);
    }
    let written = input
        .write_all(&start)
        .and_then(|()| input.write_all(unit))
        .and_then(|()| input.write_all(&DELIMITER));
    if written.is_err() {
        log::warn!("call picture: the decoder stopped, starting another");
        stream.decoder = None;
        stream.synced = false;
        shared.ask();
    }
}

fn decoder_args((width, height): (u32, u32)) -> Vec<String> {
    let filter = format!("scale={width}:{height}");
    [
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-protocol_whitelist",
        "pipe",
        "-max_pixels",
        "2100000",
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-fpsprobesize",
        "0",
        "-flags",
        "low_delay",
        // Frame threads would each hold a frame back.
        "-threads",
        "1",
        "-noautorotate",
        "-f",
        "h264",
        "-i",
        "pipe:0",
        "-map",
        "0:v:0",
        "-filter_threads",
        "1",
        "-vf",
        &filter,
        "-fps_mode",
        "passthrough",
        "-pix_fmt",
        "rgba",
        // The writer's threads would hold a frame back too.
        "-threads",
        "1",
        "-f",
        "rawvideo",
        "-flush_packets",
        "1",
        "pipe:1",
    ]
    .map(String::from)
    .into()
}

fn spawn(shared: &Arc<Shared>, size: (u32, u32)) -> Result<ChildStdin> {
    let mut command = crate::ffmpeg::command("ffmpeg");
    command.args(decoder_args(size));
    let (input, mut output, mut errors) = shared.decoder.spawn(command, true)?;
    shared.unanswered.store(0, Relaxed);
    let frames = shared.clone();
    thread::spawn(move || {
        let (width, height) = size;
        loop {
            let mut rgba = vec![0; width as usize * height as usize * 4];
            if output.read_exact(&mut rgba).is_err() {
                break;
            }
            let _ = frames
                .unanswered
                .try_update(Relaxed, Relaxed, |n| n.checked_sub(1));
            frames.decoded.put(Frame {
                width,
                height,
                rgba,
            });
        }
    });
    // Anything said is about broken data: only a keyframe mends that. What it
    // says is thrown away, as it may quote the data.
    let broken = shared.clone();
    thread::spawn(move || {
        let mut said = [0; 1024];
        while errors.read(&mut said).is_ok_and(|n| n > 0) {
            broken.ask();
        }
    });
    input.context("No input")
}

/// The picture turned `quarters` quarter turns clockwise.
fn turned(frame: Frame, quarters: u8) -> Frame {
    if quarters.is_multiple_of(4) {
        return frame;
    }
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (width, height) = if quarters % 2 == 1 { (h, w) } else { (w, h) };
    let mut rgba = vec![0; frame.rgba.len()];
    for (i, pixel) in frame.rgba.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (i % w, i / w);
        let (x, y) = match quarters % 4 {
            1 => (h - 1 - y, x),
            2 => (w - 1 - x, h - 1 - y),
            _ => (y, w - 1 - x),
        };
        let at = (y * width + x) * 4;
        rgba[at..at + 4].copy_from_slice(pixel);
    }
    Frame {
        width: width as u32,
        height: height as u32,
        rgba,
    }
}

/// Reads a sequence parameter set's bits, giving up at its end.
struct Bits {
    bytes: Vec<u8>,
    at: usize,
}

impl Bits {
    fn new(nal: &[u8]) -> Self {
        // Without the header byte and the bytes that only stop a start code
        // from appearing inside.
        let mut bytes = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &byte in nal.iter().skip(1) {
            if zeros >= 2 && byte == 3 {
                zeros = 0;
                continue;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            bytes.push(byte);
        }
        Bits { bytes, at: 0 }
    }

    fn take(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            let byte = self.bytes.get(self.at / 8)?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(value)
    }

    /// Exp-Golomb, unsigned.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.take(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1 + u64::from(self.take(zeros)?)) as u32)
    }

    fn se(&mut self) -> Option<i64> {
        let n = i64::from(self.ue()?);
        Some(if n % 2 == 1 { (n + 1) / 2 } else { -(n / 2) })
    }
}

/// What's needed of a sequence parameter set.
#[derive(Clone, Copy)]
struct Sps {
    width: u32,
    height: u32,
    /// How many bits number a picture.
    number_bits: u32,
    /// Numbers may skip.
    gaps: bool,
}

impl Sps {
    /// Whether picture `next` can come after `last` with none missing.
    fn follows(&self, last: u32, next: u32) -> bool {
        self.gaps || next == last || next == (last + 1) % (1 << self.number_bits)
    }
}

/// A slice's picture number.
fn frame_number(slice: &[u8], set: &Sps) -> Option<u32> {
    let mut bits = Bits::new(&slice[..slice.len().min(32)]);
    bits.ue()?;
    bits.ue()?;
    bits.ue()?;
    bits.take(set.number_bits)
}

/// A sequence parameter set (with its header byte), if it's of a picture that
/// may be decoded.
fn read_sps(nal: &[u8]) -> Option<Sps> {
    let mut bits = Bits::new(nal);
    let profile = bits.take(8)?;
    bits.take(16)?;
    bits.ue()?;
    let mut chroma = 1;
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma = bits.ue()?;
        if chroma > 3 || (chroma == 3 && bits.take(1)? == 1) {
            return None;
        }
        bits.ue()?;
        bits.ue()?;
        bits.take(1)?;
        if bits.take(1)? == 1 {
            for list in 0..if chroma == 3 { 12 } else { 8 } {
                if bits.take(1)? == 0 {
                    continue;
                }
                let (mut last, mut next) = (8, 8);
                for _ in 0..if list < 6 { 16 } else { 64 } {
                    if next != 0 {
                        next = (last + bits.se()?).rem_euclid(256);
                    }
                    if next != 0 {
                        last = next;
                    }
                }
            }
        }
    }
    let number_bits = bits.ue()?.checked_add(4).filter(|&n| n <= 16)?;
    match bits.ue()? {
        0 => {
            bits.ue()?;
        }
        1 => {
            bits.take(1)?;
            bits.se()?;
            bits.se()?;
            for _ in 0..bits.ue()?.min(256) {
                bits.se()?;
            }
        }
        _ => {}
    }
    bits.ue()?;
    let gaps = bits.take(1)? == 1;
    let across = bits.ue()?.checked_add(1)?.checked_mul(16)?;
    let down = bits.ue()?.checked_add(1)?;
    let frames_only = bits.take(1)?;
    let down = down.checked_mul(16 * (2 - frames_only))?;
    if frames_only == 0 {
        bits.take(1)?;
    }
    bits.take(1)?;
    let (mut width, mut height) = (across, down);
    if bits.take(1)? == 1 {
        let step_x = if matches!(chroma, 1 | 2) { 2 } else { 1 };
        let step_y = if chroma == 1 { 2 } else { 1 } * (2 - frames_only);
        let x = bits.ue()?.checked_add(bits.ue()?)?.checked_mul(step_x)?;
        let y = bits.ue()?.checked_add(bits.ue()?)?.checked_mul(step_y)?;
        width = width.checked_sub(x)?;
        height = height.checked_sub(y)?;
    }
    let fits = width >= 2
        && height >= 2
        && width.max(height) <= MAX_LONG
        && width.min(height) <= MAX_SHORT;
    fits.then_some(Sps {
        width,
        height,
        number_bits,
        gaps,
    })
}

#[cfg(test)]
#[path = "picture_tests.rs"]
pub(super) mod tests;
