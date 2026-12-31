use std::io::Cursor;
use std::path::Path;
use std::sync::Mutex;

use wacore::voip::AnnexBAuSplitter;

use super::*;
use crate::calls::picture;
use crate::calls::picture::tests::{Random, units};

// Restarting an encoder is timed below. Other camera tests deliberately
// suspend, kill and restart encoders. Let them overlap with one another,
// but keep their encoder probes and captures out of the timed test.
static ENCODERS: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn can_encode() -> bool {
    tools(None).is_some()
}

enum Seen {
    Preview(Instant, Vec<u8>),
    Stopped(Option<&'static str>),
}

fn test_camera() -> (Capture, Source, mpsc::Receiver<Seen>) {
    let (tx, rx) = mpsc::channel();
    let (capture, source) = Capture::start(Choice::Test, move |event| {
        let _ = tx.send(match event {
            Event::Preview(f) => Seen::Preview(Instant::now(), f.rgba),
            Event::Stopped(why) => Seen::Stopped(why),
        });
    });
    (capture, source, rx)
}

/// The pids of the camera and the encoder, once both run.
fn running(capture: &Capture) -> (u32, u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let (Some(a), Some(b)) = (capture.shared.camera.id(), capture.shared.encoder.id()) {
            return (a, b);
        }
        assert!(Instant::now() < deadline, "no camera");
        thread::sleep(Duration::from_millis(1));
    }
}

fn unit(source: &async_channel::Receiver<TimedVideoFrame>) -> TimedVideoFrame {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match source.try_recv() {
            Ok(unit) => return unit,
            Err(_) => assert!(Instant::now() < deadline, "no access unit"),
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// When the process of this number began; empty if there is none. Numbers are
/// given out again at once on some systems, so one alone doesn't say which.
#[cfg(target_os = "linux")]
fn born(pid: u32) -> String {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let fields = stat.rsplit(')').next().unwrap_or_default();
    fields.split_whitespace().nth(19).unwrap_or_default().into()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn born(pid: u32) -> String {
    let mut command = Command::new("ps");
    command.args(["-o", "lstart=", "-p", &pid.to_string()]);
    let ran = run(command, 0, ANSWER).expect("an answer");
    String::from_utf8_lossy(&ran.out).trim().into()
}

#[cfg(windows)]
fn born(pid: u32) -> String {
    let ask = format!("(Get-Process -Id {pid} -ErrorAction SilentlyContinue).StartTime.Ticks");
    let mut command = Command::new("powershell");
    command.args(["-NoProfile", "-NonInteractive", "-Command", &ask]);
    let ran = run(command, 0, ANSWER).expect("an answer");
    String::from_utf8_lossy(&ran.out).trim().into()
}

/// A child to be seen gone later.
fn child(pid: u32) -> (u32, String) {
    let born = born(pid);
    assert!(!born.is_empty(), "not running");
    (pid, born)
}

fn gone((pid, was): &(u32, String)) -> bool {
    born(*pid) != *was
}

/// Mean difference per byte.
fn difference(a: &[u8], b: &[u8]) -> u64 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum::<u64>()
        / a.len() as u64
}

#[cfg(target_os = "linux")]
#[test]
fn lists_capture_devices_without_opening_them() {
    let dir = tempfile::tempdir().unwrap();
    let (system, devices) = (dir.path().join("sys"), dir.path().join("dev"));
    std::fs::create_dir_all(&devices).unwrap();
    for (node, index, name) in [
        ("video10", "0", "Second"),
        ("video2", "0", "First"),
        ("video3", "1", "First, its data"),
        ("video4", "0", "Unplugged"),
        ("v4l-subdev0", "0", "Not video"),
    ] {
        let at = system.join(node);
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(at.join("index"), format!("{index}\n")).unwrap();
        std::fs::write(at.join("name"), format!("{name}\n")).unwrap();
        if node != "video4" {
            // Unreadable as a camera: listing must not try.
            std::fs::write(devices.join(node), b"").unwrap();
        }
    }
    let found = linux::cameras_in(&system, &devices);
    let names: Vec<&str> = found.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["First", "Second"]);
    assert_eq!(found[0].path, devices.join("video2"));
    assert!(linux::cameras_in(&dir.path().join("none"), &devices).is_empty());
}

/// Only where a path is opened as it is: elsewhere an unknown one means any
/// camera, and a test must open none.
#[cfg(target_os = "linux")]
#[test]
fn a_camera_that_is_not_there_is_said_in_plain_words() {
    let _encoders = ENCODERS.read().unwrap_or_else(|e| e.into_inner());
    if !can_encode() {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let (_capture, source) =
        Capture::start(Choice::Device("/nonexistent/video0".into()), move |event| {
            if let Event::Stopped(why) = event {
                let _ = tx.send(why);
            }
        });
    let why = rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
    assert!(why == NOT_OPENED || why == NO_FFMPEG, "{why}");
    assert!(source.timed_frames().unwrap().is_closed());
}

#[test]
fn turned_off_while_opening_it_leaves_nothing_behind() {
    let _encoders = ENCODERS.read().unwrap_or_else(|e| e.into_inner());
    if !can_encode() {
        return;
    }
    for wait in [0, 30, 100, 160, 300] {
        let (capture, source, _seen) = test_camera();
        thread::sleep(Duration::from_millis(wait));
        let shared = capture.shared.clone();
        drop(capture);
        assert!(shared.camera.id().is_none() && shared.encoder.id().is_none());
        // Nothing is started afterwards either.
        thread::sleep(Duration::from_millis(300));
        assert!(shared.camera.id().is_none() && shared.encoder.id().is_none());
        assert!(source.timed_frames().unwrap().is_closed());
    }
}

#[test]
fn sends_what_the_library_wants_and_it_decodes() {
    let _encoders = ENCODERS.read().unwrap_or_else(|e| e.into_inner());
    if !can_encode() {
        return;
    }
    let (capture, source, seen) = test_camera();
    let units = source.timed_frames().unwrap();
    assert_eq!(source.rtp_timestamp_stride(), 4500);
    let (decoded, frames) = mpsc::channel();
    let picture = picture::Picture::start(move |event| {
        if let picture::Event::Frame(frame) = event {
            let _ = decoded.send(frame);
        }
    });
    let mut last = None;
    let start = Instant::now();
    let mut count = 0;
    while count < 40 {
        let unit = unit(&units);
        assert!(unit.captured_at.is_some());
        assert!(last.is_none_or(|t| unit.timestamp > t));
        last = Some(unit.timestamp);
        for nal in split_annexb(&unit.data) {
            if nal_unit_type(nal) == 7 {
                // Constrained Baseline, level 3.1.
                // The others choose the level and flags themselves.
                if cfg!(target_os = "linux") {
                    assert_eq!((nal[1], nal[2] & 0x40, nal[3]), (66, 0x40, 31));
                }
                assert_eq!(nal[1], 66);
                assert!(nal[3] <= 31, "level {}", nal[3]);
            }
        }
        if count == 0 {
            assert!(au_has_idr(&unit.data));
            assert!(split_annexb(&unit.data).any(|n| nal_unit_type(n) == 8));
        }
        picture
            .sink()
            .try_send(whatsapp_rust::voip::VideoFrame::new(unit.data))
            .unwrap();
        count += 1;
    }
    // 20 a second, though the camera gives 30.
    let took = start.elapsed();
    assert!(took > Duration::from_millis(1700), "{took:?}");
    let previews: Vec<Vec<u8>> = seen
        .try_iter()
        .map(|s| match s {
            Seen::Preview(_, rgba) => rgba,
            Seen::Stopped(_) => panic!("stopped"),
        })
        .collect();
    for _ in 0..10 {
        let frame = frames.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((frame.width, frame.height), (WIDTH, HEIGHT));
        // The pictures may have been skipped or not, but each is one of ours.
        let best = previews.iter().map(|p| difference(p, &frame.rgba)).min();
        assert!(best.unwrap() < 8, "{best:?}");
    }
    drop(capture);
}

#[test]
fn a_keyframe_comes_when_asked_for() {
    let _exclusive = ENCODERS.write().unwrap_or_else(|e| e.into_inner());
    assert!(
        can_encode(),
        "keyframe test requires a working video encoder"
    );
    let (capture, source, _seen) = test_camera();
    let units = source.timed_frames().unwrap();
    for _ in 0..5 {
        unit(&units);
    }
    let before = capture.shared.epoch.load(Relaxed);
    let asked = Instant::now();
    capture.keyframe();
    while !au_has_idr(&unit(&units).data) {}
    let elapsed = asked.elapsed();
    assert_ne!(
        capture.shared.epoch.load(Relaxed),
        before,
        "periodic keyframe"
    );
    // Before the periodic one, two seconds after the first.
    assert!(elapsed < Duration::from_millis(1500), "{elapsed:?}");
}

#[test]
fn units_nobody_takes_are_dropped_until_a_keyframe() {
    let _encoders = ENCODERS.read().unwrap_or_else(|e| e.into_inner());
    if !can_encode() {
        return;
    }
    let (_capture, source, _seen) = test_camera();
    let units = source.timed_frames().unwrap();
    // Opening takes a while: the wait starts once it sends.
    let deadline = Instant::now() + Duration::from_secs(10);
    while units.len() < UNITS {
        assert!(Instant::now() < deadline, "no access units");
        thread::sleep(Duration::from_millis(5));
    }
    thread::sleep(Duration::from_millis(600));
    // What was waiting, then nothing that builds on what was lost.
    for _ in 0..UNITS {
        unit(&units);
    }
    assert!(au_has_idr(&unit(&units).data));
}

#[test]
fn dropping_it_releases_the_camera_before_returning() {
    let _encoders = ENCODERS.read().unwrap_or_else(|e| e.into_inner());
    if !can_encode() {
        return;
    }
    let (capture, source, _seen) = test_camera();
    let units = source.timed_frames().unwrap();
    unit(&units);
    // Units left lying ask for a keyframe, which replaces the encoder, and
    // looking a process up takes a while on some systems.
    let taking = units.clone();
    thread::spawn(move || while taking.recv_blocking().is_ok() {});
    thread::sleep(RESTART_EVERY * 2);
    let (camera, encoder) = running(&capture);
    let (camera, encoder) = (child(camera), child(encoder));
    drop(capture);
    assert!(gone(&camera) && gone(&encoder));
    while units.try_recv().is_ok() {}
    assert!(units.is_closed());
}

#[test]
fn an_encoder_that_dies_is_replaced_starting_from_a_keyframe() {
    let _encoders = ENCODERS.read().unwrap_or_else(|e| e.into_inner());
    if !can_encode() {
        return;
    }
    let (capture, source, _seen) = test_camera();
    let units = source.timed_frames().unwrap();
    unit(&units);
    // Counted rather than told by its number, which the next may be given.
    let first = capture.shared.epoch.load(Relaxed);
    capture.shared.encoder.kill();
    let deadline = Instant::now() + Duration::from_secs(10);
    while capture.shared.epoch.load(Relaxed) == first {
        assert!(Instant::now() < deadline, "not replaced");
        unit(&units);
    }
    while !au_has_idr(&unit(&units).data) {}
}

#[test]
fn a_call_letting_go_of_the_source_turns_the_camera_off() {
    let _encoders = ENCODERS.read().unwrap_or_else(|e| e.into_inner());
    if !can_encode() {
        return;
    }
    let (capture, source, seen) = test_camera();
    let camera = child(running(&capture).0);
    drop(source);
    loop {
        match seen.recv_timeout(Duration::from_secs(5)).unwrap() {
            Seen::Stopped(why) => break assert_eq!(why, None),
            Seen::Preview(..) => {}
        }
    }
    assert!(gone(&camera));
    assert!(capture.shared.encoder.id().is_none());
}

/// A reader that gives a few bytes at a time.
struct Cut<'a>(&'a [u8], Random);

impl Read for Cut<'_> {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let n = (self.1.next(200) + 1).min(into.len()).min(self.0.len());
        into[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

fn read_all(from: impl Read) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    read_flv(from, |au| out.push(au));
    out
}

#[test]
fn takes_units_from_flv_however_it_is_cut() {
    let mut command = Command::new("ffmpeg");
    command
        .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=20")
        .args(["-frames:v", "50", "-pix_fmt", "yuv420p", "-c:v", "libx264"])
        .args(["-tune", "zerolatency", "-profile:v", "baseline", "-g", "10"])
        .args(["-f", "flv", "-"]);
    let Some(ran) = run(command, 0, ANSWER).filter(|ran| ran.succeeded) else {
        return;
    };
    let whole = read_all(&ran.out[..]);
    assert_eq!(whole.len(), 50);
    for (i, au) in whole.iter().enumerate() {
        assert!(au.starts_with(&[0, 0, 0, 1]));
        assert_eq!(au_has_idr(au), i % 10 == 0, "{i}");
        let has = |kind| split_annexb(au).any(|n| nal_unit_type(n) == kind);
        assert_eq!(has(7) && has(8), i % 10 == 0, "{i}");
    }
    for seed in 1..50 {
        assert_eq!(read_all(Cut(&ran.out, Random(seed))), whole);
    }
    // Cut short or damaged, it gives what it can and ends without a fuss.
    let mut random = Random(3);
    for _ in 0..2000 {
        let mut bytes = ran.out[..random.next(4000)].to_vec();
        for _ in 0..random.next(8) {
            if !bytes.is_empty() {
                let at = random.next(bytes.len());
                bytes[at] = random.next(256) as u8;
            }
        }
        read_all(&bytes[..]);
    }
    for len in 0..300 {
        let mut bytes: Vec<u8> = b"FLV\x01\x01\0\0\0\x09\0\0\0\0\x09\0\0".to_vec();
        bytes.extend((0..len).map(|_| random.next(256) as u8));
        read_all(&bytes[..]);
    }
}

#[test]
fn units_from_lengths_and_sets_from_the_record() {
    let record = [1, 66, 0xc0, 31, 0xff, 0xe1, 0, 2, 0x67, 1, 1, 0, 2, 0x68, 2];
    let (sets, length) = parameter_sets(&record).unwrap();
    assert_eq!(sets, [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2]);
    assert_eq!(length, 4);
    let idr = annex_b(&[0, 0, 0, 2, 0x65, 9], length, &sets).unwrap();
    assert_eq!(idr, [&sets[..], &[0, 0, 0, 1, 0x65, 9]].concat());
    let delta = annex_b(&[0, 0, 0, 2, 0x41, 9], length, &sets).unwrap();
    assert_eq!(delta, [0, 0, 0, 1, 0x41, 9]);
    // Lengths that lie.
    assert!(annex_b(&[0, 0, 0, 9, 0x41], length, &sets).is_none());
    assert!(annex_b(&[0xff, 0xff, 0xff, 0xff], length, &sets).is_none());
    assert!(annex_b(&[0, 0], length, &sets).is_none());
    assert!(annex_b(&[], length, &sets).is_none());
    for cut in 0..record.len() {
        parameter_sets(&record[..cut]);
    }
}

/// The library's splitter, for a bare H.264 stream. Not used to send (it
/// knows a unit ended only when the next begins), but what we'd rely on if we
/// ever had only such a stream.
#[test]
fn a_bare_stream_splits_the_same_however_it_is_cut() {
    let Some(want) = units("testsrc2=size=320x240:rate=20", 30, &["-g", "10"]) else {
        return;
    };
    let split = |bytes: &[u8], random: &mut Random| {
        let mut splitter = AnnexBAuSplitter::default();
        let mut out = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let n = (random.next(300) + 1).min(rest.len());
            splitter.push(&rest[..n], &mut out);
            rest = &rest[n..];
        }
        out.extend(splitter.finish());
        out
    };
    // Again with every start code three bytes long, and with rubbish ahead.
    let short: Vec<Vec<u8>> = want
        .iter()
        .map(|au| {
            split_annexb(au)
                .flat_map(|nal| [&[0, 0, 1], nal].concat())
                .collect()
        })
        .collect();
    let mut random = Random(11);
    for stream in [&want, &short] {
        let bytes = stream.concat();
        for _ in 0..40 {
            assert_eq!(split(&bytes, &mut random), *stream);
        }
        let dirty = [&[9, 9, 0, 0, 7][..], &bytes].concat();
        let got = split(&dirty, &mut random);
        assert_eq!(got.last(), stream.last());
        assert_eq!(got.len(), stream.len());
    }
    for _ in 0..200 {
        let rubbish: Vec<u8> = (0..random.next(3000))
            .map(|_| [0, 0, 1, 0x65, 0x67, 0xff][random.next(6)])
            .collect();
        split(&rubbish, &mut random);
    }
}

/// Processor time a process has used, in seconds (100 ticks a second). Only
/// Linux says; elsewhere it reads as none.
fn used(pid: u32) -> f64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let fields: Vec<&str> = stat
        .rsplit(')')
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    let ticks = |i: usize| {
        fields
            .get(i)
            .and_then(|f| f.parse::<f64>().ok())
            .unwrap_or(0.)
    };
    (ticks(11) + ticks(12)) / 100.
}

fn spread(mut ms: Vec<f64>) -> String {
    ms.sort_by(f64::total_cmp);
    let at = |q: f64| ms[((ms.len() - 1) as f64 * q) as usize];
    format!(
        "median {:.1} ms, 95% {:.1} ms, worst {:.1} ms",
        at(0.5),
        at(0.95),
        at(1.)
    )
}

/// `cargo test -- --ignored --nocapture delays`
#[test]
#[ignore = "a measurement, not a check"]
fn delays_and_processor_use() {
    let (program, encoder) = tools(None).unwrap();
    println!("sending with {} of {program:?}", encoder.name());
    let asked = Instant::now();
    let (capture, source, seen) = test_camera();
    seen.recv_timeout(Duration::from_secs(10)).unwrap();
    println!("start to first frame: {:?}", asked.elapsed());
    let units = source.timed_frames().unwrap();
    let decoded = Arc::new(Mutex::new(Vec::new()));
    let into = decoded.clone();
    let picture = picture::Picture::start(move |event| {
        if let picture::Event::Frame(_) = event {
            into.lock().unwrap().push(Instant::now());
        }
    });
    let sink = picture.sink();
    let send = |data| {
        sink.try_send(whatsapp_rust::voip::VideoFrame::new(data))
            .unwrap()
    };
    for _ in 0..40 {
        send(unit(&units).data);
    }
    thread::sleep(Duration::from_millis(300));
    while units.try_recv().is_ok() {}
    let keyframe = loop {
        let data = unit(&units).data;
        if au_has_idr(&data) {
            break data;
        }
    };
    send(keyframe);
    thread::sleep(Duration::from_millis(20));
    while units.try_recv().is_ok() {}
    capture.keyframe();
    let keyframe = loop {
        let data = unit(&units).data;
        if au_has_idr(&data) {
            break data;
        }
    };
    send(keyframe);
    thread::sleep(Duration::from_millis(20));
    seen.try_iter().count();
    decoded.lock().unwrap().clear();
    let pids = <[u32; 2]>::from(running(&capture));
    let before = pids.map(used);
    let clock = Instant::now();
    let (mut arrived, mut sent, mut bytes) = (Vec::new(), Vec::new(), 0);
    while arrived.len() < 200 {
        let data = unit(&units).data;
        arrived.push(Instant::now());
        bytes += data.len();
        sent.push(Instant::now());
        send(data);
    }
    let seconds = clock.elapsed().as_secs_f64();
    let after = pids.map(used);
    thread::sleep(Duration::from_millis(300));
    let previews: Vec<Instant> = seen
        .try_iter()
        .filter_map(|s| match s {
            Seen::Preview(at, _) => Some(at),
            _ => None,
        })
        .collect();
    let ms = |from: &[Instant], to: &[Instant]| {
        to.iter()
            .zip(from)
            .map(|(to, from)| to.saturating_duration_since(*from).as_secs_f64() * 1000.)
            .collect::<Vec<_>>()
    };
    // Each unit is of the latest preview before it.
    let encode: Vec<f64> = arrived
        .iter()
        .filter_map(|at| previews.iter().rev().find(|p| *p <= at).map(|p| *at - *p))
        .map(|d| d.as_secs_f64() * 1000.)
        .collect();
    let shown = decoded.lock().unwrap().clone();
    println!("camera frame to access unit: {}", spread(encode));
    println!(
        "access unit to decoded frame: {}",
        spread(ms(&sent, &shown))
    );
    println!(
        "{} frames in {seconds:.2} s, {} kbit/s; CPU camera {:.1}% encoder {:.1}% of one core",
        arrived.len(),
        (bytes as f64 * 8. / seconds / 1000.) as u32,
        (after[0] - before[0]) / seconds * 100.,
        (after[1] - before[1]) / seconds * 100.,
    );
    let pid = picture.decoder_id();
    let before = used(pid);
    let clock = Instant::now();
    for _ in 0..100 {
        send(unit(&units).data);
    }
    println!(
        "CPU decoder {:.1}% of one core",
        (used(pid) - before) / clock.elapsed().as_secs_f64() * 100.
    );
    let mut waits = Vec::new();
    for _ in 0..10 {
        // Keep taking them, so none is dropped meanwhile.
        for _ in 0..12 {
            unit(&units);
        }
        let asked = Instant::now();
        capture.keyframe();
        while !au_has_idr(&unit(&units).data) {}
        waits.push(asked.elapsed().as_secs_f64() * 1000.);
    }
    println!("keyframe on demand: {}", spread(waits));
    drop(capture);
    // The biggest the other side sends.
    let big =
        crate::calls::picture::tests::units("testsrc2=size=1280x720:rate=20", 200, &["-b:v", "2M"])
            .unwrap();
    decoded.lock().unwrap().clear();
    let mine = std::process::id();
    let (mut sent, mut before) = (Vec::new(), [0.; 2]);
    let mut clock = Instant::now();
    for (i, au) in big.into_iter().enumerate() {
        sent.push(Instant::now());
        send(au);
        thread::sleep(Duration::from_millis(50));
        // Past the new decoder's start.
        if i == 20 {
            before = [used(picture.decoder_id()), used(mine)];
            clock = Instant::now();
        }
    }
    let seconds = clock.elapsed().as_secs_f64();
    let shown = decoded.lock().unwrap().clone();
    println!(
        "720p access unit to decoded frame: {}",
        spread(ms(&sent, &shown))
    );
    println!(
        "720p CPU decoder {:.1}%, wasabi's own threads {:.1}% of one core",
        (used(picture.decoder_id()) - before[0]) / seconds * 100.,
        (used(mine) - before[1]) / seconds * 100.,
    );
}

/// Written past the test harness, so that it shows on a passing run too.
fn report(line: &str) {
    let _ = writeln!(io::stderr(), "call camera: {line}");
}

#[test]
fn every_encoder_that_works_here_gives_units_we_can_send() {
    let _encoders = ENCODERS.read().unwrap_or_else(|e| e.into_inner());
    let mut worked = 0;
    for program in programs() {
        for &encoder in system::ENCODERS {
            if !lists(&program, "-encoders", encoder.name()) {
                continue;
            }
            if !encoder.works(&program) {
                report(&format!("{} does not run here", encoder.name()));
                continue;
            }
            let flv = encoder.try_out(&program, 50);
            let mut units = Vec::new();
            read_flv(Cursor::new(flv), |au| units.push(au));
            // `ffmpeg` may spend the first picture on finding what it is fed.
            assert!(matches!(units.len(), 49 | 50), "{}", encoder.name());
            for (i, au) in units.iter().enumerate() {
                assert!(au.starts_with(&[0, 0, 0, 1]));
                let has = |kind| split_annexb(au).any(|n| nal_unit_type(n) == kind);
                // A keyframe every two seconds, and no sooner is needed.
                if i % 40 == 0 {
                    assert!(au_has_idr(au), "{} {i}", encoder.name());
                }
                assert!(!au_has_idr(au) || has(7) && has(8), "{}", encoder.name());
            }
            let sps = split_annexb(&units[0])
                .find(|n| nal_unit_type(n) == 7)
                .unwrap();
            let kinds: Vec<u8> = split_annexb(&units[0]).map(nal_unit_type).collect();
            report(&format!(
                "{} runs: profile {}, constraints {:#04x}, level {}, first unit {kinds:?}",
                encoder.name(),
                sps[1],
                sps[2],
                sps[3],
            ));
            assert_eq!(sps[1], 66, "{}", encoder.name());
            worked += 1;
        }
        if worked > 0 {
            break;
        }
    }
    let chosen = tools(None).map(|(_, e)| e.name());
    report(&format!("sends with {chosen:?}"));
    assert_eq!(worked > 0, chosen.is_some());
}

/// An FLV stream of these video tags.
fn flv(tags: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = b"FLV\x01\x01\0\0\0\x09\0\0\0\0".to_vec();
    for (kind, data) in tags {
        let body = [&[0x17, *kind, 0, 0, 0], *data].concat();
        out.push(9);
        out.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        out.extend_from_slice(&[0; 7]);
        out.extend_from_slice(&body);
        out.extend_from_slice(&(body.len() as u32 + 11).to_be_bytes());
    }
    out
}

/// What the muxer writes for an encoder that doesn't say its parameter sets
/// ahead (some of Media Foundation's).
#[test]
fn takes_units_from_an_encoder_that_says_its_sets_late() {
    let inline: &[u8] = &[0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 9];
    let want = [
        0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 9,
    ];
    // An empty record, then units as they are.
    let got = read_all(&flv(&[(0, &[]), (1, inline)])[..]);
    assert_eq!(got, [want.to_vec()]);
    // A record that comes later, then units by their lengths.
    let record: &[u8] = &[1, 66, 0xc0, 31, 0xff, 0xe1, 0, 2, 0x67, 1, 1, 0, 2, 0x68, 2];
    let got = read_all(&flv(&[(0, &[]), (0, record), (1, &[0, 0, 0, 2, 0x65, 9])])[..]);
    assert_eq!(got, [want.to_vec()]);
    // With a record, four bytes of length that look like a start code are one.
    let got = read_all(&flv(&[(0, record), (1, &[0, 0, 0, 1, 0x41])])[..]);
    assert_eq!(got, [vec![0, 0, 0, 1, 0x41]]);
}

/// Slices, delimiters and supplemental data all stay in one unit.
#[test]
fn keeps_every_part_of_a_picture_together() {
    let record: &[u8] = &[1, 66, 0xc0, 31, 0xff, 0xe1, 0, 2, 0x67, 1, 1, 0, 2, 0x68, 2];
    let parts = [[0x09, 0xf0], [0x06, 5], [0x65, 1], [0x65, 2]];
    let data: Vec<u8> = parts
        .iter()
        .flat_map(|p| [&[0, 0, 0, 2], &p[..]].concat())
        .collect();
    let got = read_all(&flv(&[(0, record), (1, &data)])[..]);
    let types: Vec<u8> = split_annexb(&got[0]).map(nal_unit_type).collect();
    assert_eq!(types, [7, 8, 9, 6, 5, 5]);
}

/// A child nobody listens to any more must end, or a killed wasabi would
/// leave the camera on.
#[test]
fn the_camera_ends_when_its_pipe_closes() {
    let _encoders = ENCODERS.read().unwrap_or_else(|e| e.into_inner());
    let Some((program, encoder)) = tools(None) else {
        return;
    };
    let mut capture = Command::new(&program);
    capture
        .args(camera_args(CAMERA, &test_input()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = start_child(&mut capture).unwrap();
    let mut output = child.stdout.take().unwrap();
    let (first, read) = mpsc::channel();
    thread::spawn(move || {
        let whole = output.read_exact(&mut vec![0; (WIDTH * HEIGHT * 4) as usize]);
        // Dropped here: from now nobody reads.
        drop(output);
        let _ = first.send(whole.is_ok());
    });
    let whole = read.recv_timeout(Duration::from_secs(10));
    if whole != Ok(true) {
        let _ = child.kill();
    }
    assert_eq!(whole, Ok(true), "no picture");
    ends(child);
    // The encoder's input and output both go.
    let mut encode = Command::new(&program);
    encode
        .args(encoder_args(CAMERA, encoder))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = start_child(&mut encode).unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take();
    let (fed, written) = mpsc::channel();
    thread::spawn(move || {
        let _ = input.write_all(&vec![0; (WIDTH * HEIGHT * 4) as usize]);
        drop((input, output));
        let _ = fed.send(());
    });
    let _ = written.recv_timeout(Duration::from_secs(10));
    ends(child);
}

fn ends(mut child: std::process::Child) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("still running");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Written after `ffmpeg`'s libavdevice/dshow.c.
const DSHOW: &str = concat!(
    "[dshow @ 000001f2a9c4e500] \"Integrated Camera\" (video)\r\n",
    "[dshow @ 000001f2a9c4e500]   Alternative name \"@device_pnp_\\\\?\\usb#vid_04f2&pid_b6d9&mi_00#6&1a2b&0&0000#{65e8773d-8f56-11d0-a3b9-00a0c9223196}\\global\"\r\n",
    "[dshow @ 000001f2a9c4e500] \"OBS Virtual Camera\" (none)\r\n",
    "[dshow @ 000001f2a9c4e500]   Alternative name \"@device_sw_{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}\"\r\n",
    "[in#0 @ 000001f2a9c4e500] \"Caméra \"HD\" : 网络摄像头\" (video, audio)\r\n",
    "[in#0 @ 000001f2a9c4e500]   Alternative name \"@device_pnp_one\"\r\n",
    "[in#0 @ 000001f2a9c4e500] \"Integrated Camera\" (video)\r\n",
    "[in#0 @ 000001f2a9c4e500]   Alternative name \"@device_pnp_two\"\r\n",
    "[dshow @ 000001f2a9c4e500] \"Mikrofon (Realtek Audio)\" (audio)\r\n",
    "[dshow @ 000001f2a9c4e500]   Alternative name \"@device_cm_{33D9A762-90C8-11D0-BD43-00A0C911CE86}\\wave_{1}\"\r\n",
    "[dshow @ 000001f2a9c4e500] \"マイク\" (none)\r\n",
    "[dshow @ 000001f2a9c4e500]   Alternative name \"@device_cm_{33D9A762-90C8-11D0-BD43-00A0C911CE86}\\wave_{2}\"\r\n",
    "[in#0 @ 000001f2a9c4e500] Error opening input: Immediate exit requested\r\n",
    "Error opening input file dummy.\r\n",
);

#[test]
fn finds_the_cameras_in_what_windows_lists() {
    let found = dshow::parse(DSHOW);
    let names: Vec<&str> = found.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Integrated Camera",
            "OBS Virtual Camera",
            "Caméra \"HD\" : 网络摄像头",
            "Integrated Camera 2"
        ]
    );
    assert_eq!(found[3].path, Path::new("@device_pnp_two"));
    // Real cameras before software ones; a chosen one alone, by name or by
    // what opens it.
    let all = dshow::order(found.clone(), None);
    assert!(all[3].to_string_lossy().starts_with("@device_sw"));
    for wanted in ["Integrated Camera 2", "@device_pnp_two"] {
        let chosen = dshow::order(found.clone(), Some(Path::new(wanted)));
        assert_eq!(chosen, [PathBuf::from("@device_pnp_two")]);
    }
    assert_eq!(dshow::order(found, Some(Path::new("Unplugged"))), all);
    assert!(dshow::parse("Could not enumerate video devices (or none found).").is_empty());
}

#[test]
fn reads_the_older_windows_list_too() {
    let found = dshow::parse(
        "[dshow @ 01] DirectShow video devices (some may be both video and audio devices)\n\
         [dshow @ 01]  \"USB-Kamera\"\n\
         [dshow @ 01]     Alternative name \"@device_pnp_usb\"\n\
         [dshow @ 01] DirectShow audio devices\n\
         [dshow @ 01]  \"Mikrofon\"\n\
         [dshow @ 01]     Alternative name \"@device_cm_x\"\n",
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, Path::new("@device_pnp_usb"));
}

#[test]
fn asks_windows_for_common_modes_and_then_any() {
    let inputs = dshow::inputs(Path::new("@device_pnp_one"));
    assert_eq!(inputs.len(), 3);
    for input in &inputs {
        assert_eq!(input.last().unwrap(), "video=@device_pnp_one");
    }
    assert!(!inputs[2].contains(&"-video_size".into()));
}

/// Written after `ffmpeg`'s libavdevice/avfoundation.m.
const AVF: &str = "\
[AVFoundation indev @ 0x7f8] AVFoundation video devices:
[AVFoundation indev @ 0x7f8] [0] FaceTime HDカメラ
[AVFoundation indev @ 0x7f8] [1] Caméra de « Zoë » : iPhone
[AVFoundation indev @ 0x7f8] [2] 4K Webcam
[AVFoundation indev @ 0x7f8] [3] FaceTime HDカメラ
[AVFoundation indev @ 0x7f8] [4] Capture screen 0
[AVFoundation indev @ 0x7f8] [5] Capture screen 1
[AVFoundation indev @ 0x7f8] AVFoundation audio devices:
[AVFoundation indev @ 0x7f8] [0] MacBook Proのマイク
[in#0 @ 0x600] Error opening input: Input/output error
";

#[test]
fn finds_the_cameras_in_what_macos_lists_and_never_a_screen() {
    let found = avfoundation::parse(AVF);
    let numbers: Vec<u32> = found.iter().map(|f| f.0).collect();
    assert_eq!(numbers, [0, 1, 2, 3]);
    let all = avfoundation::order(&found, None);
    // By name, except where a name can't say which.
    let want = [
        "default",
        "FaceTime HDカメラ",
        "Caméra de « Zoë » ",
        "2",
        "3",
    ];
    assert_eq!(all, want.map(PathBuf::from));
    let chosen = avfoundation::order(&found, Some(Path::new("FaceTime HDカメラ 2")));
    assert_eq!(chosen, [PathBuf::from("3")]);
    assert_eq!(
        avfoundation::order(&found, Some(Path::new("Unplugged"))),
        all
    );
    assert!(avfoundation::order(&[], None).is_empty());
    let input = avfoundation::inputs(&all[1]).remove(0);
    assert_eq!(input.last().unwrap(), "FaceTime HDカメラ:none");
}

/// `ffmpeg` 9.1 (Homebrew's) says more after each name.
#[test]
fn leaves_off_what_newer_builds_add_to_a_mac_cameras_name() {
    let found = avfoundation::parse(
        "[AVFoundation indev @ 0x7] AVFoundation video devices:
[AVFoundation indev @ 0x7] [0] FaceTime HD Camera  [uid:EAB7A68F] [serial:CC2]
[AVFoundation indev @ 0x7] [1] USB Camera [2]  [uid:0x14100000046d0825]
[AVFoundation indev @ 0x7] [2] Capture screen 0
",
    );
    assert_eq!(
        found,
        [
            (0, "FaceTime HD Camera".to_owned()),
            (1, "USB Camera [2]".to_owned())
        ]
    );
}

#[test]
fn takes_a_mode_the_mac_camera_says_it_has() {
    let said = "\
[avfoundation @ 0x1] Selected framerate (30.000000) is not supported by the device.
[avfoundation @ 0x1] Supported modes:
[avfoundation @ 0x1]   320x240@[15.000000 30.000000]fps
[avfoundation @ 0x1]   1920x1080@[15.000000 30.000030]fps
[avfoundation @ 0x1]   1280x720@[15.000000 30.000030]fps
[avfoundation @ 0x1]   640x480@[5.000000 10.000000]fps
[in#0 @ 0x2] Error opening input: Input/output error
";
    let input = avfoundation::other_input(Path::new("X"), said).unwrap();
    let after = |option: &str| {
        let at = input.iter().position(|a| a == option).unwrap();
        input[at + 1].clone()
    };
    assert_eq!(after("-video_size"), "1280x720");
    assert_eq!(after("-framerate"), "30.000030");
    // Only small ones: the biggest of them.
    let small = "  160x120@[30.000000 30.000000]fps\n  320x240@[30.000000 30.000000]fps\n";
    let input = avfoundation::other_input(Path::new("X"), small).unwrap();
    assert!(input.contains(&"320x240".into()));
    assert!(avfoundation::other_input(Path::new("X"), "No such device").is_none());
}

#[test]
fn a_mac_that_refuses_says_where_to_allow_it() {
    let refused = "[avfoundation @ 0x1] Failed to create AV capture input device: Cannot use X";
    assert!(avfoundation::failed(refused, false).contains("Privacy & Security"));
    assert!(avfoundation::failed("", true).contains("Privacy & Security"));
    assert_eq!(avfoundation::failed("Device not found", false), NOT_OPENED);
}

#[test]
fn the_list_is_kept_and_looked_up_again_behind() {
    static LISTED: listing::Listed = listing::Listed::new();
    let camera = |name: &str| Camera {
        name: name.into(),
        path: name.into(),
    };
    let one = vec![camera("one")];
    let first = LISTED.get(move || one);
    assert_eq!(first[0].name, "one");
    let (go, wait) = mpsc::channel::<()>();
    let two = vec![camera("two")];
    let asked = Instant::now();
    // The old answer at once, while the new one is looked up.
    let again = LISTED.get(move || {
        let _ = wait.recv();
        two
    });
    assert_eq!(again[0].name, "one");
    assert!(asked.elapsed() < Duration::from_secs(1));
    go.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while LISTED.get(Vec::new).first().is_none_or(|c| c.name != "two") {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
}

/// The system's own list, printed to compare with what the parsers expect.
/// Listing opens nothing.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn the_systems_list_of_cameras_can_be_asked_for() {
    let input = if cfg!(windows) { "dummy" } else { "" };
    let Some(said) = listing::ask(system::DEVICE, input) else {
        report(&format!("no ffmpeg here has {}", system::DEVICE));
        return;
    };
    for line in said.lines() {
        report(&format!("listed: {line}"));
    }
    let found = system::found(None).unwrap();
    report(&format!("to try: {found:?}"));
    let cameras = cameras();
    report(&format!("cameras: {cameras:?}"));
    assert!(
        cameras
            .iter()
            .all(|c| !c.name.starts_with("Capture screen"))
    );
}

#[test]
fn a_child_that_does_not_end_is_not_waited_for() {
    let mut command = Command::new("ffmpeg");
    command.args(["-v", "error", "-nostdin", "-re", "-f", "lavfi", "-i"]);
    command.args(["color=size=16x16", "-f", "null", "-"]);
    let asked = Instant::now();
    assert!(run(command, 0, Duration::from_millis(500)).is_none());
    assert!(asked.elapsed() < Duration::from_secs(5));
}

/// An encoder held still stands for one that hangs.
#[cfg(unix)]
#[test]
fn an_encoder_that_gives_nothing_is_replaced() {
    let _encoders = ENCODERS.read().unwrap_or_else(|e| e.into_inner());
    if !can_encode() {
        return;
    }
    let (capture, source, _seen) = test_camera();
    let units = source.timed_frames().unwrap();
    unit(&units);
    let first = capture.shared.epoch.load(Relaxed);
    let pid = capture.shared.encoder.id().unwrap().to_string();
    let mut hold = Command::new("kill");
    hold.args(["-STOP", &pid]);
    assert!(run(hold, 0, ANSWER).unwrap().succeeded);
    let deadline = Instant::now() + STUCK * 3;
    while capture.shared.epoch.load(Relaxed) == first {
        assert!(Instant::now() < deadline, "not replaced");
        let _ = units.try_recv();
        thread::sleep(Duration::from_millis(5));
    }
    // What the old one left, then the new one's first.
    while !au_has_idr(&unit(&units).data) {}
}

#[test]
fn a_screen_is_sent_whole_and_a_camera_fills_the_picture() {
    let filter = |shape| {
        let args = camera_args(shape, &[]);
        let at = args.iter().position(|a| a == "-vf").unwrap();
        args[at + 1].to_str().unwrap().to_owned()
    };
    assert!(filter(SCREEN).contains("pad=1280:720"));
    assert!(!filter(SCREEN).contains("crop"));
    assert!(filter(CAMERA).contains("crop=640:360"));
}

#[cfg(not(any(windows, target_os = "macos")))]
#[test]
fn wayland_is_told_apart_instead_of_sending_black() {
    assert!(linux::screen_on(true, Some(":0".into()), None).is_err());
    assert!(linux::screen_on(false, None, None).is_err());
    let args = linux::screen_on(false, Some(":7".into()), None).unwrap();
    assert_eq!(args.last().unwrap(), ":7");
    assert!(!args.contains(&"-window_id".into()));
    let args = linux::screen_on(false, Some(":7".into()), Some("42")).unwrap();
    let at = args.iter().position(|a| a == "-window_id").unwrap();
    assert_eq!(args[at + 1], "42");
}

#[cfg(not(any(windows, target_os = "macos")))]
#[test]
fn windows_are_read_from_what_xprop_says() {
    let said = |state: &str, class: &str| {
        format!(
            "_NET_WM_NAME = \"Caf\u{e9} \\\"menu\\\"\"\nWM_NAME = \"Cafe\"\n\
             WM_CLASS = \"{class}\", \"{class}\"\n_NET_WM_STATE = {state}\n"
        )
    };
    let found = linux::window_from("0x2a", &said("", "editor")).unwrap();
    assert_eq!((&*found.id, &*found.title), ("42", "Caf\u{e9} \"menu\""));
    assert!(linux::window_from("0x2a", &said("_NET_WM_STATE_HIDDEN", "editor")).is_none());
    assert!(linux::window_from("0x2a", &said("", "wasabi")).is_none());
    let old = "_NET_WM_NAME:  not found.\nWM_NAME = \"xterm\"\n";
    assert_eq!(linux::window_from("0x1", old).unwrap().title, "xterm");
    assert!(linux::window_from("0x1", "WM_NAME:  not found.\n").is_none());
}

#[test]
fn windows_are_read_from_what_powershell_says() {
    let said = "12 65538 Notes - a b\r\n7 9 wasabi\r\nrubbish\r\n5 0x3 bad\r\n";
    let found = dshow::windows_from(said, 7);
    assert_eq!(found.len(), 1);
    assert_eq!((&*found[0].id, &*found[0].title), ("65538", "Notes - a b"));
}

/// Captures a window of the display it is run on, see below.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "captures a window of the screen it is run on"]
fn a_window_is_captured_and_encoded() {
    let window = windows().pop().expect("a window");
    println!("capturing {window:?}");
    let (_capture, source) = Capture::start(Choice::Screen(Some(window.id)), |event| {
        if let Event::Stopped(why) = event {
            println!("stopped: {why:?}");
        }
    });
    assert!(au_has_idr(&unit(&source.timed_frames().unwrap()).data));
}

/// Captures the display it is run on, so it is asked for by name:
/// `xvfb-run cargo test -- --ignored the_screen_is_captured`.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "captures the screen it is run on"]
fn the_screen_is_captured_and_encoded() {
    let (tx, rx) = mpsc::channel();
    let (capture, source) = Capture::start(Choice::Screen(None), move |event| {
        let _ = tx.send(matches!(event, Event::Preview(_)));
    });
    let first = unit(&source.timed_frames().unwrap());
    assert!(au_has_idr(&first.data));
    let size = &capture.shared.shape;
    assert_eq!((size.width, size.height), (1280, 720));
    drop(capture);
    // No picture of the screen is drawn on the screen.
    assert!(!rx.try_iter().any(|preview| preview));
}
