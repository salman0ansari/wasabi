use std::{
    fs,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

use rusqlite::{Connection, OpenFlags, params};
use wasabi_application::{
    outbox::{OutboxError, OutboxStore},
    session::LinkOwner,
};
use wasabi_domain::{AccountId, ChatId, LinkGeneration, Scope};
use wasabi_store::CipherStore;

const OWNED_SYNTHETIC_KEY: [u8; 32] = [71; 32];

fn owner(account: u8, generation: u64) -> LinkOwner {
    LinkOwner {
        account: AccountId::new([account; 16]).unwrap(),
        generation: LinkGeneration::new(generation).unwrap(),
    }
}

fn keyed_fixture(path: &Path, flags: OpenFlags) -> Connection {
    let db = Connection::open_with_flags(path, flags).unwrap();
    db.key(None::<&str>, OWNED_SYNTHETIC_KEY.as_slice(), false)
        .unwrap();
    db
}

fn read_format(path: &Path) -> i64 {
    keyed_fixture(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

#[test]
fn only_exact_selected_owner_can_open_and_apply_the_existing_migration() {
    let scratch = tempfile::tempdir().unwrap();
    fs::set_permissions(scratch.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let profile = scratch.path().join("fixture.db");
    let existing = owner(8, 5);
    assert!(matches!(
        CipherStore::open_exact(&profile, &OWNED_SYNTHETIC_KEY, existing),
        Err(OutboxError::CannotOpen)
    ));
    assert!(!profile.exists());
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&profile)
        .unwrap();
    let legacy = keyed_fixture(&profile, OpenFlags::SQLITE_OPEN_READ_WRITE);
    legacy
        .execute_batch(include_str!("../src/outbox.sql"))
        .unwrap();
    legacy
        .execute(
            "INSERT INTO profile(slot,account,generation) VALUES(1,?1,?2)",
            params![
                existing.account.as_bytes(),
                i64::try_from(existing.generation.get()).unwrap()
            ],
        )
        .unwrap();
    legacy.pragma_update(None, "user_version", 1).unwrap();
    drop(legacy);

    // A clean rollback-journal fixture only. Do not generalize these byte
    // comparisons to SQLite-internal WAL bookkeeping on arbitrary profiles.
    let original_bytes = fs::read(&profile).unwrap();
    let initial_paths = fs::read_dir(scratch.path()).unwrap().count();
    for wrong in [owner(9, 5), owner(8, 6)] {
        assert!(matches!(
            CipherStore::open_exact(&profile, &OWNED_SYNTHETIC_KEY, wrong),
            Err(OutboxError::CannotOpen)
        ));
        assert!(fs::read(&profile).unwrap() == original_bytes);
        assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), initial_paths);
        assert_eq!(read_format(&profile), 1);
    }
    assert!(matches!(
        CipherStore::open_exact(&profile, &[72; 32], existing),
        Err(OutboxError::CannotOpen)
    ));
    assert!(fs::read(&profile).unwrap() == original_bytes);
    assert_eq!(read_format(&profile), 1);

    let mut exact = CipherStore::open_exact(&profile, &OWNED_SYNTHETIC_KEY, existing).unwrap();
    assert!(exact.generation() == existing.generation);
    let scope = Scope {
        account: existing.account,
        generation: existing.generation,
        chat: ChatId::new([6; 16]).unwrap(),
    };
    assert!(matches!(
        exact.snapshot(scope),
        Err(OutboxError::Unavailable)
    ));
    assert!(matches!(
        CipherStore::open_exact(&profile, &OWNED_SYNTHETIC_KEY, existing),
        Err(OutboxError::Busy)
    ));
    exact.recover_interrupted().unwrap();
    assert!(exact.snapshot(scope).is_ok());
    drop(exact);
    assert_eq!(read_format(&profile), 2);
    let reopened = CipherStore::open_exact(&profile, &OWNED_SYNTHETIC_KEY, existing).unwrap();
    drop(reopened);
}
