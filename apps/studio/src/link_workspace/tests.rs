use super::*;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

#[test]
fn capabilities_bind_one_live_local_owner_and_do_not_expose_identity() {
    let first = OwnedLinkWorkspace::create().unwrap();
    let first_path = first.test_path();
    let own = first.capability();
    let cloned = own.clone();
    let second = OwnedLinkWorkspace::create().unwrap();
    assert_eq!(
        fs::metadata(&first_path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(first.verify(&own), Ok(()));
    assert!(own.same_owner(&cloned));
    assert!(own.is_live());
    assert_eq!(second.verify(&own), Err(WorkspaceError::DifferentOwner));
    assert_eq!(format!("{own:?}"), "ProfileCapability(<private>)");
    first.close().unwrap();
    assert!(!first_path.exists());
    assert!(!own.is_live());
    assert!(!own.same_owner(&cloned));
    assert_eq!(second.verify(&own), Err(WorkspaceError::DifferentOwner));
}

#[test]
fn a_replaced_workspace_does_not_authorize_or_delete_the_replacement() {
    let owner = OwnedLinkWorkspace::create().unwrap();
    let capability = owner.capability();
    let path = owner.test_path();
    let parked = path.with_extension("parked");
    fs::rename(&path, &parked).unwrap();
    let guard = tempfile::Builder::new()
        .prefix("link-test-control-")
        .tempdir_in(SCRATCH_ROOT)
        .unwrap();
    let control = guard.path().join("sentinel");
    fs::write(&control, b"synthetic unrelated data").unwrap();
    symlink(guard.path(), &path).unwrap();
    assert_eq!(owner.verify(&capability), Err(WorkspaceError::Changed));
    assert_eq!(owner.close(), Err(WorkspaceError::Changed));
    assert!(!capability.is_live());
    assert!(
        fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&control).unwrap(), b"synthetic unrelated data");
    fs::remove_file(&path).unwrap();
    fs::remove_dir(&parked).unwrap();
}

#[test]
fn permissive_permissions_and_unknown_contents_are_not_cleaned_up() {
    let owner = OwnedLinkWorkspace::create().unwrap();
    let capability = owner.capability();
    let path = owner.test_path();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
    assert_eq!(owner.verify(&capability), Err(WorkspaceError::Changed));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(owner.verify(&capability), Ok(()));
    fs::write(path.join("unrecognized-test-fixture"), b"preserve").unwrap();
    assert_eq!(owner.verify(&capability), Err(WorkspaceError::Retained));
    assert_eq!(owner.close(), Err(WorkspaceError::Retained));
    assert!(!capability.is_live());
    assert_eq!(
        fs::read(path.join("unrecognized-test-fixture")).unwrap(),
        b"preserve"
    );
    fs::remove_file(path.join("unrecognized-test-fixture")).unwrap();
    fs::remove_dir(&path).unwrap();
}

#[test]
fn an_empty_replacement_inode_is_not_mistaken_for_the_original() {
    let owner = OwnedLinkWorkspace::create().unwrap();
    let capability = owner.capability();
    let path = owner.test_path();
    let parked = path.with_extension("parked");
    fs::rename(&path, &parked).unwrap();
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(owner.verify(&capability), Err(WorkspaceError::Changed));
    drop(owner);
    assert!(!capability.is_live());
    assert!(path.is_dir() && parked.is_dir());
    fs::remove_dir(&path).unwrap();
    fs::remove_dir(&parked).unwrap();
}
