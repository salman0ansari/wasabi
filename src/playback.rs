//! Playing and recording sound. Voice notes play and record in-process
//! through cpal; other audio is decoded by ffmpeg as it plays, and never
//! touches the disk. Playback stops if the owning UI task goes away.
use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::sync::oneshot;

pub struct Control(mpsc::Sender<()>);

impl Control {
    pub fn stop(&self) {
        let _ = self.0.send(());
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.stop()
    }
}

/// A voice note playing in-process: where it is, and pause and seek.
#[derive(Clone)]
pub struct Player(Shared);

impl Player {
    /// How far through, from 0 to 1.
    pub fn fraction(&self) -> f32 {
        let len = self.0.0.samples.len().max(1);
        (self.0.0.at.load(Relaxed).min(len) as f32 / len as f32).clamp(0., 1.)
    }

    /// How long the whole of it is.
    pub fn seconds(&self) -> f32 {
        let per_second = (self.0.0.rate as usize * self.0.0.channels).max(1);
        self.0.0.samples.len() as f32 / per_second as f32
    }

    pub fn elapsed_secs(&self) -> u32 {
        let per_second = (self.0.0.rate as usize * self.0.0.channels).max(1);
        (self.0.0.at.load(Relaxed).min(self.0.0.samples.len()) / per_second) as u32
    }

    pub fn paused(&self) -> bool {
        self.0.0.paused.load(Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        self.0.0.paused.store(paused, Relaxed);
    }

    /// How fast it plays: 1, 1.5 or 2.
    pub fn speed(&self) -> f32 {
        self.0.0.speed.load(Relaxed) as f32 / 2.
    }

    /// 1× → 1.5× → 2× → 1×, like WhatsApp.
    pub fn cycle_speed(&self) {
        let next = match self.0.0.speed.load(Relaxed) {
            2 => 3,
            3 => 4,
            _ => 2,
        };
        self.0.0.speed.store(next, Relaxed);
    }

    /// Jump to `fraction` of the way through, on a frame boundary.
    pub fn seek(&self, fraction: f32) {
        let channels = self.0.0.channels.max(1);
        let frames = self.0.0.samples.len() / channels;
        let frame = (fraction.clamp(0., 1.) * frames as f32) as usize;
        self.0.0.at.store(frame.min(frames) * channels, Relaxed);
    }
}

/// What [`play`] hands back: a way to stop, the voice note [`Player`]
/// once it starts (never sent for other media), and whether it played to
/// the end rather than being stopped.
pub type Playing = (
    Control,
    oneshot::Receiver<Player>,
    oneshot::Receiver<Result<bool>>,
);

pub fn play(bytes: Vec<u8>) -> Playing {
    let (tx, stop) = mpsc::channel();
    let (done, result) = oneshot::channel();
    let (started, player) = oneshot::channel();
    if crate::voice::is_ogg_opus(&bytes) {
        std::thread::spawn(move || {
            let _ = done.send(play_opus(&bytes, &stop, started));
        });
        return (Control(tx), player, result);
    }
    drop(started);
    std::thread::spawn(move || {
        let _ = done.send(crate::video::play_sound(&bytes, &stop));
    });
    (Control(tx), player, result)
}

/// Play an Ogg Opus file on the default sound output.
fn play_opus(
    bytes: &[u8],
    stop: &mpsc::Receiver<()>,
    started: oneshot::Sender<Player>,
) -> Result<bool> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let audio = crate::voice::decode(bytes)?;
    let device = cpal::default_host()
        .default_output_device()
        .context("No sound output found")?;
    let supported = device.default_output_config()?;
    let config = supported.config();
    let from = usize::from(audio.channels);
    let to = usize::from(config.channels);
    let samples =
        crate::voice::resample(&audio.samples, from, crate::voice::RATE, config.sample_rate);
    // Lay the file's channels over the device's: mono goes to every
    // speaker, stereo to the first two.
    let frames = samples.len() / from;
    let mut out = Vec::with_capacity(frames * to);
    for frame in samples.chunks_exact(from) {
        for c in 0..to {
            out.push(if from == 1 {
                frame[0]
            } else {
                frame.get(c).copied().unwrap_or(0.0)
            });
        }
    }
    let shared = Shared::new(out, config.sample_rate, to);
    let stream = stream(&device, &supported, shared.clone())?;
    stream.play()?;
    let _ = started.send(Player(shared.clone()));
    loop {
        ensure!(!shared.failed(), "Sound output stopped working");
        if shared.finished() && !shared.0.paused.load(Relaxed) {
            // Let the device play what it has buffered.
            std::thread::sleep(Duration::from_millis(250));
            return Ok(true);
        }
        if !matches!(
            stop.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            return Ok(false);
        }
    }
}

/// A short quiet tick, for a message that has gone out. It plays on its own
/// thread, and nothing happens without a sound output.
pub fn tick() {
    use std::sync::atomic::AtomicBool;
    // Messages sent together tick once.
    static TICKING: AtomicBool = AtomicBool::new(false);
    if TICKING.swap(true, Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("wasabi-tick".into())
        .spawn(|| {
            if let Err(e) = play_tick() {
                log::debug!("no tick: {e:#}");
            }
            TICKING.store(false, Relaxed);
        });
    if spawned.is_err() {
        TICKING.store(false, Relaxed);
    }
}

fn play_tick() -> Result<()> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let device = cpal::default_host()
        .default_output_device()
        .context("No sound output found")?;
    let supported = device.default_output_config()?;
    let config = supported.config();
    let channels = usize::from(config.channels);
    let samples = tick_samples(config.sample_rate, channels);
    let shared = Shared::new(samples, config.sample_rate, channels);
    let stream = stream(&device, &supported, shared.clone())?;
    stream.play()?;
    // A device that stalls mustn't keep the thread.
    for _ in 0..40 {
        if shared.finished() || shared.failed() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    // Let the device play what it has buffered.
    std::thread::sleep(Duration::from_millis(200));
    Ok(())
}

/// 60 ms of a soft tone that fades in and dies away, the same in every
/// channel.
fn tick_samples(rate: u32, channels: usize) -> Vec<f32> {
    let frames = rate as usize * 60 / 1000;
    let mut out = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let t = i as f32 / rate as f32;
        let fade_in = (t / 0.004).min(1.);
        let fade_out = 1. - i as f32 / frames as f32;
        let sample =
            (t * 1400. * std::f32::consts::TAU).sin() * 0.12 * fade_in * fade_out * fade_out;
        out.extend(std::iter::repeat_n(sample, channels));
    }
    out
}

/// An output stream in whichever sample format the device wants.
fn stream(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    shared: Shared,
) -> Result<cpal::Stream> {
    let config = supported.config();
    match supported.sample_format() {
        cpal::SampleFormat::F32 => output::<f32>(device, config, shared),
        cpal::SampleFormat::I16 => output::<i16>(device, config, shared),
        cpal::SampleFormat::I32 => output::<i32>(device, config, shared),
        cpal::SampleFormat::U16 => output::<u16>(device, config, shared),
        other => anyhow::bail!("Sound output format {other} isn't supported"),
    }
}

/// Audio handed to the device's thread, and how far it has got.
#[derive(Clone)]
struct Shared(std::sync::Arc<SharedInner>);

struct SharedInner {
    samples: Vec<f32>,
    rate: u32,
    channels: usize,
    at: std::sync::atomic::AtomicUsize,
    paused: std::sync::atomic::AtomicBool,
    failed: std::sync::atomic::AtomicBool,
    /// Speed in halves: 2 is 1×, 3 is 1.5×, 4 is 2×.
    speed: std::sync::atomic::AtomicU8,
}

impl Shared {
    fn new(samples: Vec<f32>, rate: u32, channels: usize) -> Self {
        Self(std::sync::Arc::new(SharedInner {
            samples,
            rate,
            channels,
            at: Default::default(),
            paused: Default::default(),
            failed: Default::default(),
            speed: std::sync::atomic::AtomicU8::new(2),
        }))
    }

    fn finished(&self) -> bool {
        self.0.at.load(std::sync::atomic::Ordering::Relaxed) >= self.0.samples.len()
    }

    fn failed(&self) -> bool {
        self.0.failed.load(std::sync::atomic::Ordering::Relaxed)
    }
}

fn output<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    shared: Shared,
) -> Result<cpal::Stream> {
    use cpal::traits::DeviceTrait;
    use std::sync::atomic::Ordering;
    let failed = shared.clone();
    let channels = shared.0.channels.max(1);
    let mut stretcher = crate::stretch::Stretcher::new(channels);
    // Stretched sound made but not yet played, and where in the original
    // the next piece should come from if nobody has seeked meanwhile.
    let mut pending: Vec<f32> = Vec::with_capacity(4 * crate::stretch::Stretcher::hop() * channels);
    let mut expected: Option<usize> = None;
    Ok(device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            if shared.0.paused.load(Ordering::Relaxed) {
                out.fill(T::from_sample(0.0));
                return;
            }
            let halves = shared.0.speed.load(Ordering::Relaxed) as usize;
            if halves <= 2 {
                // Normal speed plays the samples as they are.
                pending.clear();
                expected = None;
                let at = shared.0.at.fetch_add(out.len(), Ordering::Relaxed);
                for (i, slot) in out.iter_mut().enumerate() {
                    let sample = shared.0.samples.get(at + i).copied().unwrap_or(0.0);
                    *slot = T::from_sample(sample);
                }
                return;
            }
            // Faster: each piece of output covers more of the original, so
            // the position (in original samples) moves on by more.
            let hop = crate::stretch::Stretcher::hop();
            let advance = hop * halves / 2 * channels;
            while pending.len() < out.len() {
                let at = shared.0.at.fetch_add(advance, Ordering::Relaxed);
                if expected != Some(at) {
                    // A seek, or coming back from 1×: start afresh.
                    stretcher.reset();
                }
                expected = Some(at + advance);
                stretcher.next(&shared.0.samples, at / channels, &mut pending);
            }
            let n = out.len();
            for (slot, sample) in out.iter_mut().zip(pending.drain(..n)) {
                *slot = T::from_sample(sample);
            }
        },
        move |e| {
            log::warn!("sound output: {e}");
            failed.0.failed.store(true, Ordering::Relaxed);
        },
        None,
    )?)
}

/// Save atomically beside the destination. An existing file is never replaced.
pub fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("Invalid path")?)?;
    tmp.write_all(bytes)?;
    tmp.persist_noclobber(path)
        .context("Choose a new file name")?;
    #[cfg(windows)]
    mark_downloaded(path);
    Ok(())
}

/// Mark a file as from the internet, as browsers do, so that Windows asks
/// before running what someone else sent.
#[cfg(windows)]
fn mark_downloaded(path: &Path) {
    let mut mark = path.as_os_str().to_owned();
    mark.push(":Zone.Identifier");
    // Only NTFS can carry the mark.
    if let Err(e) = std::fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n") {
        log::warn!("could not mark a saved file as downloaded: {e}");
    }
}

/// What the files made for the system's player start with.
const PLAYING: &str = if cfg!(target_os = "linux") {
    ".tmp"
} else {
    "playing-"
};

/// The system player needs a path. Keep one private copy while the chat
/// is open and drop it on navigation. Only an MP4, under that name, is ever
/// handed to another program: nothing someone sent is opened as itself.
pub fn system_video(account: &Path, bytes: &[u8]) -> Result<tempfile::TempPath> {
    ensure!(
        bytes.get(4..8) == Some(b"ftyp"),
        "Save this video to open its format manually"
    );
    let mut tmp = tempfile::Builder::new()
        .prefix(PLAYING)
        .suffix(".mp4")
        .tempfile_in(account)?;
    tmp.write_all(bytes)?;
    // Closed first: Windows players won't open a file that's open for writing.
    let tmp = tmp.into_temp_path();
    open_in_player(&tmp)?;
    Ok(tmp)
}

#[cfg(target_os = "linux")]
fn open_in_player(path: &Path) -> Result<()> {
    use std::process::{Command, Stdio};
    let status = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .status()?;
    ensure!(status.success(), "Could not open the system video player");
    Ok(())
}

/// Asked of the system itself, never through a command line.
#[cfg(not(target_os = "linux"))]
fn open_in_player(path: &Path) -> Result<()> {
    rune::open_path(path).context("Could not open the system video player")
}

/// Delete the player's copies left by a crash, or by a player that still had
/// one open when it was dropped.
#[cfg(not(target_os = "linux"))]
pub fn sweep(account: &Path) {
    let Ok(files) = std::fs::read_dir(account) else {
        return;
    };
    for entry in files.flatten() {
        if entry.file_name().to_string_lossy().starts_with(PLAYING) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub fn filename(input: &str) -> String {
    let leaf = input.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = leaf
        .chars()
        .filter(|c| !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        .take(120)
        .collect();
    let name = cleaned.trim_matches(['.', ' ']);
    if name.is_empty() {
        return "attachment".into();
    }
    #[cfg(windows)]
    let name = windows_name(name);
    #[cfg(not(windows))]
    let name = name.to_owned();
    name
}

/// Windows takes some names for devices and some characters for other
/// things: `a.txt:b` would write a hidden stream of `a.txt`.
#[cfg(any(windows, test))]
fn windows_name(name: &str) -> String {
    let name = name.replace(['<', '>', ':', '"', '|', '?', '*'], "_");
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let device = ["con", "prn", "aux", "nul", "conin$", "conout$"]
        .iter()
        .any(|d| stem.eq_ignore_ascii_case(d))
        || matches!(
            stem.to_ascii_lowercase().as_str().split_at_checked(3),
            Some((
                "com" | "lpt",
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"
            ))
        );
    if device { format!("_{name}") } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_windows_would_misread_are_changed() {
        assert_eq!(windows_name("a.txt:b?.exe"), "a.txt_b_.exe");
        assert_eq!(windows_name("NUL.pdf"), "_NUL.pdf");
        assert_eq!(windows_name("com1"), "_com1");
        assert_eq!(windows_name("common.txt"), "common.txt");
    }

    #[test]
    fn names_stay_local_and_saves_do_not_overwrite() {
        assert_eq!(filename("../../etc/../a\\b\u{202e}.txt"), "b.txt");
        assert_eq!(filename(".."), "attachment");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test");
        save(&path, b"first").unwrap();
        assert!(save(&path, b"second").is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"first");
        assert!(system_video(dir.path(), b"not a video").is_err());
    }
}

/// The longest voice note: five minutes.
const MAX_SECONDS: usize = 5 * 60;

/// Record from the default microphone until stopped (or five minutes),
/// then make a voice note of it. Dropping the result discards it.
pub fn record() -> (Control, oneshot::Receiver<Result<crate::media::Attachment>>) {
    let (tx, stop) = mpsc::channel();
    let (done, result) = oneshot::channel();
    std::thread::spawn(move || {
        let result = capture(&stop).and_then(|(samples, rate)| {
            ensure!(!done.is_closed(), "Recording discarded");
            encode(&crate::voice::resample(
                &samples,
                1,
                rate,
                crate::voice::RATE,
            ))
        });
        let _ = done.send(result);
    });
    (Control(tx), result)
}

/// Mono samples from the microphone, at its own rate, until told to stop.
fn capture(stop: &mpsc::Receiver<()>) -> Result<(Vec<f32>, u32)> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let device = cpal::default_host()
        .default_input_device()
        .context("No microphone found")?;
    let supported = device.default_input_config()?;
    let config = supported.config();
    let rate = config.sample_rate;
    let limit = MAX_SECONDS * rate as usize;
    let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::<f32>::with_capacity(
        rate as usize * 30,
    )));
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => input::<f32>(&device, config, &heard, &failed, limit),
        cpal::SampleFormat::I16 => input::<i16>(&device, config, &heard, &failed, limit),
        cpal::SampleFormat::I32 => input::<i32>(&device, config, &heard, &failed, limit),
        cpal::SampleFormat::U16 => input::<u16>(&device, config, &heard, &failed, limit),
        other => anyhow::bail!("Microphone format {other} isn't supported"),
    }?;
    stream.play()?;
    loop {
        ensure!(
            !failed.load(std::sync::atomic::Ordering::Relaxed),
            "The microphone stopped working"
        );
        let full = heard.lock().map(|h| h.len() >= limit).unwrap_or(true);
        if full
            || !matches!(
                stop.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            )
        {
            break;
        }
    }
    drop(stream);
    let samples = std::mem::take(
        &mut *heard
            .lock()
            .map_err(|_| anyhow::anyhow!("Recorder failed"))?,
    );
    Ok((samples, rate))
}

fn input<T: cpal::SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    heard: &std::sync::Arc<std::sync::Mutex<Vec<f32>>>,
    failed: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    limit: usize,
) -> Result<cpal::Stream>
where
    f32: cpal::FromSample<T>,
{
    use cpal::traits::DeviceTrait;
    let channels = usize::from(config.channels).max(1);
    let (heard, failed) = (heard.clone(), failed.clone());
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| {
            let Ok(mut heard) = heard.lock() else { return };
            // Every channel mixed into one.
            for frame in data.chunks_exact(channels) {
                if heard.len() >= limit {
                    break;
                }
                let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
                heard.push(sum / channels as f32);
            }
        },
        move |e| {
            log::warn!("microphone: {e}");
            failed.store(true, std::sync::atomic::Ordering::Relaxed);
        },
        None,
    )?)
}

/// A voice note from mono samples at 48 kHz, with its length and the
/// waveform WhatsApp shows.
fn encode(samples: &[f32]) -> Result<crate::media::Attachment> {
    use crate::media::{Attachment, Payload};
    let rate = crate::voice::RATE as usize;
    ensure!(samples.len() >= rate / 3, "Recording too short");
    let seconds = samples.len().div_ceil(rate) as u32;
    let mut waveform = vec![0u8; 64];
    for (i, s) in samples.iter().enumerate() {
        let height = (s.abs() * 256.0).min(255.0) as u8;
        let slot = &mut waveform[i * 64 / samples.len()];
        *slot = (*slot).max(height);
    }
    Ok(Attachment {
        bytes: crate::voice::encode(samples)?,
        payload: Payload::Voice { seconds, waveform },
    })
}

#[cfg(test)]
mod voice_tests {
    use super::*;
    #[test]
    fn the_tick_is_short_and_quiet() {
        let samples = tick_samples(48_000, 2);
        assert_eq!(samples.len(), 2880 * 2);
        assert!(samples.iter().all(|s| s.abs() <= 0.12));
        assert!(samples.iter().any(|s| s.abs() > 0.05));
        // No click at either end.
        assert_eq!(samples[0], 0.);
        assert!(samples[samples.len() - 1].abs() < 0.001);
    }

    #[test]
    fn too_short_is_rejected() {
        assert!(encode(&[0.0; 100]).is_err());
    }

    #[test]
    fn a_recording_becomes_a_voice_note_with_its_waveform() {
        let mut samples = vec![0.0; crate::voice::RATE as usize];
        samples[0] = 0.25;
        let note = encode(&samples).unwrap();
        assert!(crate::voice::is_ogg_opus(&note.bytes));
        let crate::media::Payload::Voice { seconds, waveform } = note.payload else {
            panic!()
        };
        assert_eq!(seconds, 1);
        assert_eq!(waveform.len(), 64);
        assert!(waveform[0] > 0 && waveform[1..].iter().all(|v| *v == 0));
    }
}
