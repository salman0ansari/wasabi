//! Physical ownership boundary for a future explicit link attempt. This
//! fixture cannot open an existing profile, authorize a service or store
//! credentials. A capability proves only process-local workspace ownership.
use std::{
    ffi::OsString,
    fmt,
    os::{fd::OwnedFd, unix::fs::PermissionsExt},
    path::Path,
    sync::{Arc, Weak},
};

use rustix::fs::{self, AtFlags, CWD, Mode, OFlags};

const SCRATCH_ROOT: &str = "/tmp";
const PREFIX: &str = "wasabi-link-workspace-";
const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkspaceError {
    Unavailable,
    DifferentOwner,
    Changed,
    Retained,
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "Could not create a private link workspace.",
            Self::DifferentOwner => "This link attempt belongs to a different local workspace.",
            Self::Changed => "The private link workspace changed and was not reused.",
            Self::Retained => "The workspace was not empty and was left untouched.",
        })
    }
}
impl std::error::Error for WorkspaceError {}

struct Authority;

#[derive(Clone)]
pub(crate) struct ProfileCapability(Weak<Authority>);

impl fmt::Debug for ProfileCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProfileCapability(<private>)")
    }
}

impl ProfileCapability {
    pub(crate) fn is_live(&self) -> bool {
        self.0.upgrade().is_some()
    }

    pub(crate) fn same_owner(&self, other: &Self) -> bool {
        self.is_live() && other.is_live() && self.0.ptr_eq(&other.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    owner: u32,
    mode: u32,
}
impl Identity {
    fn read(fd: &OwnedFd) -> rustix::io::Result<Self> {
        let info = fs::fstat(fd)?;
        Ok(Self {
            device: info.st_dev,
            inode: info.st_ino,
            owner: info.st_uid,
            mode: info.st_mode & 0o7777,
        })
    }

    fn safe_parent(self) -> bool {
        self.mode & 0o022 == 0 || self.mode & 0o1000 != 0
    }
}

pub(crate) struct OwnedLinkWorkspace {
    root: OwnedFd,
    directory: OwnedFd,
    root_identity: Identity,
    identity: Identity,
    name: OsString,
    authority: Arc<Authority>,
    close_attempted: bool,
}

impl OwnedLinkWorkspace {
    pub(crate) fn create() -> Result<Self, WorkspaceError> {
        let root = fs::openat(CWD, SCRATCH_ROOT, DIR, Mode::empty())
            .map_err(|_| WorkspaceError::Unavailable)?;
        let root_identity = Identity::read(&root).map_err(|_| WorkspaceError::Unavailable)?;
        if !root_identity.safe_parent() {
            return Err(WorkspaceError::Unavailable);
        }

        // TMPDIR, caller flags and old profile paths never select this root.
        // Do not recursively delete a path even if opening it fails or a
        // replacement is observed before the workspace can be authenticated.
        let path = tempfile::Builder::new()
            .prefix(PREFIX)
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(SCRATCH_ROOT)
            .map_err(|_| WorkspaceError::Unavailable)?
            .keep();
        let name = path
            .file_name()
            .ok_or(WorkspaceError::Unavailable)?
            .to_owned();
        let directory =
            fs::openat(&root, &name, DIR, Mode::empty()).map_err(|_| WorkspaceError::Changed)?;
        let identity = Identity::read(&directory).map_err(|_| WorkspaceError::Changed)?;
        if identity.mode != 0o700 {
            return Err(WorkspaceError::Changed);
        }
        let workspace = Self {
            root,
            directory,
            root_identity,
            identity,
            name,
            authority: Arc::new(Authority),
            close_attempted: false,
        };
        workspace.ensure_named_identity()?;
        Ok(workspace)
    }

    pub(crate) fn capability(&self) -> ProfileCapability {
        ProfileCapability(Arc::downgrade(&self.authority))
    }

    pub(crate) fn verify(&self, presented: &ProfileCapability) -> Result<(), WorkspaceError> {
        if !self.capability().same_owner(presented) {
            return Err(WorkspaceError::DifferentOwner);
        }
        self.ensure_named_identity()?;
        let mut entries =
            fs::Dir::read_from(&self.directory).map_err(|_| WorkspaceError::Changed)?;
        while let Some(entry) = entries.read() {
            let entry = entry.map_err(|_| WorkspaceError::Changed)?;
            if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
                return Err(WorkspaceError::Retained);
            }
        }
        self.ensure_named_identity()
    }

    fn ensure_named_identity(&self) -> Result<(), WorkspaceError> {
        let root = fs::openat(CWD, SCRATCH_ROOT, DIR, Mode::empty())
            .map_err(|_| WorkspaceError::Changed)?;
        let named = fs::openat(&root, &self.name, DIR, Mode::empty())
            .map_err(|_| WorkspaceError::Changed)?;
        if Identity::read(&root).ok() != Some(self.root_identity)
            || Identity::read(&self.root).ok() != Some(self.root_identity)
            || Identity::read(&self.directory).ok() != Some(self.identity)
            || Identity::read(&named).ok() != Some(self.identity)
        {
            return Err(WorkspaceError::Changed);
        }
        Ok(())
    }

    /// End ownership, removing only the exact currently named empty workspace.
    /// Unexpected contents or a changed path are retained, not traversed.
    pub(crate) fn close(mut self) -> Result<(), WorkspaceError> {
        self.remove_empty()
    }

    fn remove_empty(&mut self) -> Result<(), WorkspaceError> {
        if std::mem::replace(&mut self.close_attempted, true) {
            return Ok(());
        }
        self.ensure_named_identity()?;
        fs::unlinkat(&self.root, &self.name, AtFlags::REMOVEDIR)
            .map_err(|_| WorkspaceError::Retained)
    }

    #[cfg(test)]
    pub(crate) fn test_path(&self) -> std::path::PathBuf {
        Path::new(SCRATCH_ROOT).join(&self.name)
    }
}

impl Drop for OwnedLinkWorkspace {
    fn drop(&mut self) {
        let _ = self.remove_empty();
    }
}

#[cfg(test)]
mod tests;
