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
    assert!(matches!(sibling(dir.path()), Err(Error::Sibling)));

    let other = dir.path().join("elsewhere");
    files::write(&other, [0x11; 128]).unwrap();
    symlink(&other, &path).unwrap();
    assert!(matches!(sibling(dir.path()), Err(Error::Sibling)));
    files::remove_file(&path).unwrap();

    files::create_dir(&path).unwrap();
    assert!(matches!(sibling(dir.path()), Err(Error::Sibling)));
    files::remove_dir(&path).unwrap();

    fs::mkfifoat(CWD, path.as_path(), Mode::RUSR | Mode::WUSR).unwrap();
    assert!(matches!(sibling(dir.path()), Err(Error::Sibling)));
    files::remove_file(&path).unwrap();

    let sparse = File::create(&path).unwrap();
    sparse.set_len(MAX_HOST_BYTES + 1).unwrap();
    assert!(matches!(sibling(dir.path()), Err(Error::Sibling)));
    let alias = dir.path().join("directory-alias");
    symlink(dir.path(), &alias).unwrap();
    assert!(matches!(sibling(&alias), Err(Error::Sibling)));
}

#[test]
fn substituted_candidate_and_non_elf_are_rejected_without_execution() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(NAME);
    let non_elf = [0xa5; 128];
    files::write(&path, non_elf).unwrap();
    let pinned: [u8; 32] = Sha256::digest(non_elf).into();
    assert!(matches!(
        stage(sibling(dir.path()).unwrap(), pinned),
        Err(Error::Sibling)
    ));
    let mut data = [0x22; 128];
    data[..4].copy_from_slice(b"\x7fELF");
    files::write(&path, data).unwrap();
    assert!(matches!(
        stage(sibling(dir.path()).unwrap(), pinned),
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
    let mut image = stage(sibling(dir.path()).unwrap(), pin).unwrap();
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
