use super::*;
use std::{
    cell::Cell,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

fn make_private(path: &Path) {
    std::fs::create_dir(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn root(parent: &Path) -> PdfCopyRoot {
    PdfCopyRoot::from_workspace_fds(
        OwnedFd::from(File::open(parent).unwrap()),
        OwnedFd::from(File::open(parent.join("workspace")).unwrap()),
        "workspace".into(),
    )
    .unwrap()
}

fn fixture() -> (tempfile::TempDir, PdfCopyRoot) {
    let work = tempfile::tempdir().unwrap();
    make_private(&work.path().join("workspace"));
    let approved = root(work.path());
    (work, approved)
}

fn where_copies(work: &Path) -> std::path::PathBuf {
    work.join("workspace").join(CACHE).join(COPIES)
}

#[test]
fn publishes_exact_owned_bytes_with_no_arbitrary_destination() {
    let (work, root) = fixture();
    let bytes = b"opaque bytes already verified by the SQLite receipt gate";
    assert!(!where_copies(work.path()).exists());
    let outcome = publish_pdf_copy(&root, 17, bytes, || true).unwrap();
    assert_eq!(
        outcome,
        PdfCopyOutcome::Saved {
            relative_path: "attachments-v1/pdf-copies/PDF-17.pdf".to_owned()
        }
    );
    let file = where_copies(work.path()).join("PDF-17.pdf");
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert_eq!(
        std::fs::metadata(file).unwrap().permissions().mode() & 0o7777,
        0o600
    );
}

#[test]
fn collisions_refuse_replace_and_never_follow_the_existing_leaf() {
    let (work, root) = fixture();
    make_private(&work.path().join("workspace").join(CACHE));
    let copies = where_copies(work.path());
    make_private(&copies);
    let outsider = work.path().join("unrelated");
    std::fs::write(&outsider, b"not authorized").unwrap();
    let existing = copies.join("PDF-14.pdf");
    let existing_link = copies.join("PDF-15.pdf");
    let existing_directory = copies.join("PDF-16.pdf");
    std::fs::write(&existing, b"already there").unwrap();
    symlink(&outsider, &existing_link).unwrap();
    make_private(&existing_directory);
    for id in [14, 15, 16] {
        assert!(matches!(
            publish_pdf_copy(&root, id, b"readback bytes", || true),
            Ok(PdfCopyOutcome::AlreadyExists { .. })
        ));
    }
    assert_eq!(std::fs::read(&existing).unwrap(), b"already there");
    assert_eq!(std::fs::read(&outsider).unwrap(), b"not authorized");
    assert_eq!(std::fs::read_link(&existing_link).unwrap(), outsider);
    assert!(existing_directory.is_dir());
    assert_eq!(std::fs::read_dir(copies).unwrap().count(), 3);
}

#[test]
fn forged_cache_child_and_replaced_workspace_do_not_receive_bytes() {
    let (work, root) = fixture();
    let old_workspace = work.path().join("old");
    let workspace = work.path().join("workspace");
    let unrelated = work.path().join("unrelated");
    make_private(&unrelated);
    symlink(&unrelated, workspace.join(CACHE)).unwrap();
    assert_eq!(
        publish_pdf_copy(&root, 1, b"readback bytes", || true),
        Err(PdfCopyUnavailable)
    );
    assert_eq!(std::fs::read_dir(&unrelated).unwrap().count(), 0);
    std::fs::rename(&workspace, &old_workspace).unwrap();
    make_private(&workspace);
    assert_eq!(
        publish_pdf_copy(&root, 2, b"readback bytes", || true),
        Err(PdfCopyUnavailable)
    );
    assert_eq!(std::fs::read_dir(workspace).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(unrelated).unwrap().count(), 0);
}

#[test]
fn refusal_or_revocation_before_rename_creates_no_published_file() {
    let (work, root) = fixture();
    assert_eq!(
        publish_pdf_copy(&root, 0, b"cannot write", || true),
        Err(PdfCopyUnavailable)
    );
    assert_eq!(
        publish_pdf_copy(&root, 1, b"cannot write", || false),
        Err(PdfCopyUnavailable)
    );
    assert!(!where_copies(work.path()).exists());

    let calls = Cell::new(0);
    let result = publish_pdf_copy(&root, 1, b"prepared, not committed", || {
        let n = calls.get() + 1;
        calls.set(n);
        n < 3
    });
    assert_eq!(result, Err(PdfCopyUnavailable));
    assert_eq!(calls.get(), 3);
    assert_eq!(
        std::fs::read_dir(where_copies(work.path()))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn post_rename_sync_failure_is_uncertain_and_never_removes_the_copy() {
    let (work, root) = fixture();
    let bytes = b"valid verified payload for copy worker";
    let result = publish(&root, 18, bytes, || true, |_| Err(Errno::IO)).unwrap();
    assert_eq!(
        result,
        PdfCopyOutcome::PossiblySaved {
            relative_path: "attachments-v1/pdf-copies/PDF-18.pdf".to_owned()
        }
    );
    assert_eq!(
        std::fs::read(where_copies(work.path()).join("PDF-18.pdf")).unwrap(),
        bytes
    );
    assert!(matches!(
        publish_pdf_copy(&root, 18, b"must never replace", || true),
        Ok(PdfCopyOutcome::AlreadyExists { .. })
    ));
}
