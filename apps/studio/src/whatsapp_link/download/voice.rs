//! Decode a scoped, integrity-checked voice-note buffer. This module never
//! opens an input path, enumerates devices or plays anything on its own.
use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use alsa::{
    Direction, ValueOr,
    pcm::{Access, Format, Frames, HwParams, PCM, State},
};
use ogg::reading::{BasePacketReader, PageParser, PageParsingOptions};
use opus_decoder::OpusDecoder;
use rustix::io::Errno;

use crate::whatsapp_link::wire::{MAX_VOICE_PLAY_BYTES, MAX_VOICE_PLAY_SECONDS, boot_ns};

const RATE: usize = 48_000;
const MAX_SAMPLES: usize = RATE * MAX_VOICE_PLAY_SECONDS as usize;
const MAX_PAGES: u32 = 4096;
const MAX_PACKETS: usize = 16_384;
const MAX_TAG_BYTES: usize = 16 * 1024;
const MAX_OPUS_BYTES: usize = 4096;
const MAX_PRE_SKIP: usize = OpusDecoder::MAX_FRAME_SIZE_48K;
const CHUNK: usize = RATE / 50; // 20 ms of audio per write at most.

pub(super) struct Clip(Vec<i16>);

pub(super) enum Played {
    Finished,
    Stopped,
    NoOutput,
    Expired,
    ControlFailed,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Phase {
    Opening,
    Playing,
    Pausable,
    Pausing,
    Paused,
    Resuming,
    Finishing,
}

#[derive(Clone, Copy)]
pub(super) enum Command {
    Pause,
    Resume,
}

impl Phase {
    pub(super) fn command(self) -> Option<Command> {
        match self {
            Self::Pausable => Some(Command::Pause),
            Self::Paused => Some(Command::Resume),
            _ => None,
        }
    }
}

impl Command {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Pause => "Pause",
            Self::Resume => "Resume",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Snapshot {
    pub(super) phase: Phase,
    // Count of frames ALSA accepted, never a cursor at the speaker.
    pub(super) submitted: f32,
}

pub(super) struct Playback {
    phase: AtomicU8,
    submitted: AtomicUsize,
    total: usize,
}

enum Step {
    Write,
    Wait,
    Resumed,
}

impl Playback {
    pub(super) fn new(clip: &Clip) -> Self {
        Self {
            phase: AtomicU8::new(Phase::Opening as u8),
            submitted: AtomicUsize::new(0),
            total: clip.0.len(),
        }
    }

    fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Acquire) {
            n if n == Phase::Playing as u8 => Phase::Playing,
            n if n == Phase::Pausable as u8 => Phase::Pausable,
            n if n == Phase::Pausing as u8 => Phase::Pausing,
            n if n == Phase::Paused as u8 => Phase::Paused,
            n if n == Phase::Resuming as u8 => Phase::Resuming,
            n if n == Phase::Finishing as u8 => Phase::Finishing,
            _ => Phase::Opening,
        }
    }

    fn publish(&self, phase: Phase) {
        self.phase.store(phase as u8, Ordering::Release);
    }

    pub(super) fn snapshot(&self) -> Snapshot {
        Snapshot {
            phase: self.phase(),
            submitted: self.submitted.load(Ordering::Acquire) as f32 / self.total as f32,
        }
    }

    pub(super) fn request(&self, command: Command) {
        let (from, to) = match command {
            Command::Pause => (Phase::Pausable, Phase::Pausing),
            Command::Resume => (Phase::Paused, Phase::Resuming),
        };
        // One fixed state slot. A late click cannot queue up a future toggle.
        let _ =
            self.phase
                .compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire);
    }

    fn advance(
        &self,
        sink: &Output,
        valid: &impl Fn() -> Result<(), Played>,
    ) -> Result<Step, Played> {
        let pause = match self.phase() {
            Phase::Pausing => true,
            Phase::Resuming => false,
            Phase::Paused => {
                return if sink.pcm.state() == State::Paused {
                    Ok(Step::Wait)
                } else {
                    Err(Played::ControlFailed)
                };
            }
            _ => return Ok(Step::Write),
        };
        let (before, after) = if pause {
            (State::Running, State::Paused)
        } else {
            (State::Paused, State::Running)
        };
        // Native ALSA pause, not the separate suspend recovery operation.
        // Use the same PCM and require its actual state. Never drop and
        // reconstruct a cursor or prepare/replay after an ambiguous result.
        if !sink.can_pause || sink.pcm.state() != before {
            return Err(Played::ControlFailed);
        }
        valid()?;
        let changed = sink.pcm.pause(pause).is_ok();
        valid()?;
        if !changed || sink.pcm.state() != after {
            return Err(Played::ControlFailed);
        }
        valid()?;
        if pause {
            self.publish(Phase::Paused);
            Ok(Step::Wait)
        } else {
            self.publish(Phase::Pausable);
            Ok(Step::Resumed)
        }
    }
}

fn read_u32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn head(packet: &[u8]) -> Option<usize> {
    // Opus v1, one channel, mapping family 0, neutral gain. The original
    // input rate is informational; Ogg Opus granules are always 48 kHz.
    if packet.len() != 19
        || !packet.starts_with(b"OpusHead")
        || packet[8] != 1
        || packet[9] != 1
        || &packet[16..19] != [0_u8; 3].as_slice()
    {
        return None;
    }
    let pre_skip = usize::from(u16::from_le_bytes(packet[10..12].try_into().ok()?));
    (pre_skip <= MAX_PRE_SKIP).then_some(pre_skip)
}

fn valid_tags(packet: &[u8]) -> Option<()> {
    let tail = packet.strip_prefix(b"OpusTags")?;
    let vendor = usize::try_from(read_u32(tail.get(..4)?)?).ok()?;
    let mut tail = tail.get(4_usize.checked_add(vendor)?..)?;
    let comment_count = read_u32(tail.get(..4)?)?;
    if comment_count > 64 {
        return None;
    }
    tail = &tail[4..];
    for _ in 0..comment_count {
        let size = usize::try_from(read_u32(tail.get(..4)?)?).ok()?;
        tail = tail.get(4_usize.checked_add(size)?..)?;
    }
    // Do not interpret strings or secondary data in the container.
    tail.iter().all(|byte| *byte == 0).then_some(())
}

impl Clip {
    pub(super) fn decode(mut input: &[u8], live: impl Fn() -> bool) -> Option<Self> {
        if !(1..=MAX_VOICE_PLAY_BYTES as usize).contains(&input.len()) || !live() {
            return None;
        }
        let decode_deadline = Instant::now() + Duration::from_secs(8);
        let mut opts = PageParsingOptions::default();
        opts.verify_checksum = true;
        let opts = Arc::new(opts);
        let mut packets = BasePacketReader::new();
        let mut decoder = OpusDecoder::new(RATE as u32, 1).ok()?;
        let mut frame = [0_i16; OpusDecoder::MAX_FRAME_SIZE_48K];
        let mut pcm = Vec::new();
        pcm.try_reserve_exact(MAX_SAMPLES).ok()?;
        let mut pre_skip = 0;
        let mut count = 0;
        let mut packet_size = 0;
        let mut decoded = 0_usize;
        let mut sequence = 0_u32;
        let mut serial = None;
        let mut ended = false;
        while !input.is_empty() {
            if sequence >= MAX_PAGES || !live() || Instant::now() >= decode_deadline {
                return None;
            }
            let header: [u8; 27] = input.get(..27)?.try_into().ok()?;
            let flags = header[5];
            let bos = flags & 2 != 0;
            let eos = flags & 4 != 0;
            let granule = u64::from_le_bytes(header[6..14].try_into().ok()?);
            let stream_serial = read_u32(&header[14..18])?;
            if &header[..4] != b"OggS"
                || flags & !7 != 0
                || read_u32(&header[18..22])? != sequence
                || bos != (sequence == 0)
                || (flags & 1 != 0) != (packet_size != 0)
                || serial.is_some_and(|known| known != stream_serial)
            {
                return None;
            }
            serial = Some(stream_serial);
            sequence += 1;
            input = &input[27..];
            let (mut parser, segments) =
                PageParser::new_with_parse_opts(header, Arc::clone(&opts)).ok()?;
            let lacing = input.get(..segments)?;
            if lacing.is_empty() || (bos && lacing != [19_u8].as_slice()) {
                return None;
            }
            let mut completed = 0;
            for &size in lacing {
                packet_size += usize::from(size);
                if packet_size > MAX_TAG_BYTES {
                    return None;
                }
                if size != 255 {
                    if packet_size == 0 {
                        return None; // Never synthesize a lost packet.
                    }
                    packet_size = 0;
                    completed += 1;
                }
            }
            input = &input[segments..];
            let payload_len = parser.parse_segments(lacing.to_vec());
            let payload = input.get(..payload_len)?.to_vec();
            input = &input[payload_len..];
            if (eos && (!input.is_empty() || packet_size != 0 || completed == 0))
                || (completed == 0 && granule != u64::MAX)
            {
                return None;
            }
            packets
                .push_page(parser.parse_packet_data(payload).ok()?)
                .ok()?;
            let before_page = decoded;
            let before_count = count;
            let mut last_frame = 0;
            let final_granule = if eos {
                usize::try_from(granule).ok()?
            } else {
                usize::MAX
            };
            while let Some(packet) = packets.read_packet() {
                if count >= MAX_PACKETS || !live() || Instant::now() >= decode_deadline {
                    return None;
                }
                match count {
                    0 => pre_skip = head(&packet.data)?,
                    1 => {
                        valid_tags(&packet.data)?;
                        if completed != 1 || packet_size != 0 {
                            return None; // Audio begins on a fresh page after the headers.
                        }
                    }
                    _ => {
                        if !(1..=MAX_OPUS_BYTES).contains(&packet.data.len()) {
                            return None;
                        }
                        last_frame = decoder.decode(&packet.data, &mut frame, false).ok()?;
                        if !(120..=frame.len()).contains(&last_frame) {
                            return None;
                        }
                        let before = decoded;
                        decoded = before.checked_add(last_frame)?;
                        if decoded > MAX_SAMPLES + pre_skip + frame.len() {
                            return None;
                        }
                        let start = pre_skip.saturating_sub(before).min(last_frame);
                        let end = final_granule.saturating_sub(before).min(last_frame);
                        if start < end {
                            if pcm.len().checked_add(end - start)? > MAX_SAMPLES {
                                return None;
                            }
                            pcm.extend_from_slice(&frame[start..end]);
                        }
                    }
                }
                count += 1;
            }
            if count - before_count != completed {
                return None;
            }
            if eos {
                if decoded == before_page
                    || final_granule <= pre_skip
                    || final_granule < before_page
                    || final_granule > decoded
                    || decoded - final_granule > last_frame
                    || pcm.len() != final_granule - pre_skip
                {
                    return None;
                }
                ended = true;
            } else if completed > 0 && granule != decoded as u64 {
                return None; // No gaps, overlaps or cropped-start inference.
            }
        }
        (ended && !pcm.is_empty() && live()).then_some(Self(pcm))
    }

    pub(super) fn play(self, playback: &Playback, live: impl Fn() -> bool) -> Played {
        match self.play_pcm(playback, &live) {
            Ok(()) => Played::Finished,
            Err(outcome) => outcome,
        }
    }

    fn play_pcm(self, playback: &Playback, live: &impl Fn() -> bool) -> Result<(), Played> {
        if !live() {
            return Err(Played::Stopped);
        }
        let sink = Output::open(live).ok_or_else(|| {
            if live() {
                Played::NoOutput
            } else {
                Played::Stopped
            }
        })?;
        let io = sink.pcm.io_i16().map_err(|_| Played::NoOutput)?;
        let allotted_ms = (self.0.len() as u64 * 1000).div_ceil(RATE as u64);
        // Same absolute length-plus-5-seconds allowance. Pauses and
        // suspend consume it, and no local action can refresh the lease.
        let deadline = boot_ns()
            .and_then(|now| now.checked_add((allotted_ms + 5_000) * 1_000_000))
            .ok_or(Played::Failed)?;
        let valid = || {
            if !live() {
                return Err(Played::Stopped);
            }
            match boot_ns() {
                Some(now) if now < deadline => Ok(()),
                Some(_) => Err(Played::Expired),
                None => Err(Played::Failed),
            }
        };
        let mut submitted = 0;
        let mut progress_deadline = Instant::now() + Duration::from_secs(2);
        let mut stereo = [0_i16; CHUNK * 2];
        while submitted < self.0.len() {
            valid()?;
            match playback.advance(&sink, &valid)? {
                Step::Wait => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Step::Resumed => {
                    // Reset only the I/O stall watchdog, not the hard cap.
                    progress_deadline = Instant::now() + Duration::from_secs(2);
                    continue;
                }
                Step::Write => (),
            }
            if Instant::now() >= progress_deadline {
                return Err(Played::Failed);
            }
            let source = &self.0[submitted..];
            let n = source.len().min(CHUNK);
            for (&sample, pair) in source[..n].iter().zip(stereo.chunks_exact_mut(2)) {
                pair.fill(sample);
            }
            valid()?;
            if playback.phase() == Phase::Pausing {
                continue; // A request may have arrived while filling this chunk.
            }
            match io.writei(&stereo[..n * 2]) {
                Ok(frames) if (1..=n).contains(&frames) => {
                    submitted += frames;
                    playback.submitted.store(submitted, Ordering::Release);
                    if submitted == self.0.len() {
                        // The final write wins over a late pause request.
                        // There's no later restart or replay of the tail.
                        playback.publish(Phase::Finishing);
                    } else if matches!(playback.phase(), Phase::Opening | Phase::Playing) {
                        // Some plugins report Running only after the first
                        // accepted block. Expose Pause once that is true.
                        playback.publish(if sink.can_pause && sink.pcm.state() == State::Running {
                            Phase::Pausable
                        } else {
                            Phase::Playing
                        });
                    }
                    progress_deadline = Instant::now() + Duration::from_secs(2);
                    continue;
                }
                Ok(0) => (),
                Err(error) if error.errno() == Errno::AGAIN.raw_os_error() => (),
                _ => return Err(Played::Failed),
            }
            match sink.pcm.wait(Some(20)) {
                Ok(true) => thread::sleep(Duration::from_millis(2)),
                Ok(false) => (),
                Err(error) if error.errno() == Errno::INTR.raw_os_error() => (),
                Err(_) => return Err(Played::Failed),
            }
        }

        // Don't use blocking drain. Stop can still discard buffered sound.
        let tail = Instant::now() + Duration::from_millis(500);
        loop {
            valid()?;
            match sink.pcm.delay() {
                Ok(delay) if delay <= 0 => return Ok(()),
                Err(_) if sink.pcm.state() == State::XRun => return Ok(()),
                _ if Instant::now() >= tail => return Err(Played::Failed),
                Ok(_) => thread::sleep(Duration::from_millis(10)),
                Err(_) => return Err(Played::Failed),
            }
        }
    }
}

struct Output {
    pcm: PCM,
    can_pause: bool,
}

impl Output {
    fn open(live: &impl Fn() -> bool) -> Option<Self> {
        // The desktop's default playback endpoint, with no external player
        // and no caller-supplied path, URI or device.
        if !live() {
            return None;
        }
        let pcm = PCM::new("default", Direction::Playback, true).ok()?;
        if !live() {
            return None;
        }
        let can_pause = {
            let params = HwParams::any(&pcm).ok()?;
            params.set_access(Access::RWInterleaved).ok()?;
            params.set_format(Format::s16()).ok()?;
            params.set_channels(2).ok()?;
            params.set_rate(RATE as u32, ValueOr::Nearest).ok()?;
            let period = params
                .set_period_size_near(CHUNK as Frames, ValueOr::Nearest)
                .ok()?;
            let buffer = params.set_buffer_size_near((CHUNK * 4) as Frames).ok()?;
            if !(1..=(CHUNK * 2) as Frames).contains(&period)
                || !(period..=(CHUNK * 6) as Frames).contains(&buffer)
            {
                return None;
            }
            pcm.hw_params(&params).ok()?;
            let actual = pcm.hw_params_current().ok()?;
            if actual.get_rate().ok()? != RATE as u32
                || actual.get_channels().ok()? != 2
                || !(1..=(CHUNK * 6) as Frames).contains(&actual.get_buffer_size().ok()?)
            {
                return None;
            }
            let can_pause = actual.can_pause();
            let settings = pcm.sw_params_current().ok()?;
            settings.set_start_threshold(1).ok()?;
            settings.set_avail_min(period).ok()?;
            pcm.sw_params(&settings).ok()?;
            if !live() {
                return None;
            }
            pcm.prepare().ok()?;
            can_pause
        };
        Some(Self { pcm, can_pause })
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = PCM::drop(&self.pcm);
    }
}
