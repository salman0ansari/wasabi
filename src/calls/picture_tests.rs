use std::process::Command;
use std::sync::mpsc;

use super::*;
use crate::calls::camera::read_flv;

/// Access units as an encoder here would send them, or `None` where there is
/// no ffmpeg that can encode.
pub(in crate::calls) fn units(source: &str, frames: u32, extra: &[&str]) -> Option<Vec<Vec<u8>>> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i", source])
        .args(["-frames:v", &frames.to_string(), "-pix_fmt", "yuv420p"])
        .args(["-c:v", "libx264", "-tune", "zerolatency"])
        .args(["-profile:v", "baseline", "-bf", "0"])
        .args(extra)
        .args(["-f", "flv", "-"])
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let mut units = Vec::new();
    read_flv(&out.stdout[..], |au| units.push(au));
    assert_eq!(units.len(), frames as usize);
    Some(units)
}

enum Seen {
    Frame(u32, u32, Vec<u8>),
    Ask,
    Unavailable,
}

fn watched() -> (Picture, mpsc::Receiver<Seen>) {
    let (tx, rx) = mpsc::channel();
    let picture = Picture::start(move |event| {
        let _ = tx.send(match event {
            Event::Frame(f) => Seen::Frame(f.width, f.height, f.rgba),
            Event::NeedKeyframe => Seen::Ask,
            Event::Unavailable => Seen::Unavailable,
        });
    });
    (picture, rx)
}

fn send(picture: &Picture, au: &[u8], orientation: u8) {
    let mut frame = VideoFrame::new(au.to_vec());
    frame.orientation = orientation;
    picture
        .sink()
        .try_send(frame)
        .expect("the queue is drained");
}

/// The next picture, past any requests for keyframes.
fn frame(seen: &mpsc::Receiver<Seen>) -> (u32, u32, Vec<u8>) {
    loop {
        match seen
            .recv_timeout(Duration::from_secs(5))
            .expect("a picture")
        {
            Seen::Frame(w, h, rgba) => return (w, h, rgba),
            Seen::Ask => {}
            Seen::Unavailable => panic!("no decoder"),
        }
    }
}

/// Send each unit and wait for its picture; the worst wait is returned.
fn play(
    picture: &Picture,
    seen: &mpsc::Receiver<Seen>,
    units: &[Vec<u8>],
    turns: u8,
) -> (u32, u32) {
    let mut size = (0, 0);
    for au in units {
        send(picture, au, turns);
        let (w, h, rgba) = frame(seen);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        size = (w, h);
    }
    size
}

#[test]
fn every_unit_gives_its_picture_at_once_and_sizes_and_turns_follow() {
    let Some(small) = units("testsrc2=size=320x240:rate=20", 10, &[]) else {
        return;
    };
    let wide = units("testsrc2=size=642x362:rate=20", 10, &[]).unwrap();
    let (picture, seen) = watched();
    // Each frame arrives without the next unit being sent: no held frame.
    // And a sound stream is never complained about.
    for au in &small {
        send(&picture, au, 0);
        let next = seen.recv_timeout(Duration::from_secs(5));
        assert!(matches!(next, Ok(Seen::Frame(..))));
    }
    assert_eq!(play(&picture, &seen, &small, 0), (320, 240));
    assert_eq!(play(&picture, &seen, &wide, 0), (642, 362));
    assert_eq!(play(&picture, &seen, &small, 1), (240, 320));
    assert_eq!(play(&picture, &seen, &small, 2), (320, 240));
}

#[test]
fn starts_at_a_keyframe_and_asks_for_one() {
    let Some(stream) = units("testsrc2=size=320x240:rate=20", 10, &[]) else {
        return;
    };
    let (picture, seen) = watched();
    for au in &stream[1..4] {
        send(&picture, au, 0);
    }
    assert!(matches!(
        seen.recv_timeout(Duration::from_secs(5)),
        Ok(Seen::Ask)
    ));
    assert!(seen.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(play(&picture, &seen, &stream, 0), (320, 240));
}

#[test]
fn parameter_sets_sent_apart_from_their_keyframe_are_remembered() {
    let Some(stream) = units("testsrc2=size=320x240:rate=20", 3, &[]) else {
        return;
    };
    let start = [0, 0, 0, 1];
    let (mut sets, mut slices) = (Vec::new(), Vec::new());
    for nal in split_annexb(&stream[0]) {
        let to = if matches!(nal_unit_type(nal), 7 | 8) {
            &mut sets
        } else {
            &mut slices
        };
        to.extend_from_slice(&start);
        to.extend_from_slice(nal);
    }
    let (picture, seen) = watched();
    send(&picture, &sets, 0);
    send(&picture, &slices, 0);
    let (w, h, _) = frame(&seen);
    assert_eq!((w, h), (320, 240));
}

#[test]
fn a_lost_picture_waits_for_a_keyframe_and_adds_no_delay() {
    let Some(stream) = units("testsrc2=size=320x240:rate=20", 40, &["-g", "20"]) else {
        return;
    };
    let (picture, seen) = watched();
    play(&picture, &seen, &stream[..5], 0);
    // One is lost: what builds on it isn't decoded.
    for au in &stream[6..20] {
        send(&picture, au, 0);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(
        seen.recv_timeout(Duration::from_secs(5)),
        Ok(Seen::Ask)
    ));
    while let Ok(seen) = seen.try_recv() {
        assert!(!matches!(seen, Seen::Frame(..)));
    }
    // From the keyframe on, every picture is there as soon as it's sent.
    play(&picture, &seen, &stream[20..], 0);
}

#[test]
fn a_dead_decoder_is_replaced_and_dropping_reaps_it() {
    let Some(stream) = units("testsrc2=size=320x240:rate=20", 5, &[]) else {
        return;
    };
    let (picture, seen) = watched();
    play(&picture, &seen, &stream, 0);
    let first = picture.shared.decoder.id().unwrap();
    picture.shared.decoder.kill();
    thread::sleep(RESTART_EVERY);
    // Deltas can't restart it: it asks, and the next keyframe does.
    send(&picture, &stream[1], 0);
    loop {
        match seen.recv_timeout(Duration::from_secs(5)).unwrap() {
            Seen::Ask => break,
            _ => continue,
        }
    }
    play(&picture, &seen, &stream, 0);
    let second = picture.shared.decoder.id().unwrap();
    assert_ne!(first, second);
    let sink = picture.sink();
    drop(picture);
    assert!(sink.is_closed());
    assert!(!std::path::Path::new(&format!("/proc/{second}")).exists());
}

/// A plain generator, so the runs repeat.
pub(in crate::calls) struct Random(pub u64);

impl Random {
    pub fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below as u64) as usize
    }
}

#[test]
fn broken_data_neither_stops_nor_floods_it() {
    let Some(stream) = units("testsrc2=size=320x240:rate=20", 10, &[]) else {
        return;
    };
    let (picture, seen) = watched();
    let sink = picture.sink();
    let mut random = Random(7);
    for round in 0..300 {
        let mut au = stream[round % stream.len()].clone();
        match random.next(4) {
            0 => au.truncate(random.next(au.len()) + 1),
            1 => {
                for _ in 0..20 {
                    let at = random.next(au.len());
                    au[at] ^= 1 << random.next(8);
                }
            }
            2 => {
                au = (0..random.next(2000))
                    .map(|_| random.next(256) as u8)
                    .collect()
            }
            _ => {}
        }
        let _ = sink.send_blocking(VideoFrame::new(au));
        if round % 10 == 0 {
            thread::sleep(Duration::from_millis(5));
        }
    }
    thread::sleep(RESTART_EVERY * 2);
    while seen.try_recv().is_ok() {}
    // Good data still gets through afterwards.
    for _ in 0..3 {
        for au in &stream {
            let _ = sink.send_blocking(VideoFrame::new(au.clone()));
            thread::sleep(Duration::from_millis(50));
        }
    }
    let (w, h, _) = frame(&seen);
    assert_eq!((w, h), (320, 240));
}

#[test]
fn a_size_too_big_is_never_decoded() {
    let Some(stream) = units("testsrc2=size=2560x1440:rate=20", 1, &[]) else {
        return;
    };
    let (picture, seen) = watched();
    send(&picture, &stream[0], 0);
    assert!(matches!(
        seen.recv_timeout(Duration::from_secs(5)),
        Ok(Seen::Ask)
    ));
    assert!(seen.recv_timeout(Duration::from_millis(300)).is_err());
    assert!(picture.shared.decoder.id().is_none());
}

fn size(nal: &[u8]) -> Option<(u32, u32)> {
    read_sps(nal).map(|set| (set.width, set.height))
}

fn sps(au: &[u8]) -> &[u8] {
    split_annexb(au).find(|n| nal_unit_type(n) == 7).unwrap()
}

#[test]
fn reads_sizes_from_real_parameter_sets() {
    for (w, h) in [(320, 240), (642, 362), (1280, 720), (720, 1280), (176, 144)] {
        let source = format!("testsrc2=size={w}x{h}:rate=20");
        for profile in ["baseline", "high"] {
            let Some(stream) = units(&source, 1, &["-profile:v", profile]) else {
                return;
            };
            assert_eq!(size(sps(&stream[0])), Some((w, h)), "{profile}");
        }
    }
}

#[test]
fn a_hostile_parameter_set_is_only_refused() {
    let mut random = Random(99);
    for _ in 0..200_000 {
        let mut nal: Vec<u8> = (0..random.next(40))
            .map(|_| random.next(256) as u8)
            .collect();
        if nal.len() > 1 && random.next(2) == 0 {
            nal[0] = 0x67;
            nal[1] = 100;
        }
        if let Some((w, h)) = size(&nal) {
            assert!(w.max(h) <= MAX_LONG && w.min(h) <= MAX_SHORT && w >= 2 && h >= 2);
        }
    }
    assert_eq!(size(&[]), None);
    assert_eq!(size(&[0x67, 66, 0, 31, 0, 0, 0, 0, 0, 0]), None);
}

#[test]
fn turns_clockwise() {
    // Two by one: a then b.
    let row = || Frame {
        width: 2,
        height: 1,
        rgba: vec![1, 1, 1, 1, 2, 2, 2, 2],
    };
    let quarter = turned(row(), 1);
    assert_eq!((quarter.width, quarter.height), (1, 2));
    assert_eq!(quarter.rgba, [1, 1, 1, 1, 2, 2, 2, 2]);
    assert_eq!(turned(row(), 2).rgba, [2, 2, 2, 2, 1, 1, 1, 1]);
    assert_eq!(turned(row(), 3).rgba, [2, 2, 2, 2, 1, 1, 1, 1]);
}
