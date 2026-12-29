//! Trying the microphone and speaker without a call: a few seconds are heard,
//! then played back, cleaned just as a call would send them. Nothing leaves
//! this computer and nothing is kept.
use std::time::Duration;

use tokio::sync::watch;

use super::audio::{self, Endpoints, MIC_FRAME, RATE};

/// How long it listens.
const LISTEN: Duration = Duration::from_secs(4);
/// What is played at a time.
const SLICE_TIME: Duration = Duration::from_millis(20);
const SLICE: usize = RATE as usize / 50;
/// Quieter than this all along, nobody spoke: about -46 dB.
const FAINT: f32 = 0.005;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// Listening: how loud it is, and how far along, both from 0 to 1.
    Listening {
        level: f32,
        done: f32,
    },
    /// Playing it back.
    Playing {
        level: f32,
    },
    /// Over: whether anything was heard.
    Over {
        heard: bool,
    },
    NoMicrophone,
    NoSpeaker,
}

/// Listen, then play. `say` hears of each step, and ends it by answering no.
pub async fn microphone(say: impl FnMut(Step) -> bool) {
    let (report, devices) = watch::channel(None);
    let ends = audio::start(move |microphone, speaker| {
        let _ = report.send(Some((microphone, speaker)));
    });
    run(ends, devices, SLICE_TIME, say).await;
}

async fn run(
    ends: Endpoints,
    devices: watch::Receiver<Option<(bool, bool)>>,
    slice: Duration,
    mut say: impl FnMut(Step) -> bool,
) {
    let missing = |microphone: bool| match *devices.borrow() {
        Some((mic, _)) if microphone => !mic,
        Some((_, speaker)) => !speaker,
        None => false,
    };
    let wanted = LISTEN.as_secs() as usize * RATE as usize;
    let mut sound: Vec<i16> = Vec::with_capacity(wanted + MIC_FRAME);
    let mut loudest = 0f32;
    while sound.len() < wanted {
        let Ok(frame) = ends.microphone.recv().await else {
            say(Step::NoMicrophone);
            return;
        };
        if missing(true) {
            say(Step::NoMicrophone);
            return;
        }
        let level = loudness(&frame);
        loudest = loudest.max(level);
        sound.extend(frame);
        let done = (sound.len() as f32 / wanted as f32).min(1.);
        if !say(Step::Listening {
            level: shown(level),
            done,
        }) {
            return;
        }
    }
    if loudest < FAINT {
        say(Step::Over { heard: false });
        return;
    }
    let mut beat = tokio::time::interval(slice);
    for (i, part) in sound.chunks(SLICE).enumerate() {
        beat.tick().await;
        if missing(false) {
            say(Step::NoSpeaker);
            return;
        }
        let _ = ends.speaker.force_send(part.to_vec());
        // No more often than the listening is told of.
        if i % 3 == 0
            && !say(Step::Playing {
                level: shown(loudness(part)),
            })
        {
            return;
        }
    }
    // What still waits for the device.
    tokio::time::sleep(slice * 10).await;
    say(Step::Over { heard: true });
}

fn loudness(frame: &[i16]) -> f32 {
    let sum: f32 = frame.iter().map(|&s| (f32::from(s) / 32768.).powi(2)).sum();
    (sum / frame.len().max(1) as f32).sqrt()
}

/// As ears have it: from -50 dB up to -10 dB.
fn shown(level: f32) -> f32 {
    ((20. * level.max(1e-6).log10() + 50.) / 40.).clamp(0., 1.)
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsapp_rust::async_channel;

    /// Devices whose microphone hears `level` all along.
    async fn check(level: i16, devices: (bool, bool)) -> (Vec<Step>, usize) {
        let (mic, microphone) = async_channel::unbounded();
        let (speaker, played) = async_channel::unbounded();
        for _ in 0..100 {
            mic.try_send(vec![level; MIC_FRAME]).unwrap();
        }
        let ends = Endpoints {
            microphone,
            speaker,
            ..audio::silent()
        };
        let (_report, devices) = watch::channel(Some(devices));
        let mut steps = Vec::new();
        run(ends, devices, Duration::from_micros(10), |s| {
            steps.push(s);
            true
        })
        .await;
        let mut samples = 0;
        while let Ok(slice) = played.try_recv() {
            samples += slice.len();
        }
        (steps, samples)
    }

    #[tokio::test]
    async fn what_was_heard_is_played_back() {
        let (steps, played) = check(3000, (true, true)).await;
        assert_eq!(steps.last(), Some(&Step::Over { heard: true }));
        assert!(played >= 4 * RATE as usize);
        let played_at = steps.iter().position(|s| matches!(s, Step::Playing { .. }));
        let heard = steps
            .iter()
            .rposition(|s| matches!(s, Step::Listening { .. }));
        assert!(heard < played_at, "never both at once, which would howl");
    }

    #[tokio::test]
    async fn silence_and_missing_devices_are_told_apart() {
        let (steps, played) = check(0, (true, true)).await;
        assert_eq!(steps.last(), Some(&Step::Over { heard: false }));
        assert_eq!(played, 0);
        let (steps, _) = check(0, (false, true)).await;
        assert_eq!(steps, [Step::NoMicrophone]);
        let (steps, _) = check(3000, (true, false)).await;
        assert_eq!(steps.last(), Some(&Step::NoSpeaker));
    }

    #[test]
    fn the_bar_fills_with_loudness() {
        assert_eq!(shown(0.), 0.);
        assert_eq!(shown(1.), 1.);
        assert!(shown(0.01) < shown(0.1));
    }
}
