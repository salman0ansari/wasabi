//! Cleans the microphone's sound before it is sent: takes out what our own
//! speaker played into it, then steady noise. Sound in, sound out: no devices
//! here, so all of it can be tested on made-up rooms.
//!
//! The echo is learned by an adaptive filter in the frequency domain, one
//! short filter per block of delay. What it leaves is turned down together
//! with the noise.

use std::collections::VecDeque;
use std::f32::consts::{PI, TAU};

/// Samples handled at once: 16 ms.
pub const BLOCK: usize = 256;
const SIZE: usize = BLOCK * 2;
/// Frequencies of a transform of real sound.
const BINS: usize = BLOCK + 1;
/// Blocks of delay the filter covers: 480 ms, the devices' own delay and the
/// room's together.
const TAPS: usize = 30;
/// Blocks between two updates that keep one part of the filter in shape.
const TIDY: usize = 4;
/// How far off the filter is thought to be at first.
const UNSURE: f32 = 1.;
/// Never surer than this: one faint word must not settle what it learns.
const NEVER_SURE: f32 = 0.003;
/// How much of a room stays as it was from one block to the next.
const STAYS: f32 = 0.995;
/// How slowly the measure of what isn't echo changes.
const KEEP: f32 = 0.8;
/// How slowly it is judged whether the filter helps (about 2 s).
const JUDGE: f32 = 0.992;
/// The least a frequency is turned down to: for noise, and for echo.
const NOISE_FLOOR: f32 = 0.12;
const ECHO_FLOOR: f32 = 0.01;
/// The quietest sound is looked for in spans of this many blocks (0.8 s).
const SPAN: usize = 50;
const SPANS: usize = 4;
/// A voice fainter than this isn't one: about -50 dB.
const FAINT: f32 = 0.5;
/// Blocks someone still counts as speaking for after a pause (0.4 s).
const HANG: u32 = 25;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Complex {
    re: f32,
    im: f32,
}

impl Complex {
    fn add(self, o: Self) -> Self {
        Self {
            re: self.re + o.re,
            im: self.im + o.im,
        }
    }

    fn sub(self, o: Self) -> Self {
        Self {
            re: self.re - o.re,
            im: self.im - o.im,
        }
    }

    fn mul(self, o: Self) -> Self {
        Self {
            re: self.re * o.re - self.im * o.im,
            im: self.re * o.im + self.im * o.re,
        }
    }

    fn conj(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }

    fn scale(self, by: f32) -> Self {
        Self {
            re: self.re * by,
            im: self.im * by,
        }
    }

    fn power(self) -> f32 {
        self.re * self.re + self.im * self.im
    }
}

type Spectrum = [Complex; BINS];
const NOTHING: Spectrum = [Complex { re: 0., im: 0. }; BINS];

/// The Fourier transform of [`SIZE`] real samples, and back.
struct Transform {
    turns: [Complex; SIZE / 2],
    work: [Complex; SIZE],
}

impl Transform {
    fn new() -> Self {
        Self {
            turns: std::array::from_fn(|i| {
                let (im, re) = (-TAU * i as f32 / SIZE as f32).sin_cos();
                Complex { re, im }
            }),
            work: [Complex::default(); SIZE],
        }
    }

    fn run(&mut self) {
        let work = &mut self.work;
        let shift = usize::BITS - SIZE.trailing_zeros();
        for i in 0..SIZE {
            let j = i.reverse_bits() >> shift;
            if i < j {
                work.swap(i, j);
            }
        }
        let mut half = 1;
        while half < SIZE {
            let stride = SIZE / 2 / half;
            for pair in work.chunks_exact_mut(half * 2) {
                let (low, high) = pair.split_at_mut(half);
                for (i, (a, b)) in low.iter_mut().zip(high).enumerate() {
                    let turned = b.mul(self.turns[i * stride]);
                    (*a, *b) = (a.add(turned), a.sub(turned));
                }
            }
            half *= 2;
        }
    }

    fn forward(&mut self, samples: impl Iterator<Item = f32>) -> Spectrum {
        self.work.fill(Complex::default());
        for (slot, re) in self.work.iter_mut().zip(samples) {
            slot.re = re;
        }
        self.run();
        std::array::from_fn(|i| self.work[i])
    }

    fn back(&mut self, spectrum: &Spectrum) -> [f32; SIZE] {
        // Turned around on the way in, so the same steps go backwards.
        for (i, slot) in self.work.iter_mut().enumerate() {
            *slot = if i < BINS {
                spectrum[i].conj()
            } else {
                spectrum[SIZE - i]
            };
        }
        self.run();
        std::array::from_fn(|i| self.work[i].re / SIZE as f32)
    }
}

/// Takes the far sound out of the near: a Kalman filter per frequency and
/// block of delay. It weighs what is new by how unsure it is of what it knows
/// against how much else is heard, so it learns fast from the far side alone
/// and hardly at all while we talk over it.
struct Echo {
    /// The far sound's last blocks as spectra, the newest at `at`.
    far: Vec<Spectrum>,
    at: usize,
    last: [f32; BLOCK],
    filter: Vec<Spectrum>,
    /// How far off each part of the filter may be.
    unsure: Vec<[f32; BINS]>,
    /// The power of what isn't echo.
    other: [f32; BINS],
    /// The sound before and after, averaged over a while.
    before: f32,
    after: f32,
    round: usize,
}

impl Echo {
    fn new() -> Self {
        Self {
            far: vec![NOTHING; TAPS],
            at: 0,
            last: [0.; BLOCK],
            filter: vec![NOTHING; TAPS],
            unsure: vec![[UNSURE; BINS]; TAPS],
            other: [0.; BINS],
            before: 0.,
            after: 0.,
            round: 0,
        }
    }

    /// The far sound as it was `tap` blocks ago.
    fn ago(&self, tap: usize) -> &Spectrum {
        &self.far[(self.at + TAPS - tap) % TAPS]
    }

    /// What is left of `near`, and the echo that was taken out.
    fn run(
        &mut self,
        near: &[f32; BLOCK],
        far: &[f32; BLOCK],
        fft: &mut Transform,
    ) -> ([f32; BLOCK], [f32; BLOCK]) {
        self.at = (self.at + 1) % TAPS;
        self.far[self.at] = fft.forward(self.last.iter().chain(far).copied());
        self.last = *far;

        let mut sum = NOTHING;
        for (tap, part) in self.filter.iter().enumerate() {
            for ((s, w), x) in sum.iter_mut().zip(part).zip(self.ago(tap)) {
                *s = s.add(w.mul(*x));
            }
        }
        let whole = fft.back(&sum);
        let guess: [f32; BLOCK] = std::array::from_fn(|i| whole[BLOCK + i]);
        let left: [f32; BLOCK] = std::array::from_fn(|i| near[i] - guess[i]);
        self.learn(&left, fft);

        // Judged over a while: in the pauses between words, what is left is
        // often a little more than was there.
        self.before = self.before * JUDGE + energy(near);
        self.after = self.after * JUDGE + energy(&left);
        if self.after > self.before * 2. {
            // It fits some other room: start over.
            *self = Self {
                far: std::mem::take(&mut self.far),
                at: self.at,
                last: self.last,
                ..Self::new()
            };
            return (*near, guess);
        }
        (left, guess)
    }

    fn learn(&mut self, left: &[f32; BLOCK], fft: &mut Transform) {
        let silence = std::iter::repeat_n(0., BLOCK);
        let error = fft.forward(silence.chain(left.iter().copied()));
        let mut all = [0f32; BINS];
        for (tap, unsure) in self.unsure.iter().enumerate() {
            for ((a, u), x) in all.iter_mut().zip(unsure).zip(self.ago(tap)) {
                *a += u * x.power();
            }
        }
        for ((a, o), e) in all.iter_mut().zip(&mut self.other).zip(&error) {
            *o = *o * KEEP + e.power() * (1. - KEEP);
            *a = 1. / (*a + *o + 1e-6);
        }
        for tap in 0..TAPS {
            let far = &self.far[(self.at + TAPS - tap) % TAPS];
            let (part, unsure) = (&mut self.filter[tap], &mut self.unsure[tap]);
            for bin in 0..BINS {
                let weight = unsure[bin] * all[bin];
                let step = far[bin].conj().mul(error[bin]).scale(weight);
                part[bin] = part[bin].add(step);
                // Only half of what is transformed is sound.
                let still = 1. - 0.5 * weight * far[bin].power();
                let changed = (1. - STAYS) * part[bin].power();
                unsure[bin] = (STAYS * still * unsure[bin] + changed).max(NEVER_SURE);
            }
            // Past a block the filter would wrap around.
            if tap % TIDY == self.round % TIDY {
                let short = fft.back(part);
                *part = fft.forward(short[..BLOCK].iter().copied());
            }
        }
        self.round += 1;
    }
}

/// The steady noise per frequency: the quietest it has been lately.
struct Noise {
    smooth: [f32; BINS],
    lows: [[f32; BINS]; SPANS],
    span: usize,
    blocks: usize,
}

impl Noise {
    fn new() -> Self {
        Self {
            smooth: [0.; BINS],
            lows: [[f32::MAX; BINS]; SPANS],
            span: 0,
            blocks: 0,
        }
    }

    fn follow(&mut self, power: &[f32; BINS]) {
        if self.blocks == 0 {
            self.span = (self.span + 1) % SPANS;
            self.lows[self.span] = [f32::MAX; BINS];
        }
        self.blocks = (self.blocks + 1) % SPAN;
        let lows = &mut self.lows[self.span];
        for ((s, low), p) in self.smooth.iter_mut().zip(lows).zip(power) {
            *s = *s * 0.9 + p * 0.1;
            *low = low.min(*s);
        }
    }

    fn at(&self, bin: usize) -> f32 {
        let low = self.lows.iter().map(|l| l[bin]).fold(f32::MAX, f32::min);
        // The lowest of many is below the usual.
        low * 2.
    }
}

/// How much of the noise around us is taken out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoiseLevel {
    Off,
    /// Leaves some of the room, for the most natural voice.
    Low,
    #[default]
    Standard,
    /// For a loud place; a voice may sound thinner.
    High,
}

impl NoiseLevel {
    pub const ALL: [NoiseLevel; 4] = [Self::Off, Self::Low, Self::Standard, Self::High];

    /// How far a frequency is turned down that `gain` was worked out for.
    fn apply(self, gain: f32) -> f32 {
        match self {
            Self::Off => 1.,
            Self::Low => gain.max(0.4),
            Self::Standard => gain,
            Self::High => gain * gain.sqrt(),
        }
    }
}

/// Turns down what is noise or left-over echo, frequency by frequency.
struct Quieten {
    window: [f32; SIZE],
    sound: [f32; BLOCK],
    echo: [f32; BLOCK],
    tail: [f32; BLOCK],
    noise: Noise,
    /// What came through last time, per frequency.
    through: [f32; BINS],
    /// How much of the echo the filter leaves: its power against the guess's.
    both: f32,
    guessed: f32,
    speaking: u32,
}

impl Quieten {
    fn new() -> Self {
        Self {
            // Applied twice, the overlapping halves add up to one.
            window: std::array::from_fn(|i| (PI * (i as f32 + 0.5) / SIZE as f32).sin()),
            sound: [0.; BLOCK],
            echo: [0.; BLOCK],
            tail: [0.; BLOCK],
            noise: Noise::new(),
            through: [0.; BINS],
            both: 0.,
            guessed: 0.,
            speaking: 0,
        }
    }

    fn windowed(&self, old: &[f32; BLOCK], new: &[f32; BLOCK], fft: &mut Transform) -> Spectrum {
        let whole = old.iter().chain(new).zip(&self.window);
        fft.forward(whole.map(|(s, w)| s * w))
    }

    /// Gives the block before the one put in.
    fn run(
        &mut self,
        sound: &[f32; BLOCK],
        echo: &[f32; BLOCK],
        level: NoiseLevel,
        fft: &mut Transform,
    ) -> [f32; BLOCK] {
        let mut spectrum = self.windowed(&self.sound, sound, fft);
        let guess = self.windowed(&self.echo, echo, fft).map(Complex::power);
        (self.sound, self.echo) = (*sound, *echo);
        let power = spectrum.map(Complex::power);
        self.noise.follow(&power);

        let left = self.left_over(&power, &guess);
        let (mut voice, mut rest, mut far) = (0., 0., 0.);
        for (bin, value) in spectrum.iter_mut().enumerate() {
            let noise = self.noise.at(bin);
            let echo = guess[bin] * left;
            let unwanted = noise + echo + 1e-9;
            let floor = if echo > noise {
                ECHO_FLOOR
            } else {
                NOISE_FLOOR
            };
            // Mostly by what came through a moment ago, so that single
            // frequencies don't twitter in what is only noise.
            let clear = (power[bin] - unwanted).max(0.);
            let ratio = (0.94 * self.through[bin] + 0.06 * clear) / unwanted;
            let gain = (ratio / (1. + ratio)).max(floor);
            self.through[bin] = power[bin] * gain * gain;
            // What is mostly echo goes whatever the level.
            let share = echo / unwanted;
            *value = value.scale(gain * share + level.apply(gain) * (1. - share));
            // Where voices are: 200 Hz to 4 kHz.
            if (6..=128).contains(&bin) {
                voice += self.through[bin];
                rest += noise + echo;
                far += guess[bin];
            }
        }
        let loud = voice > rest * 2. && voice > far * 0.25 && voice > FAINT;
        self.speaking = if loud {
            HANG
        } else {
            self.speaking.saturating_sub(1)
        };

        let whole = fft.back(&spectrum);
        let out = std::array::from_fn(|i| self.tail[i] + whole[i] * self.window[i]);
        self.tail = std::array::from_fn(|i| whole[BLOCK + i] * self.window[BLOCK + i]);
        out
    }

    /// How much of the guessed echo is still in the sound: where the two rise
    /// and fall together.
    fn left_over(&mut self, power: &[f32; BINS], guess: &[f32; BINS]) -> f32 {
        let far: f32 = guess.iter().sum();
        if far < 1e-4 {
            return 0.;
        }
        let both: f32 = power.iter().zip(guess).map(|(p, g)| p.min(*g) * g).sum();
        let guessed: f32 = guess.iter().map(|g| g * g).sum();
        // Slow to believe there is more, so that our own voice isn't taken
        // for it.
        let keep = if both * self.guessed > self.both * guessed {
            0.98
        } else {
            0.9
        };
        self.both = self.both * keep + both * (1. - keep);
        self.guessed = self.guessed * keep + guessed * (1. - keep);
        // Twice what it seems: better too little of an echo than a bit of it.
        (self.both / (self.guessed + 1e-9) * 2.).clamp(0.02, 1.)
    }
}

fn energy(samples: &[f32]) -> f32 {
    samples.iter().map(|s| s * s).sum()
}

/// The sound our speaker was given lately, for the microphone to be compared
/// with. The two devices ask at their own moments: what counts is that sound
/// is taken as fast as it is put in, a little of it always waiting.
#[derive(Default)]
pub struct Played {
    waiting: VecDeque<f32>,
    /// The least that was waiting since `since` blocks ago.
    least: usize,
    since: usize,
    started: bool,
    speaking: u32,
}

/// The most that waits: more means that nobody takes it.
const WAITING: usize = 8000;
/// Blocks between two looks at how much waits: 8 s.
const LOOK: usize = 500;
/// More than this always waiting makes the filter's reach shorter.
const SLACK: usize = 640;

impl Played {
    pub fn put(&mut self, sample: f32) {
        self.waiting.push_back(sample);
        if self.waiting.len() > WAITING {
            self.waiting.pop_front();
        }
    }

    pub fn take(&mut self) -> [f32; BLOCK] {
        if !std::mem::replace(&mut self.started, true) {
            let old = self.waiting.len().saturating_sub(BLOCK);
            self.waiting.drain(..old);
        }
        // Where it falls short, silence: all after it comes that much later,
        // and enough waits from then on.
        let block = std::array::from_fn(|_| self.waiting.pop_front().unwrap_or(0.));
        self.least = self.least.min(self.waiting.len());
        self.since += 1;
        if self.since >= LOOK {
            if self.least > SLACK {
                self.waiting.drain(..self.least - SLACK / 2);
            }
            (self.least, self.since) = (usize::MAX, 0);
        }
        self.speaking = if energy(&block) / BLOCK as f32 > 1e-5 {
            HANG
        } else {
            self.speaking.saturating_sub(1)
        };
        block
    }

    /// Whether there was more than silence just now.
    pub fn speaking(&self) -> bool {
        self.speaking > 0
    }
}

/// The whole of it, for one microphone. Gives a sample for each it takes,
/// 32 ms late.
pub struct Cleaner {
    fft: Box<Transform>,
    echo: Box<Echo>,
    quieten: Box<Quieten>,
    near: [f32; BLOCK],
    far: [f32; BLOCK],
    out: [f32; BLOCK],
    filled: usize,
    /// Whether echo is taken out, and how much noise.
    pub echoless: bool,
    pub noise: NoiseLevel,
}

impl Cleaner {
    pub fn new() -> Self {
        Self {
            fft: Box::new(Transform::new()),
            echo: Box::new(Echo::new()),
            quieten: Box::new(Quieten::new()),
            near: [0.; BLOCK],
            far: [0.; BLOCK],
            out: [0.; BLOCK],
            filled: 0,
            echoless: true,
            noise: NoiseLevel::default(),
        }
    }

    /// One sample from the microphone, and what the speaker was given at
    /// about that time or a little before.
    pub fn push(&mut self, near: f32, far: f32) -> f32 {
        let out = self.out[self.filled];
        self.near[self.filled] = near;
        self.far[self.filled] = far;
        self.filled += 1;
        if self.filled == BLOCK {
            self.filled = 0;
            let (left, guess) = self.echo.run(&self.near, &self.far, &mut self.fft);
            // The filter goes on learning while it isn't wanted.
            let (sound, guess) = if self.echoless {
                (&left, &guess)
            } else {
                (&self.near, &[0.; BLOCK])
            };
            self.out = self.quieten.run(sound, guess, self.noise, &mut self.fft);
        }
        out
    }

    /// Whether a voice was heard just now.
    pub fn speaking(&self) -> bool {
        self.quieten.speaking > 0
    }
}

#[cfg(test)]
#[path = "voice_tests.rs"]
mod tests;
