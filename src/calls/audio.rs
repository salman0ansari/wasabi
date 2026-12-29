//! A call's microphone and speaker, and the ringing sounds. The library takes
//! and gives 16 kHz mono; devices run at whatever they like, so sound is
//! resampled as it streams. Nothing is ever queued for long: when one side
//! falls behind, the oldest sound goes.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
// Only for its channels, which the library's ports are made of.
use whatsapp_rust::async_channel::{self, Receiver, Sender};

use super::voice::{BLOCK, Cleaner, NoiseLevel, Played};

/// The rate calls carry.
pub const RATE: u32 = 16_000;
/// A microphone frame: 60 ms, exactly, as the library wants them.
pub const MIC_FRAME: usize = 960;
/// Microphone frames that may wait to be sent.
const MIC_QUEUE: usize = 4;
/// Speaker slices (20 ms each) that may wait for the device.
const SPEAKER_QUEUE: usize = 16;
/// Sound waiting beyond this is cut down to [`KEPT`].
const MOST: usize = RATE as usize / 5;
const KEPT: usize = RATE as usize / 10;
/// Gathered before playing starts again after running dry.
const CUSHION: usize = RATE as usize / 25;
/// Samples told to the microphone's side at once: 4 ms.
const HANDED: usize = 64;
/// How long to leave a failed device before trying it again.
const RETRY: Duration = Duration::from_secs(2);

/// Changes one rate into another as the sound arrives, keeping its place
/// between calls so nothing clicks and nothing drifts.
pub struct Resampler {
    from: u64,
    to: u64,
    /// How far the next sample out is past `previous`, in 1/`to` of a sample.
    phase: u64,
    previous: Option<f32>,
    /// Takes out what the lower rate can't hold, when going down.
    low_pass: Option<[Biquad; 2]>,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let (from, to) = (u64::from(from.max(1)), u64::from(to.max(1)));
        let low_pass = (from > to).then(|| {
            let filter = Biquad::low_pass(to as f32 * 0.45, from as f32);
            [filter, filter]
        });
        Self {
            from,
            to,
            phase: 0,
            previous: None,
            low_pass,
        }
    }

    pub fn push(&mut self, mut sample: f32, mut out: impl FnMut(f32)) {
        if let Some(filters) = &mut self.low_pass {
            for filter in filters {
                sample = filter.run(sample);
            }
        }
        let Some(previous) = self.previous.replace(sample) else {
            return;
        };
        while self.phase < self.to {
            let t = self.phase as f32 / self.to as f32;
            out(previous + (sample - previous) * t);
            self.phase += self.from;
        }
        self.phase -= self.to;
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn low_pass(cutoff: f32, rate: f32) -> Self {
        let w = std::f32::consts::TAU * cutoff / rate;
        let (sin, cos) = w.sin_cos();
        let alpha = sin * std::f32::consts::FRAC_1_SQRT_2;
        let a0 = 1. + alpha;
        let b = (1. - cos) / a0;
        Self {
            b: [b / 2., b, b / 2.],
            a: [-2. * cos / a0, (1. - alpha) / a0],
            z: [0.; 2],
        }
    }

    fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// Whether echo is taken out of what the microphone hears, and how much
/// noise, as its place in [`NoiseLevel::ALL`].
static ECHOLESS: AtomicBool = AtomicBool::new(true);
static NOISE: AtomicU8 = AtomicU8::new(2);

/// Heard at once, also by a call under way.
pub fn set_cleaning(echoless: bool, noise: NoiseLevel) {
    ECHOLESS.store(echoless, Ordering::Relaxed);
    let place = NoiseLevel::ALL.iter().position(|l| *l == noise);
    NOISE.store(place.unwrap_or(2) as u8, Ordering::Relaxed);
}

fn noise_level() -> NoiseLevel {
    let place = usize::from(NOISE.load(Ordering::Relaxed));
    NoiseLevel::ALL.get(place).copied().unwrap_or_default()
}

/// What the two devices of a call tell each other, and who is heard.
#[derive(Default)]
pub struct Voices {
    played: Mutex<Played>,
    ours: AtomicBool,
    theirs: AtomicBool,
}

impl Voices {
    fn played(&self) -> MutexGuard<'_, Played> {
        self.played.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the microphone hears someone speak, muted or not.
    pub fn ours(&self) -> bool {
        self.ours.load(Ordering::Relaxed)
    }

    /// Whether the call gives any sound.
    pub fn theirs(&self) -> bool {
        self.theirs.load(Ordering::Relaxed)
    }
}

/// Microphone sound on its way to the call.
pub struct Capture {
    resampler: Resampler,
    block: Vec<f32>,
    frame: Vec<i16>,
    cleaner: Cleaner,
    voices: Arc<Voices>,
}

impl Capture {
    pub fn new(rate: u32, voices: Arc<Voices>) -> Self {
        Self {
            resampler: Resampler::new(rate, RATE),
            block: Vec::with_capacity(BLOCK),
            frame: Vec::with_capacity(MIC_FRAME),
            cleaner: Cleaner::new(),
            voices,
        }
    }

    /// One mono sample from the device; `full` gets each complete frame.
    pub fn push(&mut self, sample: f32, mut full: impl FnMut(Vec<i16>)) {
        let Self {
            resampler,
            block,
            frame,
            cleaner,
            voices,
        } = self;
        resampler.push(sample, |s| {
            block.push(s);
            if block.len() < BLOCK {
                return;
            }
            let (far, theirs) = {
                let mut played = voices.played();
                (played.take(), played.speaking())
            };
            cleaner.echoless = ECHOLESS.load(Ordering::Relaxed);
            cleaner.noise = noise_level();
            // With neither, the sound goes as it came, and at once.
            let wanted = cleaner.echoless || cleaner.noise != NoiseLevel::Off;
            for (near, far) in block.drain(..).zip(far) {
                let clean = cleaner.push(near, far);
                let s = if wanted { clean } else { near };
                frame.push((s.clamp(-1., 1.) * f32::from(i16::MAX)) as i16);
                if frame.len() == MIC_FRAME {
                    // The library takes each frame for itself.
                    full(std::mem::replace(frame, Vec::with_capacity(MIC_FRAME)));
                }
            }
            voices.ours.store(cleaner.speaking(), Ordering::Relaxed);
            voices.theirs.store(theirs, Ordering::Relaxed);
        });
    }
}

/// The call's sound on its way to the speaker.
pub struct Playout {
    waiting: VecDeque<i16>,
    resampled: VecDeque<f32>,
    resampler: Resampler,
    playing: bool,
}

impl Playout {
    pub fn new(rate: u32) -> Self {
        Self {
            waiting: VecDeque::with_capacity(MOST + RATE as usize / 4),
            // One sample in makes at most this many out.
            resampled: VecDeque::with_capacity((rate / RATE) as usize + 2),
            resampler: Resampler::new(RATE, rate),
            playing: false,
        }
    }

    pub fn feed(&mut self, samples: &[i16]) {
        self.waiting.extend(samples);
        if self.waiting.len() > MOST {
            let old = self.waiting.len() - KEPT;
            self.waiting.drain(..old);
        }
    }

    /// The next sample for the device, silence when there is none.
    pub fn next_sample(&mut self) -> f32 {
        if !self.playing {
            if self.waiting.len() < CUSHION {
                return 0.;
            }
            self.playing = true;
        }
        while self.resampled.is_empty() {
            let Some(sample) = self.waiting.pop_front() else {
                self.playing = false;
                return 0.;
            };
            let resampled = &mut self.resampled;
            self.resampler
                .push(f32::from(sample) / 32768., |s| resampled.push_back(s));
        }
        self.resampled.pop_front().unwrap_or(0.)
    }
}

/// The devices of one call. Dropping it closes them at once.
pub struct Audio {
    stop: mpsc::Sender<()>,
    ended: Arc<AtomicBool>,
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::Relaxed);
        let _ = self.stop.send(());
    }
}

/// A call's sound: the devices, and the ends the library holds.
pub struct Endpoints {
    pub audio: Audio,
    pub microphone: Receiver<Vec<i16>>,
    pub speaker: Sender<Vec<i16>>,
    pub voices: Arc<Voices>,
}

/// Open the default microphone and speaker. `report` hears whether each can
/// be used, at first and whenever that changes; a missing one is tried again,
/// and the call goes on without it.
pub fn start(report: impl Fn(bool, bool) + Send + 'static) -> Endpoints {
    let (mic_tx, microphone) = async_channel::bounded(MIC_QUEUE);
    let (speaker, speaker_rx) = async_channel::bounded(SPEAKER_QUEUE);
    let (stop, stopped) = mpsc::channel();
    let ended = Arc::new(AtomicBool::new(false));
    let flag = ended.clone();
    let voices = Arc::new(Voices::default());
    let heard = voices.clone();
    let spawned = std::thread::Builder::new()
        .name("wasabi-call-audio".into())
        .spawn(move || run(&mic_tx, &speaker_rx, &stopped, &flag, &heard, report));
    if let Err(e) = spawned {
        log::warn!("could not start the call's sound: {e}");
    }
    Endpoints {
        audio: Audio { stop, ended },
        microphone,
        speaker,
        voices,
    }
}

/// Ends with no devices behind them, for tests.
#[cfg(test)]
pub fn silent() -> Endpoints {
    let (stop, _) = mpsc::channel();
    Endpoints {
        audio: Audio {
            stop,
            ended: Arc::default(),
        },
        microphone: async_channel::bounded(MIC_QUEUE).1,
        speaker: async_channel::bounded(SPEAKER_QUEUE).0,
        voices: Arc::default(),
    }
}

/// One side's stream, and when it last failed.
#[derive(Default)]
struct Device {
    stream: Option<cpal::Stream>,
    failed: Arc<AtomicBool>,
    since: Option<Instant>,
}

impl Device {
    fn keep_open(
        &mut self,
        what: &str,
        open: impl FnOnce(Arc<AtomicBool>) -> Result<cpal::Stream>,
    ) {
        if self.stream.is_some() && self.failed.load(Ordering::Relaxed) {
            self.stream = None;
            self.since = Some(Instant::now());
        }
        if self.stream.is_some() || self.since.is_some_and(|at| at.elapsed() < RETRY) {
            return;
        }
        self.failed = Arc::default();
        match open(self.failed.clone()) {
            Ok(stream) => self.stream = Some(stream),
            Err(e) => {
                if self.since.is_none() {
                    log::warn!("call {what}: {e:#}");
                }
                self.since = Some(Instant::now());
            }
        }
    }
}

fn run(
    microphone: &Sender<Vec<i16>>,
    speaker: &Receiver<Vec<i16>>,
    stop: &mpsc::Receiver<()>,
    ended: &Arc<AtomicBool>,
    voices: &Arc<Voices>,
    report: impl Fn(bool, bool),
) {
    let (mut input, mut output) = (Device::default(), Device::default());
    let mut told = (true, true);
    let tick = Duration::from_millis(60);
    let mut silence_at = Instant::now();
    loop {
        input.keep_open("microphone", |failed| {
            open_input(microphone.clone(), ended.clone(), failed, voices.clone())
        });
        output.keep_open("speaker", |failed| {
            open_output(speaker.clone(), ended.clone(), failed, voices.clone())
        });
        let now = (input.stream.is_some(), output.stream.is_some());
        if now != told {
            told = now;
            report(now.0, now.1);
        }
        if input.stream.is_none() {
            // Silence keeps the call's media going without a microphone.
            while silence_at <= Instant::now() {
                let _ = microphone.force_send(vec![0; MIC_FRAME]);
                silence_at += tick;
            }
        } else {
            silence_at = Instant::now();
        }
        if output.stream.is_none() {
            while speaker.try_recv().is_ok() {}
        }
        let wait = if input.stream.is_none() {
            tick
        } else {
            Duration::from_millis(200)
        };
        if !matches!(
            stop.recv_timeout(wait),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            return;
        }
    }
}

/// Whether a stream has to be opened again. A late buffer or a switch of
/// default device leaves it running.
fn broken(kind: cpal::ErrorKind) -> bool {
    use cpal::ErrorKind as E;
    !matches!(kind, E::Xrun | E::DeviceChanged | E::RealtimeDenied)
}

fn open_input(
    frames: Sender<Vec<i16>>,
    ended: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    voices: Arc<Voices>,
) -> Result<cpal::Stream> {
    let device = cpal::default_host()
        .default_input_device()
        .context("No microphone found")?;
    let supported = device.default_input_config()?;
    let config = supported.config();
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => input::<f32>(&device, config, frames, ended, failed, voices),
        cpal::SampleFormat::I16 => input::<i16>(&device, config, frames, ended, failed, voices),
        cpal::SampleFormat::I32 => input::<i32>(&device, config, frames, ended, failed, voices),
        cpal::SampleFormat::U16 => input::<u16>(&device, config, frames, ended, failed, voices),
        other => anyhow::bail!("Microphone format {other} isn't supported"),
    }?;
    stream.play()?;
    Ok(stream)
}

fn input<T: cpal::SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    frames: Sender<Vec<i16>>,
    ended: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    voices: Arc<Voices>,
) -> Result<cpal::Stream>
where
    f32: cpal::FromSample<T>,
{
    let channels = usize::from(config.channels).max(1);
    let mut capture = Capture::new(config.sample_rate, voices);
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| {
            if ended.load(Ordering::Relaxed) {
                return;
            }
            // Every channel mixed into one.
            for frame in data.chunks_exact(channels) {
                let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
                capture.push(sum / channels as f32, |full| {
                    // Drops the oldest frame if the call isn't taking them.
                    let _ = frames.force_send(full);
                });
            }
        },
        move |e| {
            if broken(e.kind()) {
                log::warn!("call microphone: {e}");
                failed.store(true, Ordering::Relaxed);
            }
        },
        None,
    )?)
}

fn open_output(
    slices: Receiver<Vec<i16>>,
    ended: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    voices: Arc<Voices>,
) -> Result<cpal::Stream> {
    let (device, supported) = output_device()?;
    let config = supported.config();
    // What waited while there was no device is stale.
    while slices.try_recv().is_ok() {}
    let mut playout = Playout::new(config.sample_rate);
    // Exactly what the device gets, silence too: the microphone's sound is
    // compared with it by time.
    let mut back = Resampler::new(config.sample_rate, RATE);
    let mut heard = Vec::with_capacity(HANDED);
    let next = move || {
        if ended.load(Ordering::Relaxed) {
            return 0.;
        }
        while let Ok(slice) = slices.try_recv() {
            playout.feed(&slice);
        }
        let sample = playout.next_sample();
        back.push(sample, |s| heard.push(s));
        if heard.len() >= HANDED {
            let mut played = voices.played();
            heard.drain(..).for_each(|s| played.put(s));
        }
        sample
    };
    play_mono(&device, supported.sample_format(), config, next, failed)
}

fn output_device() -> Result<(cpal::Device, cpal::SupportedStreamConfig)> {
    let device = cpal::default_host()
        .default_output_device()
        .context("No sound output found")?;
    let supported = device.default_output_config()?;
    Ok((device, supported))
}

/// Play what `next` gives, one sample per frame, on every channel.
fn play_mono(
    device: &cpal::Device,
    format: cpal::SampleFormat,
    config: cpal::StreamConfig,
    next: impl FnMut() -> f32 + Send + 'static,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream> {
    let stream = match format {
        cpal::SampleFormat::F32 => output::<f32>(device, config, next, failed),
        cpal::SampleFormat::I16 => output::<i16>(device, config, next, failed),
        cpal::SampleFormat::I32 => output::<i32>(device, config, next, failed),
        cpal::SampleFormat::U16 => output::<u16>(device, config, next, failed),
        other => anyhow::bail!("Sound output format {other} isn't supported"),
    }?;
    stream.play()?;
    Ok(stream)
}

fn output<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut next: impl FnMut() -> f32 + Send + 'static,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels).max(1);
    Ok(device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            for frame in out.chunks_mut(channels) {
                frame.fill(T::from_sample(next()));
            }
        },
        move |e| {
            if broken(e.kind()) {
                log::warn!("call speaker: {e}");
                failed.store(true, Ordering::Relaxed);
            }
        },
        None,
    )?)
}

/// A sound heard while a call rings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Someone is calling.
    Ring,
    /// We are calling, and their phone rings.
    Ringback,
}

/// One round of a tone, silence included, to be played over and over.
pub fn tone_cycle(tone: Tone, rate: u32) -> Vec<f32> {
    // Each note: when it starts, how long it lasts, its pitch.
    let (length, loudness, notes): (f32, f32, &[(f32, f32, f32)]) = match tone {
        Tone::Ring => (
            3.0,
            0.18,
            &[
                (0.0, 0.35, 659.25),
                (0.2, 0.35, 783.99),
                (0.4, 0.55, 1046.5),
            ],
        ),
        Tone::Ringback => (4.0, 0.08, &[(0.0, 1.2, 425.0)]),
    };
    let mut samples = vec![0.0f32; (length * rate as f32) as usize];
    for &(start, seconds, pitch) in notes {
        let first = (start * rate as f32) as usize;
        let count = (seconds * rate as f32) as usize;
        for (i, slot) in samples.iter_mut().skip(first).take(count).enumerate() {
            let t = i as f32 / rate as f32;
            // Eased in and out, so nothing clicks.
            let fade = (t / 0.04).min((seconds - t) / 0.12).clamp(0., 1.);
            *slot += (t * pitch * std::f32::consts::TAU).sin() * fade * loudness;
        }
    }
    samples
}

/// A tone sounding. Dropping it silences it at once.
pub struct Sounding {
    _audio: Audio,
}

pub fn sound(tone: Tone) -> Sounding {
    let (stop, stopped) = mpsc::channel::<()>();
    let ended = Arc::new(AtomicBool::new(false));
    let flag = ended.clone();
    let spawned = std::thread::Builder::new()
        .name("wasabi-ring".into())
        .spawn(move || {
            let playing = (|| {
                let (device, supported) = output_device()?;
                let config = supported.config();
                let cycle = tone_cycle(tone, config.sample_rate);
                let mut at = 0;
                let next = move || {
                    if flag.load(Ordering::Relaxed) {
                        return 0.;
                    }
                    let sample = cycle.get(at).copied().unwrap_or(0.);
                    at = (at + 1) % cycle.len().max(1);
                    sample
                };
                play_mono(
                    &device,
                    supported.sample_format(),
                    config,
                    next,
                    Arc::default(),
                )
            })();
            match playing {
                // Held until told to stop.
                Ok(_stream) => {
                    let _ = stopped.recv();
                }
                Err(e) => log::warn!("could not ring: {e:#}"),
            }
        });
    if let Err(e) = spawned {
        log::warn!("could not ring: {e}");
    }
    Sounding {
        _audio: Audio { stop, ended },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resample(from: u32, to: u32, input: &[f32]) -> Vec<f32> {
        let mut r = Resampler::new(from, to);
        let mut out = Vec::new();
        for &s in input {
            r.push(s, |s| out.push(s));
        }
        out
    }

    fn tone_at(rate: u32, pitch: f32, seconds: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .map(|i| (i as f32 * pitch * std::f32::consts::TAU / rate as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn minutes_of_sound_neither_gain_nor_lose_time() {
        for (from, to) in [
            (48_000, RATE),
            (44_100, RATE),
            (8_000, RATE),
            (RATE, 48_000),
            (RATE, 44_100),
            (RATE, RATE),
            (96_000, RATE),
        ] {
            let mut r = Resampler::new(from, to);
            let mut out = 0u64;
            let seconds = 300u64;
            for _ in 0..u64::from(from) * seconds {
                r.push(0.1, |_| out += 1);
            }
            let expected = u64::from(to) * seconds;
            assert!(
                out.abs_diff(expected) <= u64::from(to / from) + 1,
                "{from} to {to}: {out} of {expected}"
            );
        }
    }

    #[test]
    fn a_tone_keeps_its_shape_across_any_chunking() {
        let input = tone_at(44_100, 440., 0.5);
        let whole = resample(44_100, RATE, &input);
        let mut r = Resampler::new(44_100, RATE);
        let mut pieces = Vec::new();
        for chunk in input.chunks(137) {
            for &s in chunk {
                r.push(s, |s| pieces.push(s));
            }
        }
        assert_eq!(whole, pieces);
        // No jumps: a 440 Hz wave at 16 kHz moves less than 0.09 a sample.
        assert!(whole.windows(2).all(|w| (w[1] - w[0]).abs() < 0.1));
        let loud = |s: &[f32]| (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt();
        assert!((loud(&whole[1000..]) - loud(&input)).abs() < 0.02);
    }

    #[test]
    fn going_down_takes_out_what_cannot_be_held() {
        let out = resample(48_000, RATE, &tone_at(48_000, 15_000., 0.2));
        assert!(out[200..].iter().all(|s| s.abs() < 0.08));
    }

    #[test]
    fn the_microphone_comes_out_in_exact_frames() {
        // A tone: a steady pressure would be taken for noise.
        let sound = tone_at(48_000, 440., 1.);
        let mut capture = Capture::new(48_000, Arc::default());
        let mut frames = Vec::new();
        // One second, in device chunks of an awkward size.
        for chunk in sound.chunks(1234) {
            for &s in chunk {
                capture.push(s, |f| frames.push(f));
            }
        }
        assert_eq!(frames.len(), RATE as usize / MIC_FRAME);
        assert!(frames.iter().all(|f| f.len() == MIC_FRAME));
        let loudest = frames[1].iter().map(|s| s.abs()).max().unwrap();
        assert!((14_000..18_000).contains(&loudest), "{loudest}");
    }

    #[test]
    fn the_speaker_drops_the_oldest_rather_than_fall_behind() {
        let mut playout = Playout::new(RATE);
        assert_eq!(playout.next_sample(), 0.);
        for i in 0..100i16 {
            playout.feed(&[i * 100; 320]);
        }
        assert!(playout.waiting.len() <= MOST);
        let first = playout.next_sample();
        assert!(first > f32::from(80i16 * 100) / 32768., "{first}");
    }

    #[test]
    fn the_speaker_waits_for_a_little_sound_and_plays_all_of_it() {
        let mut playout = Playout::new(48_000);
        playout.feed(&[16_384; 320]);
        assert_eq!(playout.next_sample(), 0.);
        playout.feed(&[16_384; 320]);
        let heard = (0..3000).filter(|_| playout.next_sample() > 0.).count();
        // 40 ms at 48 kHz, less the first sample's worth.
        assert!((1900..=1920).contains(&heard), "{heard}");
    }

    #[test]
    fn tones_are_gentle_and_end_quietly() {
        for tone in [Tone::Ring, Tone::Ringback] {
            let cycle = tone_cycle(tone, 48_000);
            assert!(cycle.len() >= 48_000 * 3);
            assert!(cycle.iter().all(|s| s.abs() < 0.5));
            assert_eq!((cycle[0], *cycle.last().unwrap()), (0., 0.));
        }
    }
}
