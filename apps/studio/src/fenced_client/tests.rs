use super::*;
use std::{fs as files, io::Seek, os::unix::fs::symlink};

#[test]
fn only_an_exact_compile_time_sha256_can_select_a_candidate() {
    assert_eq!(digest_pin(None), Err(Error::Pin));
    for invalid in [
        "",
        "unsafe",
        &"x".repeat(64),
        &"A".repeat(64),
        &"0".repeat(63),
    ] {
        assert_eq!(digest_pin(Some(invalid)), Err(Error::Pin));
    }
    assert_eq!(digest_pin(Some(&"1f".repeat(32))), Ok([0x1f; 32]));
}

#[test]
fn fixed_sibling_rejects_missing_symlink_directory_and_oversized_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(NAME);
    assert!(matches!(
        sibling(dir.path(), Wire::Lifecycle),
        Err(Error::Sibling)
    ));

    let other = dir.path().join("elsewhere");
    files::write(&other, [0x11; 128]).unwrap();
    symlink(&other, &path).unwrap();
    assert!(matches!(
        sibling(dir.path(), Wire::Lifecycle),
        Err(Error::Sibling)
    ));
    files::remove_file(&path).unwrap();

    files::create_dir(&path).unwrap();
    assert!(matches!(
        sibling(dir.path(), Wire::Lifecycle),
        Err(Error::Sibling)
    ));
    files::remove_dir(&path).unwrap();

    fs::mkfifoat(CWD, path.as_path(), Mode::RUSR | Mode::WUSR).unwrap();
    assert!(matches!(
        sibling(dir.path(), Wire::Lifecycle),
        Err(Error::Sibling)
    ));
    files::remove_file(&path).unwrap();

    let sparse = File::create(&path).unwrap();
    sparse.set_len(MAX_HOST_BYTES + 1).unwrap();
    assert!(matches!(
        sibling(dir.path(), Wire::Lifecycle),
        Err(Error::Sibling)
    ));
    let alias = dir.path().join("directory-alias");
    symlink(dir.path(), &alias).unwrap();
    assert!(matches!(
        sibling(&alias, Wire::Lifecycle),
        Err(Error::Sibling)
    ));
}

#[test]
fn substituted_candidate_and_non_elf_are_rejected_without_execution() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(NAME);
    let non_elf = [0xa5; 128];
    files::write(&path, non_elf).unwrap();
    let pinned: [u8; 32] = Sha256::digest(non_elf).into();
    assert!(matches!(
        stage(sibling(dir.path(), Wire::Lifecycle).unwrap(), pinned),
        Err(Error::Sibling)
    ));
    let mut data = [0x22; 128];
    data[..4].copy_from_slice(b"\x7fELF");
    files::write(&path, data).unwrap();
    assert!(matches!(
        stage(sibling(dir.path(), Wire::Lifecycle).unwrap(), pinned),
        Err(Error::Digest)
    ));
}

#[test]
fn the_staged_inode_stays_exact_after_the_sibling_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(NAME);
    let mut data = [0x22; 128];
    data[..4].copy_from_slice(b"\x7fELF");
    files::write(&path, data).unwrap();
    let pin = Sha256::digest(data).into();
    let mut image = stage(sibling(dir.path(), Wire::Lifecycle).unwrap(), pin).unwrap();
    files::rename(&path, dir.path().join("old")).unwrap();
    files::write(&path, [0x33; 128]).unwrap();
    image.rewind().unwrap();
    let mut observed = Vec::new();
    image.read_to_end(&mut observed).unwrap();
    assert_eq!(observed, data);
    assert!(
        fs::fcntl_get_seals(&image)
            .unwrap()
            .contains(SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL)
    );
    // The authenticated staged bytes are not a runnable logical program and
    // this test deliberately never calls Command.
}

#[test]
fn protocol_handles_fragmented_ready_and_requires_stopped_then_eof_and_clean_exit() {
    let mut startup = Transcript::new(READY);
    startup.bytes(&READY[..4]).unwrap();
    assert_eq!(startup.complete(ProcessState::Running, false), Ok(false));
    startup.bytes(&READY[4..]).unwrap();
    assert_eq!(startup.complete(ProcessState::Running, false), Ok(true));
    assert_eq!(
        startup.complete(ProcessState::Finished, false),
        Err(Error::Exit)
    );

    let mut shutdown = Transcript::new(STOPPED);
    shutdown.bytes(STOPPED).unwrap();
    assert_eq!(shutdown.complete(ProcessState::Running, false), Ok(false));
    assert_eq!(shutdown.complete(ProcessState::Finished, false), Ok(false));
    shutdown.eof = true;
    assert_eq!(shutdown.complete(ProcessState::Finished, false), Ok(true));
    assert_eq!(
        shutdown.complete(ProcessState::Failed, false),
        Err(Error::Exit)
    );
}

#[test]
fn protocol_refuses_timeout_early_eof_malformed_or_trailing_output() {
    let mut ready = Transcript::new(READY);
    assert_eq!(
        ready.complete(ProcessState::Running, true),
        Err(Error::Timeout)
    );
    ready.eof = true;
    assert_eq!(
        ready.complete(ProcessState::Finished, false),
        Err(Error::Protocol)
    );

    for wrong in [
        b"READY\n".as_slice(),
        STOPPED,
        b"WASABI_FIXTURE_HOST_V1 READY\r\n",
        &[0xff],
    ] {
        assert_eq!(Transcript::new(READY).bytes(wrong), Err(Error::Protocol));
    }
    let mut stop = Transcript::new(STOPPED);
    stop.bytes(STOPPED).unwrap();
    assert_eq!(stop.bytes(b"\n"), Err(Error::Protocol));
    assert_eq!(
        Transcript::new(STOPPED).bytes(&[0; 64]),
        Err(Error::Protocol)
    );
    assert_eq!(
        stop.complete(ProcessState::Running, true),
        Err(Error::Timeout)
    );
}

#[test]
fn stopped_fixture_banner_does_not_claim_a_logged_out_client_and_closes_scratch() {
    let scratch = tempfile::tempdir_in("/tmp").unwrap();
    let path = scratch.path().to_owned();
    let studio = Studio::open_durable(&path.join("sqlite-fixture")).unwrap();
    let mut app = FencedStudio {
        studio,
        host: None,
        readiness: readiness_panel::Panel::default(),
        scratch: Some(scratch),
        host_failed: true,
    };
    let ctx = Context::default();
    let frame = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        },
        |ctx| app.show(ctx),
    );
    let label = |text| {
        frame
            .shapes
            .iter()
            .any(|item| has_text(&item.shape, text, true))
    };
    assert!(label(UNAVAILABLE));
    assert!(!label(LOGGED_OUT));
    assert_eq!(app.shutdown(), Err(Error::Exit));
    assert!(!path.exists());
}

#[test]
fn fixture_working_directory_is_private_from_creation() {
    let scratch = private_scratch().expect("create isolated working directory");
    assert_eq!(scratch.path().parent(), Some(std::path::Path::new("/tmp")));
    let metadata = std::fs::symlink_metadata(scratch.path()).unwrap();
    assert!(metadata.is_dir());
    assert_eq!(metadata.permissions().mode() & 0o7777, 0o700);
    assert!(std::fs::read_dir(scratch.path()).unwrap().next().is_none());
    scratch.close().unwrap();
}

#[test]
fn preflight_binary_and_digest_are_selected_separately_without_fallback() {
    let old = "a1".repeat(32);
    let newer = "f2".repeat(32);
    assert!(matches!(
        Wire::selected(Some(&old), None),
        Ok((Wire::Lifecycle, pin)) if pin == [0xa1; 32],
    ));
    assert!(matches!(
        Wire::selected(Some(&old), Some(&newer)),
        Ok((Wire::Preflight, pin)) if pin == [0xf2; 32],
    ));
    assert!(matches!(
        Wire::selected(Some(&old), Some("bad")),
        Err(Error::Pin)
    ));
    assert!(matches!(Wire::selected(None, None), Err(Error::Pin)));
    assert_ne!(Wire::Lifecycle.name(), Wire::Preflight.name());
    assert_eq!(Wire::Preflight.name(), "wasabi-closed-link-preflight-host");
}

#[test]
fn preflight_wire_requires_decimal_epoch_and_exact_complete_refusal() {
    let generation = AttemptGeneration::fixture(u64::MAX);
    let now = Instant::now();
    let request = readiness_wire::request(generation);
    assert_eq!(
        request,
        "WASABI_FIXTURE_PREFLIGHT_V1 PREFLIGHT 18446744073709551615\n"
    );
    let good =
        b"WASABI_FIXTURE_PREFLIGHT_V1 RESULT 18446744073709551615 NO_SOCKET_OR_LOGIN DENIED\n";
    assert!(good.len() <= readiness_wire::MAX_RESPONSE);
    let mut reply = readiness_wire::Reply::new(generation, now);
    assert_eq!(reply.feed(None, now), Ok(None));
    assert_eq!(reply.feed(Some(&good[..16]), now), Ok(None));
    assert_eq!(reply.feed(Some(&good[16..]), now), Ok(Some(generation)));
    for wrong in [
        b"WASABI_FIXTURE_PREFLIGHT_V1 RESULT 7 NO_SOCKET_OR_LOGIN DENIED\n".as_slice(),
        READY,
        readiness_wire::STOPPED,
        b"WASABI_FIXTURE_PREFLIGHT_V1 RESULT 18446744073709551615 NO_SOCKET_OR_LOGIN CONNECTED\n",
        b"WASABI_FIXTURE_PREFLIGHT_V1 RESULT 18446744073709551615 NO_SOCKET_OR_LOGIN DENIED\n\n",
        b"WASABI_FIXTURE_PREFLIGHT_V1 RESULT 18446744073709551615 NO_SOCKET_OR_LOGIN DENIED\r\n",
        b"",
    ] {
        assert_eq!(
            readiness_wire::Reply::new(generation, now).feed(Some(wrong), now),
            Err(Error::Protocol),
        );
    }
    assert_eq!(
        readiness_wire::Reply::new(generation, now).feed(Some(good), now + Duration::from_secs(2)),
        Err(Error::Timeout),
    );
    let mut empty_eof = readiness_wire::Reply::new(generation, now);
    empty_eof.feed(Some(&good[..10]), now).unwrap();
    assert_eq!(empty_eof.feed(Some(b""), now), Err(Error::Protocol));
}

mod panel_checks {
    use super::*;
    use egui::{
        Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, ViewportEvent,
        ViewportId, vec2,
    };
    use std::{cell::RefCell, rc::Rc};

    const REVIEW: &str = "Closed fixture only; no device will be linked";
    const RESULT: &str = "Fixture is offline and signed out. No device was linked.";
    const FAILED: &str = "The readiness check could not be verified. No device was linked.";

    #[derive(Default)]
    struct Observed {
        validation: usize,
        requests: Vec<AttemptGeneration>,
        pending: bool,
        next: Option<Result<AttemptGeneration, Error>>,
        stop: usize,
    }

    struct ClosedMock(Rc<RefCell<Observed>>);
    impl ReviewedAdapter for ClosedMock {
        type Validated = AttemptGeneration;

        fn validate(
            &mut self,
            generation: AttemptGeneration,
        ) -> Result<Self::Validated, Rejection> {
            let mut state = self.0.borrow_mut();
            state.validation += 1;
            if state.pending {
                Err(Rejection::UnverifiedLauncher)
            } else {
                Ok(generation)
            }
        }

        fn submit(&mut self, validated: Self::Validated) -> Result<(), Rejection> {
            let mut state = self.0.borrow_mut();
            state.requests.push(validated);
            state.pending = true;
            Ok(())
        }
    }
    impl FixtureControl for ClosedMock {
        fn supports_preflight(&self) -> bool {
            true
        }
        fn preflight_pending(&self) -> bool {
            self.0.borrow().pending
        }
        fn poll(&mut self) -> Result<Option<AttemptGeneration>, Error> {
            let mut state = self.0.borrow_mut();
            match state.next.take() {
                Some(result) => {
                    state.pending = false;
                    result.map(Some)
                }
                None => Ok(None),
            }
        }
        fn stop(self: Box<Self>) -> Result<(), Error> {
            self.0.borrow_mut().stop += 1;
            Ok(())
        }
    }

    fn app() -> (Harness, Rc<RefCell<Observed>>) {
        let state = Rc::new(RefCell::new(Observed::default()));
        let stage = tempfile::tempdir_in("/tmp").unwrap();
        let studio = Studio::open_durable(&stage.path().join("sqlite-fixture")).unwrap();
        (
            Harness::new(FencedStudio {
                studio,
                host: Some(Box::new(ClosedMock(state.clone()))),
                readiness: readiness_panel::Panel::default(),
                scratch: Some(stage),
                host_failed: false,
            }),
            state,
        )
    }

    struct Harness {
        app: FencedStudio,
        ctx: Context,
        rendered: egui::FullOutput,
    }
    impl Harness {
        fn new(app: FencedStudio) -> Self {
            let mut frame = Self {
                app,
                ctx: Context::default(),
                rendered: egui::FullOutput::default(),
            };
            frame.run(Vec::new(), false);
            frame.run(Vec::new(), false);
            frame
        }

        fn run(&mut self, events: Vec<Event>, close: bool) {
            self.frame(events, Vec::new(), close);
        }

        fn frame(
            &mut self,
            events: Vec<Event>,
            dropped_files: Vec<egui::DroppedFile>,
            close: bool,
        ) {
            let mut input = RawInput {
                dropped_files,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
                events,
                ..Default::default()
            };
            if close {
                input
                    .viewports
                    .get_mut(&ViewportId::ROOT)
                    .unwrap()
                    .events
                    .push(ViewportEvent::Close);
            }
            self.rendered = self.ctx.run(input, |ctx| self.app.show(ctx));
        }

        fn find(&self, expected: &str) -> Option<Pos2> {
            fn find_one(shape: &Shape, clip: Rect, expected: &str) -> Option<Pos2> {
                match shape {
                    Shape::Text(text) if text.galley.text() == expected => {
                        let rect =
                            clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                        rect.is_positive().then_some(rect.center())
                    }
                    Shape::Vec(list) => list
                        .iter()
                        .find_map(|shape| find_one(shape, clip, expected)),
                    _ => None,
                }
            }
            self.rendered
                .shapes
                .iter()
                .find_map(|item| find_one(&item.shape, item.clip_rect, expected))
        }

        fn see(&self, text: &str) -> bool {
            self.rendered
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, text, false))
        }

        fn click(&mut self, text: &str) {
            let point = self
                .find(text)
                .unwrap_or_else(|| panic!("missing control {text}"));
            self.run(vec![Event::PointerMoved(point)], false);
            let point = self.find(text).unwrap_or(point);
            for pressed in [true, false] {
                self.run(
                    vec![Event::PointerButton {
                        pos: point,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    }],
                    false,
                );
            }
            self.run(vec![], false);
        }

        fn press(&mut self, key: Key) {
            for pressed in [true, false] {
                self.run(
                    vec![Event::Key {
                        key,
                        physical_key: Some(key),
                        pressed,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    }],
                    false,
                );
            }
            self.run(vec![], false);
        }

        fn open_review(&mut self) {
            self.click(readiness_panel::ACTION);
            assert!(self.see(REVIEW));
        }
    }

    #[test]
    fn foreground_review_pointer_keyboard_cancel_and_exact_refusal_use_the_actual_app() {
        let (mut driver, calls) = app();
        assert!(driver.see(LOGGED_OUT));
        driver.open_review();
        assert!(calls.borrow().requests.is_empty());
        // First Enter goes to the modal's explicit default Cancel, not Confirm.
        driver.press(Key::Enter);
        assert!(!driver.see(REVIEW));
        assert_eq!(calls.borrow().validation, 0);
        driver.open_review();
        driver.press(Key::Escape);
        assert!(!driver.see(REVIEW));
        driver.open_review();
        driver.click("Confirm");
        let current = calls.borrow().requests[0];
        assert!(!driver.see(RESULT));
        assert!(driver.find("Confirm").is_none());
        calls.borrow_mut().next = Some(Ok(current));
        driver.run(vec![], false);
        driver.run(vec![], false);
        assert!(driver.see(RESULT));
        assert!(!driver.see(REVIEW));
        assert!(driver.see(LOGGED_OUT));
        driver.run(vec![], false);
        assert_eq!(
            driver.ctx.memory(|memory| memory.focused()),
            driver.app.readiness.trigger_id()
        );
        driver.app.shutdown().unwrap();
        assert_eq!(calls.borrow().stop, 1);
    }

    #[test]
    fn wrong_generation_timeout_close_and_cancel_never_report_verified_or_replay() {
        let (mut driver, calls) = app();
        driver.open_review();
        driver.run(vec![], true);
        driver.run(vec![], false);
        assert!(!driver.see(REVIEW));
        assert!(calls.borrow().requests.is_empty());

        driver.open_review();
        driver.click("Confirm");
        let first = calls.borrow().requests[0];
        let different = AttemptGeneration::fixture(first.get().saturating_add(1));
        calls.borrow_mut().next = Some(Ok(different));
        driver.run(vec![], false);
        driver.run(vec![], false);
        assert!(driver.see(FAILED));
        assert!(!driver.see(RESULT));

        driver.open_review();
        driver.click("Confirm");
        let second = calls.borrow().requests[1];
        // Exact response and user cancellation arrive in one real frame.
        calls.borrow_mut().next = Some(Ok(second));
        driver.press(Key::Escape);
        driver.run(vec![], false);
        assert!(!driver.see(RESULT));

        driver.open_review();
        driver.click("Confirm");
        calls.borrow_mut().next = Some(Err(Error::Timeout));
        driver.run(vec![], false);
        driver.run(vec![], false);
        assert!(driver.see(FAILED));
        assert!(driver.see(UNAVAILABLE));
        assert!(!driver.see(RESULT));
        assert!(!driver.see(REVIEW));
        assert_eq!(calls.borrow().requests.len(), 3);
    }

    #[test]
    fn an_open_readiness_modal_shields_a_simultaneous_png_drop() {
        let (mut driver, calls) = app();
        let sample = tempfile::tempdir_in("/tmp").unwrap();
        let path = sample.path().join("readiness-input.png");
        {
            let mut encoder = png::Encoder::new(File::create(&path).unwrap(), 2, 2);
            encoder.set_color(png::ColorType::Rgba);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[180u8; 16]).unwrap();
        }
        let png = || egui::DroppedFile {
            path: Some(path.clone()),
            ..Default::default()
        };

        driver.open_review();
        driver.frame(vec![], vec![png()], false);
        for _ in 0..4 {
            driver.run(vec![], false);
            assert!(driver.see(REVIEW));
            assert!(!driver.see("Add a caption for this local image"));
        }
        assert!(calls.borrow().requests.is_empty());
        driver.press(Key::Escape);
        driver.frame(vec![], vec![png()], false);
        let until = Instant::now() + Duration::from_secs(2);
        while !driver.see("Add a caption for this local image") {
            assert!(
                Instant::now() < until,
                "valid dropped PNG did not enter the ordinary Studio modal"
            );
            driver.run(vec![], false);
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    #[ignore = "requires the separately compiled and digest-pinned genuine preflight sibling in this test executable's directory"]
    fn genuine_pinned_host_refuses_an_explicit_pointer_confirm_in_actual_studio_frames() {
        let mut driver = Harness::new(FencedStudio::open().unwrap());
        assert!(driver.see(LOGGED_OUT));
        driver.open_review();
        driver.press(Key::Escape);
        assert!(!driver.see(REVIEW));
        assert!(!driver.see(RESULT));
        driver.open_review();
        driver.click("Confirm");
        let until = Instant::now() + Duration::from_secs(3);
        while !driver.see(RESULT) {
            assert!(
                Instant::now() < until,
                "genuine preflight did not return exact refusal"
            );
            driver.run(vec![], false);
            thread::sleep(Duration::from_millis(8));
        }
        assert!(driver.see(LOGGED_OUT));
        assert!(!driver.see(REVIEW));
        driver.app.shutdown().unwrap();
    }
}
