use super::*;

const RATE: usize = 16_000;

/// Made-up chance, the same every time.
struct Dice(u32);

impl Dice {
    /// From -1 to 1.
    fn roll(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32 * 2. - 1.
    }
}

/// Something like talk: buzzing syllables of gliding pitch, with hiss and
/// with pauses between.
fn talk(seconds: usize, seed: u32, pitch: f32) -> Vec<f32> {
    let mut dice = Dice(seed);
    let (mut phase, mut color, mut loud, mut tone) = (0f32, 0f32, 0f32, pitch);
    (0..seconds * RATE)
        .map(|i| {
            if i % (RATE / 5) == 0 {
                loud = if dice.roll() > -0.3 {
                    0.4 + 0.6 * dice.roll().abs()
                } else {
                    0.
                };
                tone = pitch * (1. + 0.3 * dice.roll());
            }
            let within = (i % (RATE / 5)) as f32 / (RATE / 5) as f32;
            phase = (phase + tone * (0.8 + 0.4 * within) / RATE as f32) % 1.;
            color = color * 0.7 + (phase * 2. - 1. + dice.roll() * 0.8) * 0.3;
            color * loud * (within * PI).sin() * 0.6
        })
        .collect()
}

/// What a room makes of it: late, then dying away.
fn room(sound: &[f32], delay: usize, loud: f32) -> Vec<f32> {
    let mut dice = Dice(99);
    let tail: Vec<f32> = (0..1600)
        .map(|i| dice.roll() * (-(i as f32) / 300.).exp() * loud * 0.3)
        .collect();
    (0..sound.len())
        .map(|i| {
            tail.iter()
                .enumerate()
                .filter_map(|(j, t)| Some(sound.get(i.checked_sub(delay + j)?)? * t))
                .sum()
        })
        .collect()
}

fn clean(near: &[f32], far: &[f32]) -> (Vec<f32>, Vec<bool>) {
    clean_as(near, far, true, NoiseLevel::Standard)
}

fn clean_as(near: &[f32], far: &[f32], echoless: bool, noise: NoiseLevel) -> (Vec<f32>, Vec<bool>) {
    let mut cleaner = Cleaner::new();
    (cleaner.echoless, cleaner.noise) = (echoless, noise);
    near.iter()
        .zip(far)
        .map(|(n, f)| (cleaner.push(*n, *f), cleaner.speaking()))
        .unzip()
}

fn db(a: &[f32], b: &[f32]) -> f32 {
    10. * ((energy(a) + 1e-12) / (energy(b) + 1e-12)).log10()
}

/// How alike two sounds are, once the cleaner's own delay is taken out.
fn alike(out: &[f32], from: &[f32]) -> f32 {
    let from = &from[..from.len() - SIZE];
    let out = &out[SIZE..];
    let both: f32 = out.iter().zip(from).map(|(a, b)| a * b).sum();
    both / (energy(out) * energy(from)).sqrt()
}

#[test]
fn the_transform_comes_back_as_it_was() {
    let mut fft = Transform::new();
    let mut dice = Dice(7);
    let sound: [f32; SIZE] = std::array::from_fn(|_| dice.roll());
    let spectrum = fft.forward(sound.iter().copied());
    // Against the plain sum, at a few frequencies.
    for bin in [0, 1, 37, BLOCK] {
        let (mut re, mut im) = (0f64, 0f64);
        for (i, s) in sound.iter().enumerate() {
            let turn = -std::f64::consts::TAU * (bin * i % SIZE) as f64 / SIZE as f64;
            re += f64::from(*s) * turn.cos();
            im += f64::from(*s) * turn.sin();
        }
        assert!((f64::from(spectrum[bin].re) - re).abs() < 1e-3);
        assert!((f64::from(spectrum[bin].im) - im).abs() < 1e-3);
    }
    let back = fft.back(&spectrum);
    assert!(sound.iter().zip(back).all(|(a, b)| (a - b).abs() < 1e-5));
}

#[test]
fn an_echo_is_taken_out_at_any_delay() {
    let far = talk(12, 5, 130.);
    // As short as a laptop's own, and as long as slow devices make it.
    for delay in [160, 1600, 4000] {
        let echo = room(&far, delay, 0.8);
        let (out, speaking) = clean(&echo, &far);
        let late = 6 * RATE;
        let less = db(&out[late..], &echo[late..]);
        println!("echo, {delay} samples late: {less:.1} dB");
        assert!(less < -30., "{delay}: {less}");
        let taken_for_us = speaking[late..].iter().filter(|s| **s).count();
        assert!(taken_for_us < RATE / 4, "{delay}: {taken_for_us}");
    }
}

#[test]
fn our_own_voice_comes_through_unharmed() {
    let ours = talk(8, 21, 190.);
    let (out, speaking) = clean(&ours, &vec![0.; ours.len()]);
    let (same, loud) = (alike(&out, &ours), db(&out, &ours));
    println!("alone: {same:.3} alike, {loud:.1} dB");
    assert!(same > 0.97, "{same}");
    assert!(loud.abs() < 1.5, "{loud}");
    let heard = speaking.iter().filter(|s| **s).count();
    assert!(heard > speaking.len() / 2, "{heard}");
}

#[test]
fn talking_over_each_other_keeps_us_and_drops_them() {
    let far = talk(16, 5, 130.);
    let echo = room(&far, 900, 0.5);
    let mut ours = talk(16, 21, 190.);
    // First only them, then both.
    ours[..6 * RATE].fill(0.);
    let near: Vec<f32> = ours.iter().zip(&echo).map(|(a, b)| a + b).collect();
    let (out, _) = clean(&near, &far);
    let both = 6 * RATE..;
    let same = alike(&out[both.clone()], &ours[both.clone()]);
    let before = alike(&near[both.clone()], &ours[both.clone()]);
    println!("both at once: {same:.3} alike, {before:.3} before");
    assert!(same > 0.9, "{same}");
    assert!(db(&out[both.clone()], &ours[both]) > -3.);
}

#[test]
fn steady_noise_is_turned_down_and_words_are_not() {
    let mut dice = Dice(3);
    let ours = talk(12, 21, 190.);
    let hiss: Vec<f32> = ours.iter().map(|_| dice.roll() * 0.02).collect();
    let near: Vec<f32> = ours.iter().zip(&hiss).map(|(a, b)| a + b).collect();
    let quiet = vec![0.; near.len()];
    let late = 4 * RATE;

    let (alone, speaking) = clean(&hiss, &quiet);
    let less = db(&alone[late..], &hiss[late..]);
    println!("noise alone: {less:.1} dB");
    assert!(less < -10., "{less}");
    assert!(speaking[late..].iter().filter(|s| **s).count() < RATE / 4);

    let (out, _) = clean(&near, &quiet);
    let same = alike(&out[late..], &ours[late..]);
    println!("words in noise: {same:.3} alike");
    assert!(same > 0.95, "{same}");
}

#[test]
fn a_filter_for_another_room_is_learned_anew() {
    let far = talk(24, 5, 130.);
    let mut echo = room(&far, 400, 0.7);
    let other = room(&far, 1300, 0.7);
    echo[12 * RATE..].copy_from_slice(&other[12 * RATE..]);
    let (out, _) = clean(&echo, &far);
    let late = 19 * RATE;
    let less = db(&out[late..], &echo[late..]);
    println!("after the room changed: {less:.1} dB");
    assert!(less < -25., "{less}");
}

#[test]
fn silence_stays_silent_and_nothing_blows_up() {
    let (out, speaking) = clean(&vec![0.; RATE * 2], &vec![0.; RATE * 2]);
    assert!(out.iter().all(|s| *s == 0.) && speaking.iter().all(|s| !s));
    let loud: Vec<f32> = (0..RATE * 3)
        .map(|i| if i / 40 % 2 == 0 { 1. } else { -1. })
        .collect();
    let (out, _) = clean(&loud, &loud);
    assert!(out.iter().all(|s| s.is_finite() && s.abs() < 3.));
}

/// `cargo test --release -- --ignored cleaning_is_cheap --nocapture`
#[test]
#[ignore]
fn cleaning_is_cheap() {
    let far = talk(30, 5, 130.);
    let echo = room(&far, 900, 0.5);
    let start = std::time::Instant::now();
    clean(&echo, &far);
    println!(
        "{:.2}% of one core",
        start.elapsed().as_secs_f32() / 30. * 100.
    );
}

#[test]
fn what_was_played_keeps_its_place_beside_the_microphone() {
    let mut played = Played::default();
    // The speaker ran for a while before the microphone opened.
    (0..5000).for_each(|i| played.put(i as f32));
    assert_eq!(played.take()[0], (5000 - BLOCK) as f32);
    // It gives a lot at once, the microphone asks for little and often.
    let mut next = 5000;
    let mut places = std::collections::HashSet::new();
    for round in 0..4000 {
        if round % 4 == 0 {
            for _ in 0..4 * BLOCK {
                played.put(next as f32);
                next += 1;
            }
        }
        let block = played.take();
        if round > 8 {
            assert!(block.windows(2).all(|w| w[1] - w[0] == 1.), "{round}");
            places.insert(block[0] as usize - round * BLOCK);
        }
    }
    assert_eq!(places.len(), 1, "it moved");
}

#[test]
fn what_waits_too_long_is_cut_short() {
    let mut played = Played::default();
    played.take();
    (0..6000).for_each(|_| played.put(0.5));
    for _ in 0..2 * LOOK {
        (0..BLOCK).for_each(|_| played.put(0.5));
        played.take();
    }
    assert!(played.waiting.len() <= SLACK, "{}", played.waiting.len());
    assert!(played.speaking());
    // A microphone that never opens leaves no pile.
    (0..100_000).for_each(|_| played.put(0.));
    assert!(played.waiting.len() <= WAITING);
}

#[test]
fn each_level_takes_out_more_noise_and_leaves_the_words() {
    let mut dice = Dice(3);
    let ours = talk(12, 21, 190.);
    let hiss: Vec<f32> = ours.iter().map(|_| dice.roll() * 0.02).collect();
    let near: Vec<f32> = ours.iter().zip(&hiss).map(|(a, b)| a + b).collect();
    let quiet = vec![0.; near.len()];
    let late = 4 * RATE;
    let mut before = 1.;
    for (level, least, words) in [
        (NoiseLevel::Off, -1., 0.98),
        (NoiseLevel::Low, -9., 0.96),
        (NoiseLevel::Standard, -20., 0.95),
        (NoiseLevel::High, -30., 0.9),
    ] {
        let (alone, _) = clean_as(&hiss, &quiet, true, level);
        let less = db(&alone[late..], &hiss[late..]);
        let (out, _) = clean_as(&near, &quiet, true, level);
        let same = alike(&out[late..], &ours[late..]);
        println!("{level:?}: noise {less:.1} dB, words {same:.3} alike");
        assert!(
            less < before - 0.5 && less > least - 6.,
            "{level:?}: {less}"
        );
        assert!(same > words, "{level:?}: {same}");
        before = less;
    }
}

#[test]
fn echo_and_noise_are_chosen_apart() {
    let far = talk(12, 5, 130.);
    let echo = room(&far, 1600, 0.8);
    let late = 6 * RATE;
    // Echo goes even where the noise is to stay.
    let (out, _) = clean_as(&echo, &far, true, NoiseLevel::Off);
    let less = db(&out[late..], &echo[late..]);
    println!("echo with the noise kept: {less:.1} dB");
    assert!(less < -20., "{less}");
    // And stays when it is to.
    let (out, _) = clean_as(&echo, &far, false, NoiseLevel::Off);
    let less = db(&out[late..], &echo[late..]);
    assert!(less.abs() < 1., "{less}");
}
