use super::*;
use std::{
    cell::Cell,
    fs::{self, OpenOptions},
    io::Read,
    os::unix::fs::{PermissionsExt, symlink},
    time::SystemTime,
};

const PRIVATE_LEAF: &str = "owned-workspace.pdf";
const ORIGINAL: &[u8] = b"held initial bytes";
const REPLACEMENT: &[u8] = b"untrusted new data";

struct Fixture {
    temp: tempfile::TempDir,
    parent: PathBuf,
    workspace: PathBuf,
    root: PdfRoot,
}

fn identity_of_file(file: impl AsFd) -> DirectoryIdentity {
    DirectoryIdentity::from_stat(&fstat(file).unwrap())
}

impl Fixture {
    fn new() -> Self {
        Self::in_temporary_directory(tempfile::tempdir().unwrap())
    }

    fn in_temporary_directory(temp: tempfile::TempDir) -> Self {
        let parent = temp.path().join("explicit-parent");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        let workspace = parent.join(PRIVATE_LEAF);
        fs::create_dir(&workspace).unwrap();
        fs::set_permissions(&workspace, fs::Permissions::from_mode(0o700)).unwrap();
        let fd = openat(
            CWD,
            parent.as_path(),
            metadata_flags() | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        let workspace_fd = openat(
            &fd,
            PRIVATE_LEAF,
            metadata_flags() | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        let root = PdfRoot::from_workspace_parent(ParentProof {
            identity: identity_of_file(&fd),
            directory: fd,
            canonical: parent.clone(),
            workspace_leaf: OsString::from(PRIVATE_LEAF),
            workspace: identity_of_file(&workspace_fd),
        })
        .unwrap();
        Self {
            temp,
            parent,
            workspace,
            root,
        }
    }

    fn input(&self) -> PathBuf {
        let path = self.parent.join("report.PDF");
        fs::write(&path, ORIGINAL).unwrap();
        path
    }

    fn open(
        &self,
        visit: &mut PdfVisit,
        candidate: &Path,
        step: impl FnMut(Step),
    ) -> Result<OpenedPdf, Refusal> {
        visit
            .admit(&self.root, visit.stamp, candidate)?
            .open_checked(
                &self.root,
                visit.stamp,
                FilesystemPolicy::PrivateFixture,
                step,
            )
    }
}

fn stamp(pane: u64) -> VisitStamp {
    VisitStamp::new(5, (1u128 << 90) | 13, 1042, pane).unwrap()
}

#[test]
fn raw_gate_admits_one_literal_sibling_only_without_fs_or_guessing_a_path() {
    let fixture = Fixture::new();
    let selected = stamp(1);
    let mut visit = fixture.root.visit(selected);
    for denied in [
        PathBuf::from("relative.pdf"),
        fixture.parent.clone(),
        fixture.parent.join(PRIVATE_LEAF),
        fixture.workspace.join("private.pdf"),
        fixture.parent.join("other").join("nested.pdf"),
        PathBuf::from(format!("{}//report.pdf", fixture.parent.display())),
        PathBuf::from(format!("{}/./report.pdf", fixture.parent.display())),
        PathBuf::from(format!("{}/../report.pdf", fixture.parent.display())),
        PathBuf::from(format!("{}-other/report.pdf", fixture.parent.display())),
        fixture.parent.join("url\\maybe.pdf"),
        fixture.parent.join("a\0.pdf"),
        fixture.parent.join("a\n.pdf"),
        fixture.parent.join(".pdf"),
        fixture.parent.join("report.pdf/"),
        fixture.parent.join("report.pdf.txt"),
    ] {
        assert!(matches!(
            visit.admit(&fixture.root, selected, &denied),
            Err(Refusal::NotAllowed)
        ));
    }

    // A nonexistent literal sibling is lexical consent, not a filesystem
    // probe or a claim that the file exists yet.
    let one = fixture.parent.join("not-present.PdF");
    assert!(visit.admit(&fixture.root, selected, &one).is_ok());
    assert!(matches!(
        visit.admit(&fixture.root, selected, &one),
        Err(Refusal::ScopeEnded)
    ));
}

#[test]
fn recreated_root_or_foreign_route_rejects_before_the_first_filesystem_step() {
    let fixture = Fixture::new();
    let selected = stamp(1);
    let same_ids_other_pane = stamp(2);
    let same_low_actor_bits = VisitStamp::new(5, 13, 1042, 1).unwrap();
    // New authority, even with identical dev/ino and same held open file.
    let reissued = PdfRoot::from_workspace_parent(ParentProof {
        directory: fixture.root.0.directory.try_clone().unwrap(),
        identity: fixture.root.0.identity,
        canonical: fixture.root.0.canonical.clone(),
        workspace_leaf: fixture.root.0.workspace_leaf.clone(),
        workspace: fixture.root.0.workspace,
    })
    .unwrap();
    let path = fixture.input();
    let calls = Cell::new(0);
    for (root, other) in [
        (&reissued, selected),
        (&fixture.root, same_ids_other_pane),
        (&fixture.root, same_low_actor_bits),
    ] {
        let mut visit = fixture.root.visit(selected);
        assert!(matches!(
            visit.admit(root, other, &path),
            Err(Refusal::ScopeEnded)
        ));
        let request = visit.admit(&fixture.root, selected, &path).unwrap();
        assert!(matches!(
            request.open_checked(root, other, FilesystemPolicy::PrivateFixture, |_| {
                calls.set(calls.get() + 1);
            }),
            Err(Refusal::ScopeEnded)
        ));
    }
    let mut visit = fixture.root.visit(selected);
    let abandoned = visit.admit(&fixture.root, selected, &path).unwrap();
    drop(visit);
    assert!(matches!(
        abandoned.open_checked(
            &fixture.root,
            selected,
            FilesystemPolicy::PrivateFixture,
            |_| {
                calls.set(calls.get() + 1);
            }
        ),
        Err(Refusal::ScopeEnded)
    ));
    assert_eq!(calls.get(), 0);
}

#[test]
fn original_inode_survives_same_size_name_replacement_without_a_path_reopen() {
    assert_eq!(ORIGINAL.len(), REPLACEMENT.len());
    let fixture = Fixture::new();
    let path = fixture.input();
    let replacement = fixture.parent.join("replacement.pdf");
    fs::write(&replacement, REPLACEMENT).unwrap();
    let selected = stamp(1);
    let mut visit = fixture.root.visit(selected);
    let opened = fixture
        .open(&mut visit, &path, |stage| {
            if stage == Step::Pinned {
                fs::rename(&replacement, &path).unwrap();
            }
        })
        .unwrap();
    let (mut file, proof) = opened.into_worker_file(selected).unwrap();
    assert_eq!(proof.expected_size(), ORIGINAL.len() as u64);
    assert!(proof.is_live_for_root(&fixture.root, selected));
    let other = Fixture::new();
    assert!(!proof.is_live_for_root(&other.root, selected));
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_PDF_BYTES + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    proof.check_after_read(&file, selected).unwrap();
    assert_eq!(bytes, ORIGINAL);
    assert_eq!(fs::read(path).unwrap(), REPLACEMENT);
}

#[test]
fn relocated_parent_or_replaced_workspace_never_admits_old_root_bytes() {
    let fixture = Fixture::new();
    let dropped = fixture.input();
    let moved = fixture.temp.path().join("relocated-parent");
    fs::rename(&fixture.parent, &moved).unwrap();
    fs::create_dir(&fixture.parent).unwrap();
    fs::write(&dropped, REPLACEMENT).unwrap();
    let mut visit = fixture.root.visit(stamp(1));
    assert!(matches!(
        fixture.open(&mut visit, &dropped, |stage| assert!(stage != Step::Pinned)),
        Err(Refusal::ScopeEnded)
    ));

    let fixture = Fixture::new();
    let dropped = fixture.input();
    let renamed = fixture.parent.join("relocated-workspace");
    fs::rename(&fixture.workspace, &renamed).unwrap();
    fs::create_dir(&fixture.workspace).unwrap();
    fs::set_permissions(&fixture.workspace, fs::Permissions::from_mode(0o700)).unwrap();
    let mut visit = fixture.root.visit(stamp(2));
    assert!(matches!(
        fixture.open(&mut visit, &dropped, |stage| assert!(stage != Step::Pinned)),
        Err(Refusal::ScopeEnded)
    ));
    assert!(matches!(
        fixture
            .root
            .visit(stamp(3))
            .admit(&fixture.root, stamp(3), &renamed.join("private.pdf")),
        Err(Refusal::NotAllowed)
    ));
}

#[test]
fn wrong_proc_root_or_noncanonical_worker_link_has_no_fallback() {
    let fixture = Fixture::new();
    assert!(matches!(
        thread_fd_directory(&fixture.root.0.directory),
        Err(Refusal::Unavailable)
    ));
    assert_eq!(
        thread_fd_path(b"14/task/26", 14).as_deref(),
        Some("14/task/26/fd")
    );
    for bad in [
        "15/task/26",
        "14/task/0",
        "14/task/+2",
        "14/task/026",
        "14/task/26/fd",
    ] {
        assert!(thread_fd_path(bad.as_bytes(), 14).is_none());
    }
    assert!(FilesystemPolicy::Native.allows(0x0102_1994)); // local volatile tmpfs
    assert!(!FilesystemPolicy::Native.allows(0x794c_7630)); // overlay
    assert!(!FilesystemPolicy::Native.allows(0x6573_5546)); // FUSE
    assert!(!FilesystemPolicy::Native.allows(0x6969)); // NFS
    assert!(!FilesystemPolicy::Native.allows(u64::try_from(PROC_SUPER_MAGIC).unwrap()));
}

#[test]
fn aliases_empty_oversize_and_nonregular_entries_stop_before_readable_open() {
    let fixture = Fixture::new();
    let regular = fixture.input();
    let alias = fixture.parent.join("alias.pdf");
    fs::hard_link(&regular, &alias).unwrap();
    let symlink_path = fixture.parent.join("symlink.pdf");
    symlink(&regular, &symlink_path).unwrap();
    let dir = fixture.parent.join("directory.pdf");
    fs::create_dir(&dir).unwrap();
    let fifo = fixture.parent.join("pipe.pdf");
    rustix::fs::mkfifoat(
        &fixture.root.0.directory,
        "pipe.pdf",
        Mode::RUSR | Mode::WUSR,
    )
    .unwrap();
    let empty = fixture.parent.join("empty.pdf");
    File::create(&empty).unwrap();
    let big = fixture.parent.join("large.pdf");
    File::create(&big)
        .unwrap()
        .set_len(MAX_PDF_BYTES + 1)
        .unwrap();
    for path in [alias, symlink_path, dir, fifo, empty, big] {
        let mut visit = fixture.root.visit(stamp(1));
        assert!(matches!(
            fixture.open(&mut visit, &path, |stage| assert!(stage != Step::Reopened)),
            Err(Refusal::NotAllowed | Refusal::Unavailable)
        ));
    }
}

#[test]
fn revocation_at_every_open_checkpoint_or_after_open_blocks_handoff() {
    let fixture = Fixture::new();
    let path = fixture.input();
    let selected = stamp(1);
    for cancel_at in [Step::Filesystem, Step::Pinned, Step::Reopened] {
        let mut visit = fixture.root.visit(selected);
        let request = visit.admit(&fixture.root, selected, &path).unwrap();
        let result = request.open_checked(
            &fixture.root,
            selected,
            FilesystemPolicy::PrivateFixture,
            |step| {
                if step == cancel_at {
                    visit.revoke();
                }
            },
        );
        assert!(matches!(result, Err(Refusal::ScopeEnded)));
    }
    let mut live = fixture.root.visit(selected);
    let opened = fixture.open(&mut live, &path, |_| {}).unwrap();
    assert!(matches!(
        opened.into_worker_file(stamp(2)),
        Err(Refusal::ScopeEnded)
    ));
    let mut canceled = fixture.root.visit(selected);
    let opened = fixture.open(&mut canceled, &path, |_| {}).unwrap();
    canceled.revoke();
    assert!(matches!(
        opened.into_worker_file(selected),
        Err(Refusal::ScopeEnded)
    ));
}

#[test]
fn a_live_read_stamp_rejects_a_same_size_in_place_change_and_revocation() {
    let fixture = Fixture::new();
    let path = fixture.input();
    let mut visit = fixture.root.visit(stamp(1));
    let opened = fixture.open(&mut visit, &path, |_| {}).unwrap();
    let (file, proof) = opened.into_worker_file(stamp(1)).unwrap();
    assert!(proof.is_live(stamp(1)));
    assert!(!proof.is_live(stamp(2)));
    fs::write(&path, REPLACEMENT).unwrap();
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1042))
        .unwrap();
    assert_eq!(
        proof.check_after_read(&file, stamp(1)),
        Err(Refusal::Unavailable)
    );
    visit.revoke();
    assert_eq!(
        proof.check_after_read(&file, stamp(1)),
        Err(Refusal::ScopeEnded)
    );
}

#[test]
fn native_opener_round_trips_one_owned_sibling_on_real_tmpfs() {
    // Real kernel tmpfs, not a fake root or the private test policy. The
    // only created filesystem objects live in this owned fixture folder.
    let fixture = Fixture::in_temporary_directory(tempfile::tempdir_in("/dev/shm").unwrap());
    let fs = fstatfs(&fixture.root.0.directory).unwrap();
    assert_eq!(u64::try_from(fs.f_type).unwrap(), 0x0102_1994);
    let path = fixture.input();
    let selected = stamp(1);
    let mut visit = fixture.root.visit(selected);
    let opened = visit
        .admit(&fixture.root, selected, &path)
        .unwrap()
        .open_on_worker(&fixture.root, selected)
        .unwrap();
    let (mut file, proof) = opened.into_worker_file(selected).unwrap();
    assert!(proof.file_proof(selected).is_ok());
    assert!(matches!(
        proof.file_proof(stamp(2)),
        Err(Refusal::ScopeEnded)
    ));
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_PDF_BYTES + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, ORIGINAL);
    proof.check_after_read(&file, selected).unwrap();
}

#[test]
fn typed_observation_rejects_a_mismatched_file_owner_without_changing_ownership() {
    let fixture = Fixture::new();
    let candidate = File::open(fixture.input()).unwrap();
    let metadata = fstat(&candidate).unwrap();
    let owner = geteuid().as_raw();
    assert!(FileStamp::from_stat(&metadata, owner, true).is_ok());
    assert!(matches!(
        FileStamp::from_stat(&metadata, owner ^ 1, true),
        Err(Refusal::NotAllowed)
    ));
}
