use std::sync::Mutex;

use wacore::voip::AnnexBAuSplitter;

use super::*;
use crate::calls::picture;
use crate::calls::picture::tests::{Random, units};

fn can_encode() -> bool {
    tools(false).is_some()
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

fn gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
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
    let found = cameras_in(&system, &devices);
    let names: Vec<&str> = found.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["First", "Second"]);
    assert_eq!(found[0].path, devices.join("video2"));
    assert!(cameras_in(&dir.path().join("none"), &devices).is_empty());
}

#[test]
fn a_camera_that_is_not_there_is_said_in_plain_words() {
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
                assert_eq!((nal[1], nal[2] & 0x40, nal[3]), (66, 0x40, 31));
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
    if !can_encode() {
        return;
    }
    let (capture, source, _seen) = test_camera();
    let units = source.timed_frames().unwrap();
    for _ in 0..5 {
        unit(&units);
    }
    let asked = Instant::now();
    capture.keyframe();
    while !au_has_idr(&unit(&units).data) {}
    // Before the periodic one, two seconds after the first.
    assert!(
        asked.elapsed() < Duration::from_millis(1500),
        "{:?}",
        asked.elapsed()
    );
}

#[test]
fn units_nobody_takes_are_dropped_until_a_keyframe() {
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
    if !can_encode() {
        return;
    }
    let (capture, source, _seen) = test_camera();
    let units = source.timed_frames().unwrap();
    unit(&units);
    let (camera, encoder) = running(&capture);
    drop(capture);
    assert!(gone(camera) && gone(encoder));
    while units.try_recv().is_ok() {}
    assert!(units.is_closed());
}

#[test]
fn an_encoder_that_dies_is_replaced_starting_from_a_keyframe() {
    if !can_encode() {
        return;
    }
    let (capture, source, _seen) = test_camera();
    let units = source.timed_frames().unwrap();
    unit(&units);
    let first = capture.shared.encoder.id().unwrap();
    capture.shared.encoder.kill();
    while capture.shared.encoder.id().is_none_or(|id| id == first) {
        unit(&units);
    }
    while !au_has_idr(&unit(&units).data) {}
}

#[test]
fn a_call_letting_go_of_the_source_turns_the_camera_off() {
    if !can_encode() {
        return;
    }
    let (capture, source, seen) = test_camera();
    let (camera, _) = running(&capture);
    drop(source);
    loop {
        match seen.recv_timeout(Duration::from_secs(5)).unwrap() {
            Seen::Stopped(why) => break assert_eq!(why, None),
            Seen::Preview(..) => {}
        }
    }
    assert!(gone(camera));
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
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=20")
        .args(["-frames:v", "50", "-pix_fmt", "yuv420p", "-c:v", "libx264"])
        .args(["-tune", "zerolatency", "-profile:v", "baseline", "-g", "10"])
        .args(["-f", "flv", "-"])
        .output();
    let Some(out) = out.ok().filter(|o| o.status.success()) else {
        return;
    };
    let whole = read_all(&out.stdout[..]);
    assert_eq!(whole.len(), 50);
    for (i, au) in whole.iter().enumerate() {
        assert!(au.starts_with(&[0, 0, 0, 1]));
        assert_eq!(au_has_idr(au), i % 10 == 0, "{i}");
        let has = |kind| split_annexb(au).any(|n| nal_unit_type(n) == kind);
        assert_eq!(has(7) && has(8), i % 10 == 0, "{i}");
    }
    for seed in 1..50 {
        assert_eq!(read_all(Cut(&out.stdout, Random(seed))), whole);
    }
    // Cut short or damaged, it gives what it can and ends without a fuss.
    let mut random = Random(3);
    for _ in 0..2000 {
        let mut bytes = out.stdout[..random.next(4000)].to_vec();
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

/// Processor time a process has used, in seconds (100 ticks a second).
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
    let (program, encoder) = tools(false).unwrap();
    println!("sending with {} of {program:?}", encoder.name());
    let asked = Instant::now();
    let (capture, source, seen) = test_camera();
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
    println!(
        "DBG {} {} {:?} {:?}",
        shown.len(),
        sent.len(),
        shown.first().map(|s| s.duration_since(sent[0])),
        ms(&sent, &shown).iter().take(12).collect::<Vec<_>>()
    );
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
