use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

fn private_parent() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    directory
}

fn make_dir(path: &Path) {
    std::fs::create_dir(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn write_private(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn count(path: &Path) -> usize {
    std::fs::read_dir(path).unwrap().count()
}

#[test]
fn new_workspace_is_fully_marked_before_it_can_be_opened_twice() {
    let parent = private_parent();
    let path = parent.path().join("new workspace");
    let opened = OwnedOfflineProfile::acquire(&path).unwrap();
    assert_eq!(opened.verified_path().unwrap(), path);
    assert_eq!(count(&path), 2);
    assert_eq!(std::fs::metadata(path.join(DB)).unwrap().len(), 0);
    let mark = std::fs::read(path.join(MARKER)).unwrap();
    assert!(mark.starts_with(MAGIC.as_bytes()));
    assert!(
        matches!(OwnedOfflineProfile::acquire(&path), Err(OpenError::Busy)),
        "second session must not reach Store"
    );
    assert_eq!(count(parent.path()), 1);
    drop(opened);
    assert_eq!(
        OwnedOfflineProfile::acquire(&path)
            .unwrap()
            .verified_path()
            .unwrap(),
        path
    );
    assert_eq!(std::fs::read(path.join(MARKER)).unwrap(), mark);
}

#[test]
fn refuses_preexisting_empty_foreign_preview_and_reserved_paths_without_writes() {
    let parent = private_parent();
    for leaf in ["empty", "older-preview", "wasabi", "wasabi-studio"] {
        let path = parent.path().join(leaf);
        make_dir(&path);
        if leaf == "older-preview" {
            write_private(&path.join(".wasabi-durable-text-preview"), b"old marker");
            write_private(&path.join(DB), b"old synthetic database");
        }
        let before = count(&path);
        let error = OwnedOfflineProfile::acquire(&path).err();
        assert!(matches!(
            error,
            Some(OpenError::Unrecognized | OpenError::Path)
        ));
        assert_eq!(count(&path), before);
        assert!(!path.join(MARKER).exists());
        if leaf == "older-preview" {
            assert_eq!(
                std::fs::read(path.join(DB)).unwrap(),
                b"old synthetic database"
            );
        }
    }
    let relative = Path::new("relative-offline-workspace");
    assert!(matches!(
        OwnedOfflineProfile::acquire(relative),
        Err(OpenError::Path)
    ));
    let parent_step = parent.path().join("dummy/../bad");
    assert!(matches!(
        OwnedOfflineProfile::acquire(&parent_step),
        Err(OpenError::Path)
    ));
    assert!(!parent.path().join("bad").exists());
}

#[test]
fn attacker_controlled_parent_or_link_is_not_followed() {
    let parent = private_parent();
    let danger = parent.path().join("unsafe");
    make_dir(&danger);
    std::fs::set_permissions(&danger, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        OwnedOfflineProfile::acquire(&danger.join("new")),
        Err(OpenError::Path)
    ));
    assert_eq!(count(&danger), 0);

    let other = parent.path().join("other");
    make_dir(&other);
    let alias = parent.path().join("alias");
    symlink(&other, &alias).unwrap();
    assert!(matches!(
        OwnedOfflineProfile::acquire(&alias),
        Err(OpenError::UnsafeEntry)
    ));
    assert!(matches!(
        OwnedOfflineProfile::acquire(&alias.join("new")),
        Err(OpenError::Path)
    ));
    assert_eq!(count(&other), 0);
}

#[test]
fn copied_marker_and_replacement_or_linked_database_are_refused() {
    let parent = private_parent();
    let path = parent.path().join("workspace");
    let profile = OwnedOfflineProfile::acquire(&path).unwrap();
    let separate = parent.path().join("copied");
    make_dir(&separate);
    for name in [MARKER, DB] {
        std::fs::copy(path.join(name), separate.join(name)).unwrap();
    }
    assert!(matches!(
        OwnedOfflineProfile::acquire(&separate),
        Err(OpenError::Unrecognized)
    ));

    let kept = parent.path().join("database-replacement-source");
    std::fs::hard_link(path.join(DB), &kept).unwrap();
    assert!(matches!(
        profile.verified_path(),
        Err(OpenError::UnsafeEntry)
    ));
    std::fs::remove_file(&kept).unwrap();
    assert!(profile.verified_path().is_ok());
    std::fs::rename(path.join(DB), &kept).unwrap();
    write_private(&path.join(DB), b"foreign fixture bytes");
    assert!(matches!(
        profile.verified_path(),
        Err(OpenError::Unrecognized | OpenError::Changed)
    ));
    assert_eq!(
        std::fs::read(path.join(DB)).unwrap(),
        b"foreign fixture bytes"
    );
    assert_eq!(std::fs::metadata(&kept).unwrap().len(), 0);
}

#[test]
fn known_entry_names_do_not_bypass_symlink_and_permission_checks() {
    let parent = private_parent();
    let path = parent.path().join("workspace");
    let profile = OwnedOfflineProfile::acquire(&path).unwrap();
    let canary = parent.path().join("canary");
    write_private(&canary, b"unchanged");
    let sidecar = path.join("wasabi-backend.sqlite3-wal");
    symlink(&canary, &sidecar).unwrap();
    assert!(matches!(
        profile.verified_path(),
        Err(OpenError::UnsafeEntry)
    ));
    assert_eq!(std::fs::read(&canary).unwrap(), b"unchanged");
    std::fs::remove_file(&sidecar).unwrap();
    std::fs::set_permissions(path.join(MARKER), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        profile.verified_path(),
        Err(OpenError::UnsafeEntry)
    ));
}

#[test]
fn old_fixture_mkdir_winner_is_not_modified_or_overwritten() {
    let parent = private_parent();
    let path = parent.path().join("race");
    let user = geteuid().as_raw();
    let parent_fd = open_parent(parent.path(), user).unwrap();
    let mut stage = Reservation::create(&parent_fd, user).unwrap();
    stage.prepare().unwrap();
    let reservation_name = stage.name.clone();
    assert!(!path.exists());

    // Mimic the incumbent preview winning mkdir just before publication.
    make_dir(&path);
    write_private(
        &path.join(".wasabi-durable-text-preview"),
        b"older preview marker",
    );
    write_private(&path.join(DB), b"older preview content");
    assert_eq!(
        stage.publish(path.file_name().unwrap()),
        Err(OpenError::Occupied)
    );
    drop(stage);
    assert!(!parent.path().join(reservation_name).exists());
    assert_eq!(count(parent.path()), 1);
    assert!(!path.join(MARKER).exists());
    assert_eq!(
        std::fs::read(path.join(DB)).unwrap(),
        b"older preview content"
    );
}

#[test]
fn offline_winner_never_exposes_a_public_empty_directory() {
    let parent = private_parent();
    let path = parent.path().join("race");
    let user = geteuid().as_raw();
    let parent_fd = open_parent(parent.path(), user).unwrap();
    let mut stage = Reservation::create(&parent_fd, user).unwrap();
    stage.prepare().unwrap();
    assert!(!path.exists());
    stage.publish(path.file_name().unwrap()).unwrap();

    // Older preview's mkdir now returns AlreadyExists, and its classifier
    // sees the foreign marker before it could create the familiar one.
    assert_eq!(
        std::fs::create_dir(&path).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert!(path.join(MARKER).is_file());
    assert!(path.join(DB).is_file());
    assert!(!path.join(".wasabi-durable-text-preview").exists());
    assert!(matches!(
        OwnedOfflineProfile::acquire(&path),
        Err(OpenError::Busy)
    ));
    drop(stage);
    assert!(OwnedOfflineProfile::acquire(&path).is_ok());
}

#[test]
fn abort_does_not_clean_an_unrecognized_reservation_or_changed_public_name() {
    let parent = private_parent();
    let user = geteuid().as_raw();
    let fd = open_parent(parent.path(), user).unwrap();
    let mut stage = Reservation::create(&fd, user).unwrap();
    let hidden = parent.path().join(&stage.name);
    stage.prepare().unwrap();
    let foreign = hidden.join("unrelated");
    write_private(&foreign, b"do not touch");
    drop(stage);
    assert_eq!(count(&hidden), 3);
    assert_eq!(std::fs::read(&foreign).unwrap(), b"do not touch");

    let path = parent.path().join("actual-workspace");
    let profile = OwnedOfflineProfile::acquire(&path).unwrap();
    let moved = parent.path().join("moved");
    std::fs::rename(&path, &moved).unwrap();
    make_dir(&path);
    assert!(matches!(profile.verified_path(), Err(OpenError::Changed)));
    drop(profile);
    assert!(moved.join(MARKER).is_file());
    assert_eq!(count(&path), 0);
}

#[test]
fn actual_application_entries_refuse_each_others_profiles_without_seeding() {
    use crate::shell::Studio;
    use wasabi_backend::{Store, inbox_state::Filter};

    let parent = private_parent();
    let workspace = parent.path().join("workspace");
    let opened = Studio::open_workspace(&workspace).unwrap();
    assert!(opened.model.chats.is_empty());
    assert!(opened.model.active_id().is_none());
    assert!(Studio::open_durable(&workspace).is_err());
    drop(opened);
    assert!(Studio::open_durable(&workspace).is_err());
    assert!(!workspace.join(".wasabi-durable-text-preview").exists());
    let local = Store::open(&workspace).unwrap();
    assert!(
        local
            .list_conversations(Filter::Inbox, None, 10)
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        local
            .list_conversations(Filter::Groups, None, 10)
            .unwrap()
            .rows
            .is_empty()
    );
    drop(local);

    let preview = parent.path().join("old-preview");
    let opened = Studio::open_durable(&preview).unwrap();
    assert!(!opened.model.chats.is_empty());
    assert!(Studio::open_workspace(&preview).is_err());
    drop(opened);
    assert!(Studio::open_workspace(&preview).is_err());
    assert!(!preview.join(MARKER).exists());
}

#[test]
fn simultaneous_real_preview_and_workspace_entries_have_one_winner() {
    use crate::shell::Studio;
    use std::{sync::Barrier, thread};

    let parent = private_parent();
    // The deterministic reservation tests cover both publish orders. This
    // bounded race verifies the actual old classifier and new constructor.
    for id in 0..4 {
        let path = parent.path().join(format!("race-{id}"));
        let barrier = Barrier::new(2);
        let (workspace, preview) = thread::scope(|scope| {
            let workspace = scope.spawn(|| {
                barrier.wait();
                Studio::open_workspace(&path)
                    .map(|studio| {
                        assert!(studio.model.active_id().is_none());
                        assert!(studio.model.chats.is_empty());
                    })
                    .is_ok()
            });
            let preview = scope.spawn(|| {
                barrier.wait();
                Studio::open_durable(&path)
                    .map(|studio| {
                        assert!(studio.model.active_id().is_some());
                        assert!(!studio.model.chats.is_empty());
                    })
                    .is_ok()
            });
            (workspace.join().unwrap(), preview.join().unwrap())
        });
        assert_ne!(workspace, preview);
        assert_eq!(path.join(MARKER).exists(), workspace);
        assert_eq!(path.join(".wasabi-durable-text-preview").exists(), preview);
    }
}
