use super::*;
use rustix::fs::mknodat;
use std::{
    fs,
    io::{Cursor, Read},
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    sync::{Arc, Barrier},
    thread,
};

// Generated from single pixels; no account files or external images.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a, 0x7e, 0x9b,
    0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0xe8, 0x04, 0x00, 0x00,
    0x8b, 0x00, 0x8a, 0x51, 0xc1, 0x42, 0xd8, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];
const PNG_ID: &str = "d4b32f24ead6ed24569f58d87418077f75ee0ab60e0c781733245964dd9d1179";
const JPEG: &[u8] = &[
    0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
    0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08,
    0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0a, 0x0c, 0x14, 0x0d, 0x0c, 0x0b, 0x0b, 0x0c, 0x19, 0x12,
    0x13, 0x0f, 0x14, 0x1d, 0x1a, 0x1f, 0x1e, 0x1d, 0x1a, 0x1c, 0x1c, 0x20, 0x24, 0x2e, 0x27, 0x20,
    0x22, 0x2c, 0x23, 0x1c, 0x1c, 0x28, 0x37, 0x29, 0x2c, 0x30, 0x31, 0x34, 0x34, 0x34, 0x1f, 0x27,
    0x39, 0x3d, 0x38, 0x32, 0x3c, 0x2e, 0x33, 0x34, 0x32, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x01,
    0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xff, 0xc4, 0x00, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0xff, 0xc4, 0x00, 0x14,
    0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00, 0x4b, 0xff, 0xd9,
];

fn fixture() -> (tempfile::TempDir, AttachmentCache) {
    let profile = tempfile::tempdir().unwrap();
    fs::set_permissions(profile.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let cache = AttachmentCache::open(profile.path()).unwrap();
    (profile, cache)
}

fn entries(profile: &Path) -> Vec<String> {
    fs::read_dir(profile.join(CACHE))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn path(profile: &Path, id: AttachmentId) -> PathBuf {
    profile.join(CACHE).join(id.to_string())
}

#[test]
fn content_id_is_stable_and_objects_reopen_as_sealed_verified_bytes() {
    let (profile, cache) = fixture();
    let png = cache.stage(PNG, Kind::Png, PNG.len() as u64).unwrap();
    let jpeg = cache.stage(JPEG, Kind::Jpeg, JPEG.len() as u64).unwrap();
    assert_eq!(png.id.to_string(), PNG_ID);
    assert_eq!(PNG_ID.parse::<AttachmentId>().unwrap(), png.id);
    assert_ne!(png.id, jpeg.id);
    assert_eq!(png.size, PNG.len() as u64);
    assert_eq!(png.kind.mime(), "image/png");
    assert_eq!(jpeg.kind.mime(), "image/jpeg");
    assert_eq!(
        path(profile.path(), png.id)
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o400
    );
    drop(cache);
    let reopened = AttachmentCache::open(profile.path()).unwrap();
    assert_eq!(reopened.read(png.id, Kind::Png).unwrap(), PNG);
    assert_eq!(reopened.read(jpeg.id, Kind::Jpeg).unwrap(), JPEG);
    assert!(matches!(
        reopened.read(jpeg.id, Kind::Png),
        Err(Error::KindMismatch)
    ));
    assert_eq!(entries(profile.path()).len(), 2);
}

#[test]
fn type_envelopes_reject_other_formats_and_truncated_or_corrupt_headers() {
    let (profile, cache) = fixture();
    for (data, kind) in [
        (PNG, Kind::Jpeg),
        (JPEG, Kind::Png),
        (&PNG[..PNG.len() - 1], Kind::Png),
        (&JPEG[..JPEG.len() - 1], Kind::Jpeg),
        (
            b"PK\x03\x04a local archive is not an image".as_slice(),
            Kind::Png,
        ),
        (b"https://example.invalid/image.png".as_slice(), Kind::Png),
    ] {
        assert!(matches!(
            cache.stage(data, kind, data.len() as u64),
            Err(Error::KindMismatch)
        ));
    }
    let mut png = PNG.to_vec();
    png[32] ^= 1; // invalid IHDR CRC; same signature and IEND
    assert!(matches!(
        cache.stage(&png[..], Kind::Png, png.len() as u64),
        Err(Error::KindMismatch)
    ));
    assert!(entries(profile.path()).is_empty());
}

#[test]
fn empty_oversize_limits_and_reader_faults_leave_no_new_objects() {
    struct BoundedSource {
        consumed: usize,
        chunk: usize,
    }
    impl Read for BoundedSource {
        fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
            let count = dest.len().min(self.chunk);
            self.consumed += count;
            dest[..count].fill(0);
            Ok(count)
        }
    }
    struct Fails {
        once: bool,
    }
    impl Read for Fails {
        fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
            if self.once {
                return Err(io::Error::other("synthetic read error"));
            }
            self.once = true;
            dest[0] = PNG[0];
            Ok(1)
        }
    }

    let (profile, cache) = fixture();
    let initial = cache.stage(PNG, Kind::Png, 1000).unwrap();
    let mut reader = BoundedSource {
        consumed: 0,
        chunk: 11,
    };
    assert!(matches!(
        cache.stage(&mut reader, Kind::Png, 64),
        Err(Error::TooLarge)
    ));
    assert_eq!(reader.consumed, 65);
    for limit in [0, MAX_ATTACHMENT_BYTES + 1, u64::MAX] {
        assert!(matches!(
            cache.stage(&mut reader, Kind::Png, limit),
            Err(Error::InvalidLimit)
        ));
    }
    assert_eq!(reader.consumed, 65);
    assert!(matches!(
        cache.stage(io::empty(), Kind::Png, 1),
        Err(Error::Empty)
    ));
    assert!(matches!(
        cache.stage(Fails { once: false }, Kind::Png, 1000),
        Err(Error::Io(_))
    ));
    assert_eq!(entries(profile.path()), vec![initial.id.to_string()]);
    assert_eq!(cache.read(initial.id, Kind::Png).unwrap(), PNG);
}

#[test]
fn interrupted_and_single_byte_reads_validate_streaming_envelopes() {
    struct SmallReads {
        source: Cursor<&'static [u8]>,
        interrupt: bool,
    }
    impl Read for SmallReads {
        fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
            self.interrupt = !self.interrupt;
            if self.interrupt {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                self.source.read(&mut dest[..1])
            }
        }
    }
    let (_profile, cache) = fixture();
    let info = cache
        .stage(
            SmallReads {
                source: Cursor::new(PNG),
                interrupt: false,
            },
            Kind::Png,
            PNG.len() as u64,
        )
        .unwrap();
    assert_eq!(info.id.to_string(), PNG_ID);
}

#[test]
fn racing_writers_return_one_identical_immutable_object() {
    let (profile, cache) = fixture();
    let root = profile.path();
    let barrier = Arc::new(Barrier::new(12));
    let ids = thread::scope(|scope| {
        let tasks = (0..12)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    let cache = AttachmentCache::open(root).unwrap();
                    barrier.wait();
                    let item = cache.stage(PNG, Kind::Png, 1024).unwrap();
                    assert_eq!(cache.read(item.id, Kind::Png).unwrap(), PNG);
                    item.id
                })
            })
            .collect::<Vec<_>>();
        tasks
            .into_iter()
            .map(|task| task.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(ids.windows(2).all(|p| p[0] == p[1]));
    assert_eq!(entries(profile.path()), vec![ids[0].to_string()]);
    assert_eq!(cache.read(ids[0], Kind::Png).unwrap(), PNG);
}

#[test]
fn a_corrupt_existing_object_is_not_read_or_replaced_by_another_stage() {
    let (profile, cache) = fixture();
    let item = cache.stage(PNG, Kind::Png, 1024).unwrap();
    let object = path(profile.path(), item.id);
    let mut changed = PNG.to_vec();
    changed[43] ^= 1; // middle bytes change; head and tail still match
    fs::set_permissions(&object, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&object, &changed).unwrap();
    fs::set_permissions(&object, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(
        cache.read(item.id, Kind::Png),
        Err(Error::Corrupt)
    ));
    assert!(matches!(
        cache.stage(PNG, Kind::Png, 1024),
        Err(Error::Corrupt)
    ));
    assert_eq!(fs::read(object).unwrap(), changed);
    assert_eq!(entries(profile.path()), vec![item.id.to_string()]);
}

#[test]
fn checked_ids_and_private_profiles_prevent_traversal_and_cross_profile_reads() {
    let (first_dir, first) = fixture();
    let (_second_dir, second) = fixture();
    let id = first.stage(PNG, Kind::Png, 1024).unwrap().id;
    assert!(matches!(second.read(id, Kind::Png), Err(Error::NotFound)));
    for invalid in [
        "",
        "../outside.png",
        "/",
        PNG_ID.to_uppercase().as_str(),
        &"x".repeat(64),
    ] {
        assert!(matches!(
            invalid.parse::<AttachmentId>(),
            Err(Error::InvalidId)
        ));
    }
    let relative = Path::new("local-app-profile");
    assert!(matches!(
        AttachmentCache::open(relative),
        Err(Error::InvalidProfile)
    ));
    assert!(matches!(
        AttachmentCache::open(&first_dir.path().join("../")),
        Err(Error::InvalidProfile)
    ));
    fs::set_permissions(first_dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        AttachmentCache::open(first_dir.path()),
        Err(Error::InvalidProfile)
    ));
}

#[test]
fn directory_and_object_symlinks_and_special_files_are_refused() {
    let (profile, cache) = fixture();
    let (other, _other_cache) = fixture();
    let alias = other.path().join("alias");
    symlink(profile.path(), &alias).unwrap();
    assert!(matches!(
        AttachmentCache::open(&alias),
        Err(Error::InvalidProfile)
    ));
    assert!(matches!(
        AttachmentCache::open(&alias.join(CACHE)),
        Err(Error::InvalidProfile)
    ));
    let redirected = other.path().join("redirected");
    fs::create_dir(&redirected).unwrap();
    fs::set_permissions(&redirected, fs::Permissions::from_mode(0o700)).unwrap();
    symlink(profile.path().join(CACHE), redirected.join(CACHE)).unwrap();
    assert!(matches!(
        AttachmentCache::open(&redirected),
        Err(Error::UnsafeEntry)
    ));

    let id = PNG_ID.parse().unwrap();
    let object = path(profile.path(), id);
    let outside = other.path().join("proof");
    fs::write(&outside, PNG).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o400)).unwrap();
    symlink(&outside, &object).unwrap();
    assert!(matches!(cache.read(id, Kind::Png), Err(Error::UnsafeEntry)));
    assert!(matches!(
        cache.stage(PNG, Kind::Png, 1024),
        Err(Error::UnsafeEntry)
    ));
    assert_eq!(fs::read(&outside).unwrap(), PNG);
    assert_eq!(entries(profile.path()), vec![PNG_ID.to_owned()]);

    fs::remove_file(&object).unwrap();
    fs::hard_link(&outside, &object).unwrap();
    assert!(matches!(cache.read(id, Kind::Png), Err(Error::UnsafeEntry)));
    fs::remove_file(&object).unwrap();
    mknodat(CWD, &object, FileType::Fifo, Mode::RUSR, 0).unwrap();
    assert!(matches!(cache.read(id, Kind::Png), Err(Error::UnsafeEntry)));
}

#[test]
fn an_open_cache_is_not_redirected_if_the_path_changes() {
    let (profile, cache) = fixture();
    let (other, _other_cache) = fixture();
    let original = profile.path().join(CACHE);
    let moved = profile.path().join("moved");
    fs::rename(&original, &moved).unwrap();
    symlink(other.path().join(CACHE), original).unwrap();
    let item = cache.stage(PNG, Kind::Png, 1024).unwrap();
    assert_eq!(cache.read(item.id, Kind::Png).unwrap(), PNG);
    assert_eq!(fs::read(moved.join(item.id.to_string())).unwrap(), PNG);
    assert!(entries(other.path()).is_empty());
}

#[test]
fn readers_cannot_observe_inflight_bytes_and_unknown_partials_are_retained() {
    use std::{sync::mpsc, time::Duration};

    struct PausedReader {
        data: Cursor<&'static [u8]>,
        first: bool,
        paused: mpsc::Sender<()>,
        resume: mpsc::Receiver<()>,
    }
    impl Read for PausedReader {
        fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
            if self.first {
                self.first = false;
                return self.data.read(&mut dest[..16]);
            }
            if self.data.position() == 16 {
                self.paused.send(()).map_err(io::Error::other)?;
                self.resume
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(io::Error::other)?;
            }
            self.data.read(dest)
        }
    }

    let (profile, cache) = fixture();
    let id = PNG_ID.parse().unwrap();
    let unknown = profile.path().join(CACHE).join(".partial-orphan");
    fs::write(&unknown, b"unknown owner, intentionally untouched").unwrap();
    let (pause_tx, pause_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    thread::scope(|scope| {
        let cache = &cache;
        let writer = scope.spawn(move || {
            cache
                .stage(
                    PausedReader {
                        data: Cursor::new(PNG),
                        first: true,
                        paused: pause_tx,
                        resume: resume_rx,
                    },
                    Kind::Png,
                    1024,
                )
                .unwrap()
        });
        pause_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(cache.read(id, Kind::Png), Err(Error::NotFound)));
        assert!(!path(profile.path(), id).exists());
        assert_eq!(entries(profile.path()).len(), 2);
        resume_tx.send(()).unwrap();
        assert_eq!(writer.join().unwrap().id, id);
    });
    assert_eq!(cache.read(id, Kind::Png).unwrap(), PNG);
    assert_eq!(
        fs::read(unknown).unwrap(),
        b"unknown owner, intentionally untouched"
    );
    assert_eq!(entries(profile.path()).len(), 2);
}

#[test]
fn read_rejects_large_sparse_and_mutable_entries_before_returning_bytes() {
    let (profile, cache) = fixture();
    let id = PNG_ID.parse().unwrap();
    let object = path(profile.path(), id);
    let file = std::fs::File::create(&object).unwrap();
    file.set_len(MAX_ATTACHMENT_BYTES + 1).unwrap();
    file.set_permissions(fs::Permissions::from_mode(0o400))
        .unwrap();
    assert!(matches!(cache.read(id, Kind::Png), Err(Error::Corrupt)));
    use std::io::Write as _;
    file.set_len(0).unwrap();
    (&file).write_all(PNG).unwrap();
    fs::set_permissions(&object, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(cache.read(id, Kind::Png), Err(Error::UnsafeEntry)));
}
