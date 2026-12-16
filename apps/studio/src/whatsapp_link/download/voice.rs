//! Decode a scoped, integrity-checked voice-note buffer. This module never
//! opens an input path, enumerates devices or plays anything on its own.
use std::{
    sync::Arc,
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

use crate::whatsapp_link::wire::{MAX_VOICE_PLAY_BYTES, MAX_VOICE_PLAY_SECONDS};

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
    Failed,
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

    pub(super) fn play(self, live: impl Fn() -> bool) -> Played {
        if !live() {
            return Played::Stopped;
        }
        let Some(sink) = Output::open(&live) else {
            return if live() {
                Played::NoOutput
            } else {
                Played::Stopped
            };
        };
        let Ok(io) = sink.0.io_i16() else {
            return Played::NoOutput;
        };
        let allotted_ms = (self.0.len() as u64 * 1000).div_ceil(RATE as u64);
        let deadline = Instant::now() + Duration::from_millis(allotted_ms + 5_000);
        let mut submitted = 0;
        let mut progress_deadline = Instant::now() + Duration::from_secs(2);
        let mut stereo = [0_i16; CHUNK * 2];
        while submitted < self.0.len() {
            if !live() {
                return Played::Stopped;
            }
            if Instant::now() >= deadline.min(progress_deadline) {
                return Played::Failed;
            }
            let source = &self.0[submitted..];
            let n = source.len().min(CHUNK);
            for (&sample, pair) in source[..n].iter().zip(stereo.chunks_exact_mut(2)) {
                pair.fill(sample);
            }
            if !live() {
                return Played::Stopped;
            }
            match io.writei(&stereo[..n * 2]) {
                Ok(frames) if (1..=n).contains(&frames) => {
                    submitted += frames;
                    progress_deadline = Instant::now() + Duration::from_secs(2);
                    continue;
                }
                Ok(0) => (),
                Err(error) if error.errno() == Errno::AGAIN.raw_os_error() => (),
                _ => return Played::Failed,
            }
            match sink.0.wait(Some(20)) {
                Ok(true) => thread::sleep(Duration::from_millis(2)),
                Ok(false) => (),
                Err(error) if error.errno() == Errno::INTR.raw_os_error() => (),
                Err(_) => return Played::Failed,
            }
        }

        // Don't use blocking drain. Stop can still discard buffered sound.
        let tail = deadline.min(Instant::now() + Duration::from_millis(500));
        loop {
            if !live() {
                return Played::Stopped;
            }
            match sink.0.delay() {
                Ok(delay) if delay <= 0 => return Played::Finished,
                Err(_) if sink.0.state() == State::XRun => return Played::Finished,
                _ if Instant::now() >= tail => return Played::Failed,
                Ok(_) => thread::sleep(Duration::from_millis(10)),
                Err(_) => return Played::Failed,
            }
        }
    }
}

struct Output(PCM);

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
        {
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
            let settings = pcm.sw_params_current().ok()?;
            settings.set_start_threshold(1).ok()?;
            settings.set_avail_min(period).ok()?;
            pcm.sw_params(&settings).ok()?;
            if !live() {
                return None;
            }
            pcm.prepare().ok()?;
        }
        Some(Self(pcm))
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = PCM::drop(&self.0);
    }
}
