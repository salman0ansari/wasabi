//! Unregistered Linux Saved PDF input gate. It accepts no URI, picker
//! response, text path or profile lookup. A future owner may move one
//! explicitly dropped direct sibling into the bounded document worker.
//! This code does not read document bytes.

use rustix::{
    fs::{
        CWD, FileType, Mode, OFlags, PROC_SUPER_MAGIC, ResolveFlags, Stat, fcntl_getfl, fstat,
        fstatfs, openat, openat2, readlinkat_raw,
    },
    io::{FdFlags, fcntl_getfd},
    process::{geteuid, getpid},
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    num::{NonZeroU64, NonZeroU128},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use wasabi_backend::local_documents::PdfFileProof;

#[cfg(test)]
mod tests;

pub(crate) const MAX_PDF_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PATH: usize = 4_096;
const MAX_COMPONENT: usize = 255;
const OPEN_WINDOW: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    ScopeEnded,
    NotAllowed,
    Unavailable,
}

impl Refusal {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ScopeEnded => "This PDF drop is no longer current.",
            Self::NotAllowed => "Drop one local PDF beside this Workspace, up to 8 MiB.",
            Self::Unavailable => "Could not safely open that local PDF.",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectoryIdentity {
    pub device: u64,
    pub inode: u64,
}

impl DirectoryIdentity {
    fn from_stat(stat: &Stat) -> Self {
        Self {
            device: stat.st_dev,
            inode: stat.st_ino,
        }
    }
}

/// A trusted Workspace guard must package the original held directory fd
/// and the already-verified canonical name and identities. This is not a
/// path-picker API. It must not be built from a dropped path or discovered
/// anew after the Workspace opens.
pub(crate) struct ParentProof {
    pub directory: OwnedFd,
    pub identity: DirectoryIdentity,
    pub canonical: PathBuf,
    pub workspace_leaf: OsString,
    pub workspace: DirectoryIdentity,
}

#[derive(Clone)]
pub(crate) struct PdfRoot(Arc<ParentProof>, Arc<()>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct VisitStamp {
    window: NonZeroU64,
    actor: NonZeroU128,
    chat: NonZeroU64,
    pane: NonZeroU64,
}

impl VisitStamp {
    pub(crate) fn new(window: u64, actor: u128, chat: u64, pane: u64) -> Option<Self> {
        Some(Self {
            window: NonZeroU64::new(window)?,
            actor: NonZeroU128::new(actor)?,
            chat: NonZeroU64::new(chat)?,
            pane: NonZeroU64::new(pane)?,
        })
    }
}

fn literal_component(component: &[u8]) -> bool {
    !component.is_empty()
        && component.len() <= MAX_COMPONENT
        && component != b"."
        && component != b".."
        && !component
            .iter()
            .any(|byte| byte.is_ascii_control() || matches!(*byte, b'/' | b'\\'))
}

fn canonical_absolute(path: &Path) -> bool {
    let raw = path.as_os_str().as_bytes();
    raw.len() <= MAX_PATH
        && raw.strip_prefix(b"/").is_some_and(|rest| {
            rest.split(|byte| *byte == b'/').all(literal_component)
        })
}

impl PdfRoot {
    pub(crate) fn from_workspace_parent(proof: ParentProof) -> Result<Self, Refusal> {
        // No fd calls yet. A rejected or stale drop never starts the opener.
        if !canonical_absolute(&proof.canonical)
            || !literal_component(proof.workspace_leaf.as_bytes())
            || proof.identity == proof.workspace
            || proof.identity.inode == 0
            || proof.workspace.inode == 0
        {
            return Err(Refusal::NotAllowed);
        }
        Ok(Self(Arc::new(proof), Arc::new(())))
    }

    pub(crate) fn visit(&self, stamp: VisitStamp) -> PdfVisit {
        PdfVisit {
            root: self.clone(),
            stamp,
            live: Arc::new(AtomicBool::new(true)),
            issued: false,
        }
    }

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.1, &other.1)
    }

    fn select_sibling<'a>(&self, path: &'a Path) -> Result<&'a OsStr, Refusal> {
        let raw = path.as_os_str().as_bytes();
        if raw.len() > MAX_PATH {
            return Err(Refusal::NotAllowed);
        }
        let Some(leaf) = raw
            .strip_prefix(self.0.canonical.as_os_str().as_bytes())
            .and_then(|suffix| suffix.strip_prefix(b"/"))
        else {
            return Err(Refusal::NotAllowed);
        };
        // Compare raw components, not Path::components, which can normalize
        // redundant separators and dots. There is exactly one direct child.
        if !literal_component(leaf)
            || leaf == self.0.workspace_leaf.as_bytes()
            || leaf.len() <= 4
            || !leaf[leaf.len() - 4..].eq_ignore_ascii_case(b".pdf")
        {
            return Err(Refusal::NotAllowed);
        }
        Ok(OsStr::from_bytes(leaf))
    }
}

/// Keeping this unique owner alive does not grant any other pane authority.
/// The controller must revoke it before leave/profile switch/modal transfer.
pub(crate) struct PdfVisit {
    root: PdfRoot,
    stamp: VisitStamp,
    live: Arc<AtomicBool>,
    issued: bool,
}

impl PdfVisit {
    pub(crate) fn revoke(&self) {
        self.live.store(false, Ordering::Release);
    }

    /// Scope check for an already prepared result. The opener's separate
    /// short byte-read deadline is not the user's review/Save deadline.
    pub(crate) fn is_live(&self, observed: VisitStamp) -> bool {
        observed == self.stamp && self.live.load(Ordering::Acquire)
    }

    pub(crate) fn admit(
        &mut self,
        root: &PdfRoot,
        observed: VisitStamp,
        path: &Path,
    ) -> Result<OpenRequest, Refusal> {
        if !self.is_live(observed) || !self.root.matches(root) || self.issued {
            return Err(Refusal::ScopeEnded);
        }
        let leaf = root.select_sibling(path)?.to_os_string();
        let deadline = Instant::now()
            .checked_add(OPEN_WINDOW)
            .ok_or(Refusal::ScopeEnded)?;
        self.issued = true;
        Ok(OpenRequest {
            leaf,
            root: self.root.clone(),
            lease: Lease {
                stamp: self.stamp,
                deadline,
                live: Arc::clone(&self.live),
            },
        })
    }
}

impl Drop for PdfVisit {
    fn drop(&mut self) {
        self.revoke();
    }
}

struct Lease {
    stamp: VisitStamp,
    deadline: Instant,
    live: Arc<AtomicBool>,
}

impl Lease {
    fn check(&self, observed: VisitStamp) -> Result<(), Refusal> {
        if observed == self.stamp
            && self.live.load(Ordering::Acquire)
            && Instant::now() < self.deadline
        {
            Ok(())
        } else {
            Err(Refusal::ScopeEnded)
        }
    }
}

pub(crate) struct OpenRequest {
    leaf: OsString,
    root: PdfRoot,
    lease: Lease,
}

pub(crate) struct OpenedPdf {
    file: File,
    stamp: ReadStamp,
}

/// Worker consent and metadata evidence only. The original filename and
/// path are gone. This is not a PDF-format or safe-to-render assertion.
pub(crate) struct ReadStamp {
    lease: Lease,
    // An opaque root identity, not the parent's fd, name or proof.
    root: Arc<()>,
    metadata: FileStamp,
}

impl ReadStamp {
    pub(crate) fn is_live(&self, observed: VisitStamp) -> bool {
        self.lease.check(observed).is_ok()
    }

    pub(crate) fn is_live_for_root(&self, root: &PdfRoot, observed: VisitStamp) -> bool {
        Arc::ptr_eq(&self.root, &root.1) && self.is_live(observed)
    }

    pub(crate) fn expected_size(&self) -> u64 {
        self.metadata.size
    }

    /// Transfer the already-checked inode observation to the document
    /// worker for an independent before/after byte-read comparison.
    /// This copies only fixed-size metadata; it does not reopen or stat.
    pub(crate) fn file_proof(&self, observed: VisitStamp) -> Result<PdfFileProof, Refusal> {
        self.lease.check(observed)?;
        PdfFileProof::new(
            self.metadata.identity.device,
            self.metadata.identity.inode,
            self.metadata.size,
            self.metadata.mtime.0,
            self.metadata.mtime.1,
        )
        .map_err(|_| Refusal::Unavailable)
    }

    /// Verify after a bounded worker copy, before exposing a typed ready
    /// result. The saved hash is of the bytes actually copied. This does
    /// not claim filesystem write exclusion against another local process.
    pub(crate) fn check_after_read(
        &self,
        file: &File,
        observed: VisitStamp,
    ) -> Result<(), Refusal> {
        self.lease.check(observed)?;
        let seen = FileStamp::for_file(file, false)?;
        if seen != self.metadata {
            return Err(Refusal::Unavailable);
        }
        self.lease.check(observed)
    }
}

impl OpenedPdf {
    pub(crate) fn into_worker_file(
        self,
        observed: VisitStamp,
    ) -> Result<(File, ReadStamp), Refusal> {
        self.stamp.check_after_read(&self.file, observed)?;
        Ok((self.file, self.stamp))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    identity: DirectoryIdentity,
    size: u64,
    mtime: (i64, i64),
}

impl FileStamp {
    fn for_file(file: impl AsFd, initial: bool) -> Result<Self, Refusal> {
        let metadata = fstat(file).map_err(|_| Refusal::Unavailable)?;
        Self::from_stat(&metadata, geteuid().as_raw(), initial)
    }

    fn from_stat(metadata: &Stat, owner: u32, initial: bool) -> Result<Self, Refusal> {
        let size = u64::try_from(metadata.st_size).map_err(|_| Refusal::NotAllowed)?;
        // A name replacement may unlink the original *after* it was pinned.
        // Never accept an alias or an originally unlinked/special input.
        if FileType::from_raw_mode(metadata.st_mode) != FileType::RegularFile
            || metadata.st_uid != owner
            || metadata.st_nlink > 1
            || (initial && metadata.st_nlink != 1)
            || !(1..=MAX_PDF_BYTES).contains(&size)
        {
            return Err(Refusal::NotAllowed);
        }
        let modified_nsecs =
            i64::try_from(metadata.st_mtime_nsec).map_err(|_| Refusal::Unavailable)?;
        Ok(Self {
            identity: DirectoryIdentity::from_stat(metadata),
            size,
            mtime: (metadata.st_mtime, modified_nsecs),
        })
    }
}

#[derive(Clone, Copy)]
enum FilesystemPolicy {
    Native,
    #[cfg(test)]
    PrivateFixture,
}

impl FilesystemPolicy {
    fn allows(self, magic: u64) -> bool {
        // Linux XFS, ext*, Btrfs and local volatile tmpfs. The trusted
        // Workspace authority and mount namespace are still prerequisites,
        // not learned from a signature. FUSE/network/pseudo stay refused.
        matches!(magic, 0x5846_5342 | 0xef53 | 0x9123_683e | 0x0102_1994)
            || match self {
                Self::Native => false,
                #[cfg(test)]
                Self::PrivateFixture => magic == 0x794c_7630,
            }
    }
}

fn metadata_flags() -> OFlags {
    OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn resolve_within() -> ResolveFlags {
    ResolveFlags::BENEATH
        | ResolveFlags::NO_XDEV
        | ResolveFlags::NO_SYMLINKS
        | ResolveFlags::NO_MAGICLINKS
}

fn proc_stat_kind(fd: impl AsFd, kind: FileType) -> Result<(), Refusal> {
    let fs = fstatfs(&fd).map_err(|_| Refusal::Unavailable)?;
    let metadata = fstat(fd).map_err(|_| Refusal::Unavailable)?;
    if fs.f_type != PROC_SUPER_MAGIC || FileType::from_raw_mode(metadata.st_mode) != kind {
        return Err(Refusal::Unavailable);
    }
    Ok(())
}

fn thread_fd_path(bytes: &[u8], pid: i32) -> Option<String> {
    let (tgid, tid) = std::str::from_utf8(bytes).ok()?.split_once("/task/")?;
    let native_tgid = pid.to_string();
    let tid_number: i32 = tid.parse().ok()?;
    if pid <= 0 || tgid != native_tgid || tid_number <= 0 || tid_number.to_string() != tid {
        return None;
    }
    Some(format!("{native_tgid}/task/{tid_number}/fd"))
}

fn thread_fd_directory(proc_root: &OwnedFd) -> Result<OwnedFd, Refusal> {
    proc_stat_kind(proc_root, FileType::Directory)?;
    // The real kernel contextual symlink yields the *calling worker*
    // thread, not the process leader or a caller-supplied filename.
    let link = openat2(
        proc_root,
        "thread-self",
        metadata_flags(),
        Mode::empty(),
        resolve_within(),
    )
    .map_err(|_| Refusal::Unavailable)?;
    proc_stat_kind(&link, FileType::Symlink)?;
    let mut bytes = [0_u8; 32];
    let read =
        readlinkat_raw(&link, "", bytes.as_mut_slice()).map_err(|_| Refusal::Unavailable)?;
    if read == bytes.len() {
        return Err(Refusal::Unavailable);
    }
    let directory = thread_fd_path(&bytes[..read], getpid().as_raw_nonzero().get())
        .ok_or(Refusal::Unavailable)?;
    let fd_dir = openat2(
        proc_root,
        directory.as_str(),
        metadata_flags() | OFlags::DIRECTORY,
        Mode::empty(),
        resolve_within(),
    )
    .map_err(|_| Refusal::Unavailable)?;
    proc_stat_kind(&fd_dir, FileType::Directory)?;
    Ok(fd_dir)
}

fn proc_slot_link(fd_dir: &OwnedFd, slot: &str) -> Result<OwnedFd, Refusal> {
    let link = openat2(
        fd_dir,
        slot,
        metadata_flags(),
        Mode::empty(),
        resolve_within(),
    )
    .map_err(|_| Refusal::Unavailable)?;
    proc_stat_kind(&link, FileType::Symlink)?;
    Ok(link)
}

fn validate_parent_fd(root: &ParentProof, policy: FilesystemPolicy) -> Result<(), Refusal> {
    let parent = fstat(&root.directory).map_err(|_| Refusal::Unavailable)?;
    let filesystem = fstatfs(&root.directory).map_err(|_| Refusal::Unavailable)?;
    let magic = u64::try_from(filesystem.f_type).map_err(|_| Refusal::NotAllowed)?;
    if DirectoryIdentity::from_stat(&parent) != root.identity
        || FileType::from_raw_mode(parent.st_mode) != FileType::Directory
        || parent.st_uid != geteuid().as_raw()
        || parent.st_mode & 0o022 != 0
        || !policy.allows(magic)
    {
        return Err(Refusal::NotAllowed);
    }
    Ok(())
}

fn still_named(root: &ParentProof, fd_dir: &OwnedFd) -> Result<(), Refusal> {
    // Recheck pathname drift from the kernel's own link for the held root.
    // We never open the original absolute root string again.
    let parent_link = proc_slot_link(fd_dir, &root.directory.as_raw_fd().to_string())?;
    let mut actual = [0_u8; MAX_PATH + 1];
    let read = readlinkat_raw(&parent_link, "", actual.as_mut_slice())
        .map_err(|_| Refusal::Unavailable)?;
    if read == actual.len() || &actual[..read] != root.canonical.as_os_str().as_bytes() {
        return Err(Refusal::ScopeEnded);
    }
    // The one known Workspace name is checked through metadata-only
    // confinement, not even a stat through a swapped mount or symlink.
    let workspace = openat2(
        &root.directory,
        root.workspace_leaf.as_os_str(),
        metadata_flags() | OFlags::DIRECTORY,
        Mode::empty(),
        resolve_within(),
    )
    .map_err(|_| Refusal::ScopeEnded)?;
    let current_workspace = fstat(workspace).map_err(|_| Refusal::ScopeEnded)?;
    if DirectoryIdentity::from_stat(&current_workspace) != root.workspace
        || FileType::from_raw_mode(current_workspace.st_mode) != FileType::Directory
        || current_workspace.st_uid != geteuid().as_raw()
        || current_workspace.st_mode & 0o7777 != 0o700
    {
        return Err(Refusal::ScopeEnded);
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Filesystem,
    Pinned,
    Reopened,
}

impl OpenRequest {
    /// Synchronous worker only. No URL, provider, shell, generic root
    /// discovery, reopening by pathname, or permitted symlink fallback.
    pub(crate) fn open_on_worker(
        self,
        root: &PdfRoot,
        observed: VisitStamp,
    ) -> Result<OpenedPdf, Refusal> {
        self.open_checked(root, observed, FilesystemPolicy::Native, |_| {})
    }

    fn open_checked(
        self,
        root: &PdfRoot,
        observed: VisitStamp,
        policy: FilesystemPolicy,
        mut step: impl FnMut(Step),
    ) -> Result<OpenedPdf, Refusal> {
        self.lease.check(observed)?;
        if !self.root.matches(root) {
            return Err(Refusal::ScopeEnded);
        }
        let parent = root.0.as_ref();

        step(Step::Filesystem);
        self.lease.check(observed)?;
        validate_parent_fd(parent, policy)?;
        // This one fixed kernel path is intentionally a mount; all
        // subsequent proc directory/link lookup is confined to it.
        let proc_root = openat2(
            CWD,
            "/proc",
            metadata_flags() | OFlags::DIRECTORY,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|_| Refusal::Unavailable)?;
        let fd_dir = thread_fd_directory(&proc_root)?;
        self.lease.check(observed)?;
        still_named(parent, &fd_dir)?;
        self.lease.check(observed)?;
        let pin = openat2(
            &parent.directory,
            self.leaf.as_os_str(),
            metadata_flags(),
            Mode::empty(),
            resolve_within(),
        )
        .map_err(|_| Refusal::Unavailable)?;
        // This is metadata-only, even for a nonregular leaf.
        let metadata = FileStamp::for_file(&pin, true)?;
        if !fcntl_getfl(&pin)
            .map_err(|_| Refusal::Unavailable)?
            .contains(OFlags::PATH)
        {
            return Err(Refusal::Unavailable);
        }
        drop(self.leaf);
        step(Step::Pinned);
        self.lease.check(observed)?;
        still_named(parent, &fd_dir)?;
        if FileStamp::for_file(&pin, false)? != metadata {
            return Err(Refusal::Unavailable);
        }
        let slot = pin.as_raw_fd().to_string();
        let proven_link = proc_slot_link(&fd_dir, &slot)?;
        self.lease.check(observed)?;

        // Only this kernel-generated numeric slot for our still-held
        // regular pin can be followed. A trusted proc mount namespace is
        // required; we do not accept an alternate proc root or raw path.
        let file = File::from(
            openat(
                &fd_dir,
                slot.as_str(),
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|_| Refusal::Unavailable)?,
        );
        drop(proven_link);
        step(Step::Reopened);
        self.lease.check(observed)?;
        let file_flags = fcntl_getfl(&file).map_err(|_| Refusal::Unavailable)?;
        let fd_flags = fcntl_getfd(&file).map_err(|_| Refusal::Unavailable)?;
        if file_flags.contains(OFlags::PATH)
            || !file_flags.contains(OFlags::NONBLOCK)
            || file_flags & OFlags::ACCMODE != OFlags::RDONLY
            || !fd_flags.contains(FdFlags::CLOEXEC)
            || FileStamp::for_file(&file, false)? != metadata
        {
            return Err(Refusal::Unavailable);
        }
        still_named(parent, &fd_dir)?;
        self.lease.check(observed)?;
        drop(pin);
        Ok(OpenedPdf {
            file,
            stamp: ReadStamp {
                lease: self.lease,
                root: Arc::clone(&root.1),
                metadata,
            },
        })
    }
}
