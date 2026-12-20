//! Playing sound faster without raising its pitch, by WSOLA: overlapping
//! windowed pieces of the source are laid down at the normal spacing, but
//! read from further apart. Each piece is nudged to where it best lines up
//! with the last one, so the waveform continues smoothly.

/// Frames in each windowed piece. About 43 ms at 48 kHz: long enough for
/// low voices, short enough not to smear speech.
const FRAME: usize = 2048;
/// Output advances by half a piece, so Hann windows sum to one.
const HOP: usize = FRAME / 2;
/// How far a piece may be nudged to line up, either way.
const TOLERANCE: usize = 512;
/// Line-up is judged on every few samples, to keep it cheap.
const STRIDE: usize = 4;

/// Streams time-stretched audio, one hop at a time.
pub struct Stretcher {
    channels: usize,
    window: Vec<f32>,
    /// The second half of the last piece, already windowed, waiting to be
    /// added to the first half of the next.
    tail: Vec<f32>,
    /// Where the last piece started in the source, in frames.
    last: Option<usize>,
}

impl Stretcher {
    pub fn new(channels: usize) -> Self {
        let window = (0..FRAME)
            .map(|i| {
                let x = std::f32::consts::TAU * i as f32 / FRAME as f32;
                0.5 - 0.5 * x.cos()
            })
            .collect();
        Self {
            channels: channels.max(1),
            window,
            tail: vec![0.; HOP * channels.max(1)],
            last: None,
        }
    }

    /// Forget the last piece, after a seek or a change of speed.
    pub fn reset(&mut self) {
        self.tail.fill(0.);
        self.last = None;
    }

    /// Output frames per call to [`Self::next`].
    pub const fn hop() -> usize {
        HOP
    }

    /// The next `HOP` frames of output, for a piece of `source` (interleaved)
    /// near frame `at`.
    pub fn next(&mut self, source: &[f32], at: usize, out: &mut Vec<f32>) {
        let c = self.channels;
        let frames = source.len() / c;
        let start = match self.last {
            // Where the last piece would naturally carry on.
            Some(last) => self.best_start(source, frames, at, last + HOP),
            None => at,
        };
        self.last = Some(start);
        let sample = |frame: usize, ch: usize| -> f32 {
            if frame < frames {
                source[frame * c + ch]
            } else {
                0.
            }
        };
        for i in 0..HOP {
            for ch in 0..c {
                out.push(self.tail[i * c + ch] + sample(start + i, ch) * self.window[i]);
            }
        }
        for i in 0..HOP {
            for ch in 0..c {
                self.tail[i * c + ch] = sample(start + HOP + i, ch) * self.window[HOP + i];
            }
        }
    }

    /// The start near `at` whose opening best matches the source at
    /// `natural`, judged on every channel.
    fn best_start(&self, source: &[f32], frames: usize, at: usize, natural: usize) -> usize {
        let c = self.channels;
        let lo = at.saturating_sub(TOLERANCE);
        let hi = (at + TOLERANCE).min(frames.saturating_sub(HOP));
        if lo >= hi || natural + HOP > frames {
            return at;
        }
        let (mut best, mut score) = (at, f32::MIN);
        for start in (lo..=hi).step_by(2) {
            let mut sum = 0.;
            for i in (0..HOP).step_by(STRIDE) {
                let (a, b) = ((start + i) * c, (natural + i) * c);
                for ch in 0..c {
                    sum += source[a + ch] * source[b + ch];
                }
            }
            if sum > score {
                (best, score) = (start, sum);
            }
        }
        best
    }
}

/// Stretch a whole buffer to play `speed` times as fast.
#[cfg(test)]
pub fn stretch(source: &[f32], channels: usize, speed: f32) -> Vec<f32> {
    let frames = source.len() / channels;
    let mut stretcher = Stretcher::new(channels);
    let mut out = Vec::new();
    let mut at = 0.;
    while (at as usize) < frames {
        stretcher.next(source, at as usize, &mut out);
        at += HOP as f32 * speed;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, rate: f32, seconds: f32) -> Vec<f32> {
        (0..(rate * seconds) as usize)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / rate).sin() * 0.5)
            .collect()
    }

    /// Frequency from upward zero crossings, skipping the faded ends.
    fn frequency(samples: &[f32], rate: f32) -> f32 {
        let body = &samples[samples.len() / 10..samples.len() * 9 / 10];
        let rises = body.windows(2).filter(|w| w[0] < 0. && w[1] >= 0.).count();
        rises as f32 / (body.len() as f32 / rate)
    }

    #[test]
    fn faster_is_shorter_but_keeps_its_pitch() {
        let rate = 48_000.;
        let input = sine(220., rate, 2.);
        for speed in [1.5, 2.] {
            let out = stretch(&input, 1, speed);
            let expected = input.len() as f32 / speed;
            assert!(
                (out.len() as f32 - expected).abs() < 2. * HOP as f32,
                "{speed}×: {} samples, expected about {expected}",
                out.len()
            );
            let hz = frequency(&out, rate);
            assert!((hz - 220.).abs() < 5., "{speed}× played at {hz} Hz");
        }
    }

    #[test]
    fn channels_stay_apart() {
        let rate = 48_000.;
        let (left, right) = (sine(200., rate, 1.), sine(300., rate, 1.));
        let stereo: Vec<f32> = left
            .iter()
            .zip(&right)
            .flat_map(|(l, r)| [*l, *r])
            .collect();
        let out = stretch(&stereo, 2, 1.5);
        let l: Vec<f32> = out.iter().step_by(2).copied().collect();
        let r: Vec<f32> = out.iter().skip(1).step_by(2).copied().collect();
        let (l, r) = (frequency(&l, rate), frequency(&r, rate));
        assert!((l - 200.).abs() < 5., "left at {l} Hz");
        assert!((r - 300.).abs() < 6., "right at {r} Hz");
    }

    #[test]
    fn steady_level_without_gaps() {
        // Overlapping Hann windows add up to one: a constant stays constant.
        let input = vec![0.25; 48_000];
        let out = stretch(&input, 1, 2.);
        for s in &out[HOP..out.len() - 2 * HOP] {
            assert!((s - 0.25).abs() < 1e-3, "{s}");
        }
    }
}
