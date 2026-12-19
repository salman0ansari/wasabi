//! Voice notes as WhatsApp sends them: Opus in an Ogg file, 48 kHz.
//! Encoded with libopus (the `opus` crate) and packed with `ogg`.

use std::io::Cursor;

use anyhow::{Context, Result, ensure};
use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};

/// Opus always runs at 48 kHz inside.
pub const RATE: u32 = 48_000;
/// 20 ms frames, the usual size for speech.
const FRAME: usize = RATE as usize / 50;
/// The most a single Opus packet can decode to: 120 ms.
const MAX_FRAME: usize = RATE as usize * 120 / 1000;

/// Whether these bytes are an Ogg Opus file we can play ourselves.
pub fn is_ogg_opus(bytes: &[u8]) -> bool {
    // The OpusHead packet is the first thing on the first page.
    bytes.starts_with(b"OggS")
        && bytes
            .get(..200)
            .unwrap_or(bytes)
            .windows(8)
            .any(|w| w == b"OpusHead")
}

/// Mono samples (-1.0 to 1.0, at [`RATE`]) as an Ogg Opus voice note.
pub fn encode(samples: &[f32]) -> Result<Vec<u8>> {
    let mut encoder = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip)?;
    encoder.set_bitrate(opus::Bitrate::Bits(24_000))?;
    // Samples the decoder throws away at the start, as the encoder's delay.
    let pre_skip = u16::try_from(encoder.get_lookahead()?).context("odd encoder delay")?;
    let mut serial = [0u8; 4];
    getrandom::fill(&mut serial).ok();
    let serial = u32::from_le_bytes(serial);

    let mut file = Vec::new();
    let mut writer = PacketWriter::new(&mut file);
    // RFC 7845: the identification header, then the comment header, each
    // on a page of its own.
    let mut head = b"OpusHead".to_vec();
    head.extend([1, 1]); // version, channels
    head.extend(pre_skip.to_le_bytes());
    head.extend(RATE.to_le_bytes());
    head.extend(0i16.to_le_bytes()); // output gain
    head.push(0); // channel mapping: mono or stereo
    writer.write_packet(head, serial, PacketWriteEndInfo::EndPage, 0)?;
    let vendor = b"wasabi";
    let mut tags = b"OpusTags".to_vec();
    tags.extend((vendor.len() as u32).to_le_bytes());
    tags.extend(vendor);
    tags.extend(0u32.to_le_bytes()); // no comments
    writer.write_packet(tags, serial, PacketWriteEndInfo::EndPage, 0)?;

    // The encoder runs `pre_skip` samples behind, so keep feeding silence
    // until the last real sample has come out.
    let frames = (samples.len() + usize::from(pre_skip))
        .div_ceil(FRAME)
        .max(1);
    let mut frame = [0f32; FRAME];
    let mut packet = [0u8; 4000];
    for i in 0..frames {
        let chunk = &samples[(i * FRAME).min(samples.len())..((i + 1) * FRAME).min(samples.len())];
        frame.fill(0.0);
        frame[..chunk.len()].copy_from_slice(chunk);
        let len = encoder.encode_float(&frame, &mut packet)?;
        let last = i + 1 == frames;
        // Samples decoded once this packet is done, skipped start included;
        // the last one instead marks where the real audio ends (RFC 7845).
        let position = if last {
            u64::from(pre_skip) + samples.len() as u64
        } else {
            ((i + 1) * FRAME) as u64
        };
        let page = if last {
            PacketWriteEndInfo::EndStream
        } else if (i + 1) % 50 == 0 {
            // A page a second.
            PacketWriteEndInfo::EndPage
        } else {
            PacketWriteEndInfo::NormalPacket
        };
        writer.write_packet(packet[..len].to_vec(), serial, page, position)?;
    }
    drop(writer);
    Ok(file)
}

/// Decoded audio: samples interleaved by channel, at [`RATE`].
pub struct Decoded {
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// An Ogg Opus file's audio.
pub fn decode(bytes: &[u8]) -> Result<Decoded> {
    let mut reader = PacketReader::new(Cursor::new(bytes));
    let head = reader.read_packet()?.context("empty audio file")?.data;
    ensure!(
        head.starts_with(b"OpusHead") && head.len() >= 19,
        "not an Opus file"
    );
    let channels = head[9];
    // Mapping family 0 is mono or stereo; more channels need other layouts.
    ensure!(
        matches!(channels, 1 | 2) && head[18] == 0,
        "unsupported channel layout"
    );
    let pre_skip = usize::from(u16::from_le_bytes([head[10], head[11]]));
    let mut decoder = opus::Decoder::new(
        RATE,
        if channels == 1 {
            opus::Channels::Mono
        } else {
            opus::Channels::Stereo
        },
    )?;
    let ch = usize::from(channels);
    let mut samples = Vec::new();
    let mut buf = vec![0f32; MAX_FRAME * ch];
    let mut end = None;
    let mut tags_seen = false;
    while let Some(packet) = reader.read_packet()? {
        if !tags_seen {
            // The comment header comes before any audio.
            tags_seen = true;
            if packet.data.starts_with(b"OpusTags") {
                continue;
            }
        }
        let n = decoder.decode_float(&packet.data, &mut buf, false)?;
        samples.extend_from_slice(&buf[..n * ch]);
        if packet.last_in_stream() {
            end = Some(packet.absgp_page() as usize);
            break;
        }
    }
    // The last position says where the audio really ends.
    if let Some(end) = end {
        samples.truncate((end * ch).max(pre_skip * ch).min(samples.len()));
    }
    samples.drain(..(pre_skip * ch).min(samples.len()));
    Ok(Decoded {
        channels: u16::from(channels),
        samples,
    })
}

/// `samples` (interleaved by `channels`) at another rate, by straight-line
/// steps between neighbours: plenty for speech.
pub fn resample(samples: &[f32], channels: usize, from: u32, to: u32) -> Vec<f32> {
    if from == to || samples.is_empty() || channels == 0 {
        return samples.to_vec();
    }
    let frames = samples.len() / channels;
    let out_frames = (frames as u64 * u64::from(to) / u64::from(from)) as usize;
    let step = f64::from(from) / f64::from(to);
    let mut out = Vec::with_capacity(out_frames * channels);
    for i in 0..out_frames {
        let at = i as f64 * step;
        let left = (at as usize).min(frames - 1);
        let right = (left + 1).min(frames - 1);
        let t = (at - left as f64) as f32;
        for c in 0..channels {
            let a = samples[left * channels + c];
            let b = samples[right * channels + c];
            out.push(a + (b - a) * t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f32) -> Vec<f32> {
        (0..(RATE as f32 * seconds) as usize)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn voice_notes_survive_a_round_trip() {
        let sent = tone(1.5);
        let file = encode(&sent).unwrap();
        assert!(is_ogg_opus(&file));
        // 24 kbit/s: about 4.5 KB for 1.5 s, plus headers.
        assert!(file.len() < 8_000, "{} bytes", file.len());
        let back = decode(&file).unwrap();
        assert_eq!(back.channels, 1);
        assert_eq!(back.samples.len(), sent.len());
        let energy = |s: &[f32]| s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32;
        let ratio = energy(&back.samples) / energy(&sent);
        assert!((0.7..1.3).contains(&ratio), "energy ratio {ratio}");
    }

    /// Writes a file other players can check: `WASABI_VOICE_OUT=f.ogg`.
    #[test]
    fn dump_for_outside_players() {
        if let Ok(path) = std::env::var("WASABI_VOICE_OUT") {
            std::fs::write(path, encode(&tone(2.0)).unwrap()).unwrap();
        }
    }

    #[test]
    fn other_files_are_not_taken_for_opus() {
        assert!(!is_ogg_opus(b"ID3\x03 an mp3"));
        assert!(!is_ogg_opus(b"OggS but vorbis inside"));
        assert!(decode(b"OggS").is_err());
    }

    #[test]
    fn resampling_keeps_length_and_shape() {
        let s: Vec<f32> = (0..441).map(|i| i as f32).collect();
        let r = resample(&s, 1, 44_100, 48_000);
        assert_eq!(r.len(), 480);
        assert!(r.windows(2).all(|w| w[1] >= w[0]));
        let stereo = [0.0, 1.0, 0.5, 1.0];
        assert_eq!(resample(&stereo, 2, 1, 2).len(), 8);
    }
}
