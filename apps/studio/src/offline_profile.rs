//! Linux directory capability for Wasabi Workspaces. It never opens
//! SQLite, adopts a different profile, or deletes a public path.

use std::{
    ffi::OsString,
    fmt,
    fs::File,
    io::{Read, Write},
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    path::{Component, Path, PathBuf},
};

use rustix::{
    fs::{self, AtFlags, CWD, FileType, FlockOperation, Mode, OFlags, RenameFlags, Stat},
    io::Errno,
    process::geteuid,
};

use wasabi_backend::local_documents::PdfCopyRoot;

use crate::durable_text::pdf_input::{DirectoryIdentity, ParentProof, PdfRoot};

const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const NEW_FILE_FLAGS: OFlags = OFlags::WRONLY
    .union(OFlags::CREATE)
    .union(OFlags::EXCL)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const MARKER: &str = ".wasabi-offline-workspace";
const MAGIC: &str = "wasabi-studio-offline-workspace/v1\n";
const DB: &str = "wasabi-backend.sqlite3";
const CACHE: &str = "attachments-v1";
const SIDECARS: &[&[u8]] = &[
    b"wasabi-backend.sqlite3-wal",
    b"wasabi-backend.sqlite3-shm",
    b"wasabi-backend.sqlite3-journal",
];
const RESERVATION_PREFIX: &str = ".wasabi-offline-reservation-";
const PRIMARY_PARENT: &str = ".wasabi-workspaces";
const PRIMARY_WORKSPACE: &str = "primary";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenError {
    Path,
    Unrecognized,
    UnsafeEntry,
    Busy,
    Occupied,
    Changed,
    Io,
}

impl OpenError {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Path => "Choose a new absolute workspace path under an existing owned directory.",
            Self::Unrecognized => {
                "This directory is not a recognized offline workspace. No files were opened as a profile."
            }
            Self::UnsafeEntry => "This workspace contains an unsafe entry. It was not opened.",
            Self::Busy => "This offline workspace is already open.",
            Self::Occupied => "Something else created this path. Nothing there was replaced.",
            Self::Changed => "The workspace path or identity changed. It was not reopened.",
            Self::Io => "Could not prepare or verify the private offline workspace.",
        }
    }
}
impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}
impl std::error::Error for OpenError {}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
}
impl Identity {
    fn at(stat: &Stat) -> Self {
        Self {
            device: stat.st_dev,
            inode: stat.st_ino,
        }
    }
}

fn path_parts(path: &Path) -> Result<(PathBuf, OsString), OpenError> {
    let raw = path.as_os_str().as_bytes();
    if !path.is_absolute()
        || raw.contains(&0)
        || raw.split(|byte| *byte == b'/').any(|part| {
            matches!(part, b"." | b".." | b"wasabi" | b"wasabi-studio")
                || part.starts_with(RESERVATION_PREFIX.as_bytes())
        })
    {
        return Err(OpenError::Path);
    }
    let clean: PathBuf = path.components().map(|part| part.as_os_str()).collect();
    let leaf = clean.file_name().ok_or(OpenError::Path)?.to_owned();
    let parent = clean
        .parent()
        .filter(|p| *p != Path::new("/"))
        .ok_or(OpenError::Path)?;
    Ok((parent.to_owned(), leaf))
}

fn trusted_ancestor(current: &Stat, user: u32) -> bool {
    (current.st_uid == 0 || current.st_uid == user)
        && (current.st_mode & 0o022 == 0 || current.st_mode & 0o1000 != 0)
}

fn strict_leaf(stat: &Stat, user: u32) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::Directory
        && stat.st_uid == user
        && stat.st_mode & 0o7777 == 0o700
}

fn private_file(stat: &Stat, user: u32) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_uid == user
        && stat.st_nlink == 1
        && stat.st_mode & 0o7777 == 0o600
}

fn open_parent(parent: &Path, user: u32) -> Result<OwnedFd, OpenError> {
    let mut current =
        fs::openat(CWD, "/", DIRECTORY_FLAGS, Mode::empty()).map_err(|_| OpenError::Path)?;
    if !trusted_ancestor(&fs::fstat(&current).map_err(|_| OpenError::Path)?, user) {
        return Err(OpenError::Path);
    }
    for part in parent.components() {
        match part {
            Component::RootDir => (),
            Component::Normal(name) => {
                current = fs::openat(&current, name, DIRECTORY_FLAGS, Mode::empty())
                    .map_err(|_| OpenError::Path)?;
                if !trusted_ancestor(&fs::fstat(&current).map_err(|_| OpenError::Path)?, user) {
                    return Err(OpenError::Path);
                }
            }
            _ => return Err(OpenError::Path),
        }
    }
    let direct = fs::fstat(&current).map_err(|_| OpenError::Path)?;
    if direct.st_uid != user || direct.st_mode & 0o022 != 0 {
        return Err(OpenError::Path);
    }
    Ok(current)
}

fn verify_named(
    parent: &OwnedFd,
    leaf: &std::ffi::OsStr,
    expected: Identity,
    user: u32,
) -> Result<(), OpenError> {
    let stat =
        fs::statat(parent, leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| OpenError::Changed)?;
    if !strict_leaf(&stat, user) || Identity::at(&stat) != expected {
        return Err(OpenError::Changed);
    }
    Ok(())
}

fn lock(dir: &OwnedFd) -> Result<(), OpenError> {
    fs::flock(dir, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
        if error == Errno::WOULDBLOCK {
            OpenError::Busy
        } else {
            OpenError::Io
        }
    })
}

fn marker_bytes(directory: Identity, database: Identity) -> String {
    format!(
        "{MAGIC}{:016x}:{:016x}\n{:016x}:{:016x}\n",
        directory.device, directory.inode, database.device, database.inode
    )
}

fn verify_contents(dir: &OwnedFd, directory: Identity, user: u32) -> Result<Identity, OpenError> {
    let mut entries = fs::Dir::read_from(dir).map_err(|_| OpenError::Io)?;
    let mut database = None;
    let mut marker = None;
    while let Some(entry) = entries.read() {
        let entry = entry.map_err(|_| OpenError::Io)?;
        let name = entry.file_name();
        let bytes = name.to_bytes();
        if matches!(bytes, b"." | b"..") {
            continue;
        }
        if bytes == crate::whatsapp_link::protocol_store::DIRECTORY.as_bytes()
            || bytes == crate::whatsapp_link::protocol_store::STAGING.as_bytes()
            || crate::whatsapp_link::protocol_store::retired_leaf(bytes)
        {
            // The link worker verifies its entire protocol store separately,
            // including ownership, same mount and the physical database ID.
            let info = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| OpenError::UnsafeEntry)?;
            if !strict_leaf(&info, user) {
                return Err(OpenError::UnsafeEntry);
            }
            continue;
        }
        if bytes != MARKER.as_bytes()
            && bytes != DB.as_bytes()
            && bytes != CACHE.as_bytes()
            && !SIDECARS.contains(&bytes)
        {
            return Err(OpenError::Unrecognized);
        }
        let info =
            fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| OpenError::UnsafeEntry)?;
        if bytes == CACHE.as_bytes() {
            if !strict_leaf(&info, user) {
                return Err(OpenError::UnsafeEntry);
            }
            continue;
        }
        if !private_file(&info, user) {
            return Err(OpenError::UnsafeEntry);
        }
        if bytes == DB.as_bytes() {
            database = Some(Identity::at(&info));
        } else if bytes == MARKER.as_bytes() {
            marker = Some(Identity::at(&info));
        }
    }
    let (Some(database), Some(marker)) = (database, marker) else {
        return Err(OpenError::Unrecognized);
    };
    let expected = marker_bytes(directory, database);
    let opened = fs::openat(
        dir,
        MARKER,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|_| OpenError::UnsafeEntry)?;
    let actual = fs::fstat(&opened).map_err(|_| OpenError::UnsafeEntry)?;
    if !private_file(&actual, user)
        || Identity::at(&actual) != marker
        || actual.st_size != expected.len() as i64
    {
        return Err(OpenError::Unrecognized);
    }
    // Bound the read even if a same-user process changes this file.
    let mut observed = Vec::with_capacity(expected.len() + 1);
    File::from(opened)
        .take((expected.len() + 1) as u64)
        .read_to_end(&mut observed)
        .map_err(|_| OpenError::Io)?;
    if observed != expected.as_bytes() {
        return Err(OpenError::Unrecognized);
    }
    Ok(database)
}

struct Reservation<'a> {
    parent: &'a OwnedFd,
    name: OsString,
    dir: OwnedFd,
    identity: Identity,
    database: Option<Identity>,
    marker: Option<Identity>,
    user: u32,
    published: bool,
}

impl<'a> Reservation<'a> {
    fn create(parent: &'a OwnedFd, user: u32) -> Result<Self, OpenError> {
        for _ in 0..3 {
            let mut entropy = [0; 16];
            getrandom::fill(&mut entropy).map_err(|_| OpenError::Io)?;
            let mut name = RESERVATION_PREFIX.to_owned();
            use fmt::Write as _;
            for byte in entropy {
                write!(name, "{byte:02x}").map_err(|_| OpenError::Io)?;
            }
            let name = OsString::from(name);
            match fs::mkdirat(parent, &name, Mode::RWXU) {
                Ok(()) => (),
                Err(Errno::EXIST) => continue,
                Err(_) => return Err(OpenError::Io),
            }
            // If the just-created directory cannot be authenticated, leave
            // it alone rather than trying to remove an unchecked pathname.
            let dir = fs::openat(parent, &name, DIRECTORY_FLAGS, Mode::empty())
                .map_err(|_| OpenError::Changed)?;
            let info = fs::fstat(&dir).map_err(|_| OpenError::Changed)?;
            if !strict_leaf(&info, user) {
                return Err(OpenError::Changed);
            }
            let identity = Identity::at(&info);
            lock(&dir)?;
            verify_named(parent, &name, identity, user)?;
            return Ok(Self {
                parent,
                name,
                dir,
                identity,
                database: None,
                marker: None,
                user,
                published: false,
            });
        }
        Err(OpenError::Io)
    }

    fn prepare(&mut self) -> Result<Identity, OpenError> {
        let db = self.create_file(DB)?;
        let database = identity_of_file(&db, self.user)?;
        self.database = Some(database);
        fs::fsync(&db).map_err(|_| OpenError::Io)?;
        let marker = self.create_file(MARKER)?;
        self.marker = Some(identity_of_file(&marker, self.user)?);
        let mut marker = File::from(marker);
        marker
            .write_all(marker_bytes(self.identity, database).as_bytes())
            .and_then(|()| marker.sync_all())
            .map_err(|_| OpenError::Io)?;
        fs::fsync(&self.dir).map_err(|_| OpenError::Io)?;
        Ok(database)
    }

    fn create_file(&self, name: &str) -> Result<OwnedFd, OpenError> {
        let fd = fs::openat(&self.dir, name, NEW_FILE_FLAGS, Mode::RUSR | Mode::WUSR)
            .map_err(|_| OpenError::Io)?;
        fs::fchmod(&fd, Mode::RUSR | Mode::WUSR).map_err(|_| OpenError::Io)?;
        Ok(fd)
    }

    fn publish(&mut self, leaf: &std::ffi::OsStr) -> Result<(), OpenError> {
        verify_named(self.parent, &self.name, self.identity, self.user)?;
        let database = self.database.ok_or(OpenError::Io)?;
        if verify_contents(&self.dir, self.identity, self.user)? != database {
            return Err(OpenError::Changed);
        }
        fs::renameat_with(
            self.parent,
            &self.name,
            self.parent,
            leaf,
            RenameFlags::NOREPLACE,
        )
        .map_err(|error| {
            if error == Errno::EXIST {
                OpenError::Occupied
            } else {
                OpenError::Io
            }
        })?;
        self.published = true;
        fs::fsync(self.parent).map_err(|_| OpenError::Io)?;
        Ok(())
    }

    fn retained_only_owned_entries(&self) -> bool {
        let Ok(mut dir) = fs::Dir::read_from(&self.dir) else {
            return false;
        };
        while let Some(entry) = dir.read() {
            let Ok(entry) = entry else {
                return false;
            };
            let name = entry.file_name();
            let owned = match name.to_bytes() {
                b"." | b".." => continue,
                b if b == DB.as_bytes() => self.database,
                b if b == MARKER.as_bytes() => self.marker,
                _ => return false,
            };
            let Ok(info) = fs::statat(&self.dir, name, AtFlags::SYMLINK_NOFOLLOW) else {
                return false;
            };
            if !private_file(&info, self.user) || owned != Some(Identity::at(&info)) {
                return false;
            }
        }
        true
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.published
            || verify_named(self.parent, &self.name, self.identity, self.user).is_err()
            || !self.retained_only_owned_entries()
        {
            return;
        }
        for (name, expected) in [(MARKER, self.marker), (DB, self.database)] {
            if let (Some(expected), Ok(stat)) = (
                expected,
                fs::statat(&self.dir, name, AtFlags::SYMLINK_NOFOLLOW),
            ) && private_file(&stat, self.user)
                && Identity::at(&stat) == expected
            {
                let _ = fs::unlinkat(&self.dir, name, AtFlags::empty());
            }
        }
        if verify_named(self.parent, &self.name, self.identity, self.user).is_ok() {
            // Directory only, no traversal or recursive cleanup. Never
            // remove a public target, even after an error in fsync.
            let _ = fs::unlinkat(self.parent, &self.name, AtFlags::REMOVEDIR);
        }
    }
}

fn identity_of_file(fd: &OwnedFd, user: u32) -> Result<Identity, OpenError> {
    let info = fs::fstat(fd).map_err(|_| OpenError::Io)?;
    if !private_file(&info, user) {
        return Err(OpenError::UnsafeEntry);
    }
    Ok(Identity::at(&info))
}

/// Persistent named profile authority. The lock lives as long as this
/// capability. A future caller must keep it until its SQLite worker joins.
pub(crate) struct OwnedOfflineProfile {
    path: PathBuf,
    dir: OwnedFd,
    directory: Identity,
    database: Identity,
    user: u32,
    // Optional media capabilities hold duplicates of the verified descriptor
    // identities. This does not add a new path parameter to Workspace launch.
    pdf_input: Option<PdfRoot>,
    pdf_copy: Option<PdfCopyRoot>,
}

impl OwnedOfflineProfile {
    pub(crate) fn acquire(path: &Path) -> Result<Self, OpenError> {
        let user = geteuid().as_raw();
        let (parent_path, leaf) = path_parts(path)?;
        let parent = open_parent(&parent_path, user)?;
        Self::acquire_in(parent_path, leaf, parent, user)
    }

    pub(crate) fn acquire_primary(home: &Path) -> Result<Self, OpenError> {
        let user = geteuid().as_raw();
        if user == 0 || !home.is_absolute() || home == Path::new("/") {
            return Err(OpenError::Path);
        }
        let (parent_path, leaf) = path_parts(&home.join(PRIMARY_PARENT).join(PRIMARY_WORKSPACE))?;
        let home_path = parent_path.parent().ok_or(OpenError::Path)?;
        let home = open_parent(home_path, user)?;
        let created = match fs::mkdirat(&home, PRIMARY_PARENT, Mode::RWXU) {
            Ok(()) => true,
            Err(Errno::EXIST) => false,
            Err(_) => return Err(OpenError::Io),
        };
        // Do not use a shared, redirected, or unowned account/media parent.
        // Acquire the actual child with the same held HOME descriptor.
        let parent = fs::openat(&home, PRIMARY_PARENT, DIRECTORY_FLAGS, Mode::empty())
            .map_err(|_| OpenError::UnsafeEntry)?;
        let stat = fs::fstat(&parent).map_err(|_| OpenError::Io)?;
        verify_named(&home, PRIMARY_PARENT.as_ref(), Identity::at(&stat), user)?;
        if created {
            fs::fsync(&home).map_err(|_| OpenError::Io)?;
        }
        Self::acquire_in(parent_path, leaf, parent, user)
    }

    fn acquire_in(
        parent_path: PathBuf,
        leaf: OsString,
        parent: OwnedFd,
        user: u32,
    ) -> Result<Self, OpenError> {
        let final_path = parent_path.join(&leaf);
        let mut profile = match fs::openat(&parent, &leaf, DIRECTORY_FLAGS, Mode::empty()) {
            Ok(dir) => {
                let stat = fs::fstat(&dir).map_err(|_| OpenError::Io)?;
                if !strict_leaf(&stat, user) {
                    return Err(OpenError::UnsafeEntry);
                }
                lock(&dir)?;
                let directory = Identity::at(&stat);
                verify_named(&parent, &leaf, directory, user)?;
                let database = verify_contents(&dir, directory, user)?;
                Self {
                    path: final_path,
                    dir,
                    directory,
                    database,
                    user,
                    pdf_input: None,
                    pdf_copy: None,
                }
            }
            Err(Errno::NOENT) => {
                let mut stage = Reservation::create(&parent, user)?;
                let database = stage.prepare()?;
                let dir = stage.dir.try_clone().map_err(|_| OpenError::Io)?;
                let directory = stage.identity;
                let live_parent = open_parent(&parent_path, user)?;
                if Identity::at(&fs::fstat(&parent).map_err(|_| OpenError::Io)?)
                    != Identity::at(&fs::fstat(&live_parent).map_err(|_| OpenError::Changed)?)
                {
                    return Err(OpenError::Changed);
                }
                stage.publish(&leaf)?;
                Self {
                    path: final_path,
                    dir,
                    directory,
                    database,
                    user,
                    pdf_input: None,
                    pdf_copy: None,
                }
            }
            Err(_) => return Err(OpenError::UnsafeEntry),
        };
        profile.verified_path()?;
        // The original owned parent is the only import root; neither the
        // source path nor a new user-selected root can mint this capability.
        if let Ok(source_parent) = parent.try_clone()
            && let Ok(stat) = fs::fstat(&parent)
        {
            profile.pdf_input = PdfRoot::from_workspace_parent(ParentProof {
                directory: source_parent,
                identity: DirectoryIdentity {
                    device: stat.st_dev,
                    inode: stat.st_ino,
                },
                canonical: parent_path,
                workspace_leaf: leaf.clone(),
                workspace: DirectoryIdentity {
                    device: profile.directory.device,
                    inode: profile.directory.inode,
                },
            })
            .ok();
        }
        if let Ok(workspace) = profile.dir.try_clone() {
            profile.pdf_copy = PdfCopyRoot::from_workspace_fds(parent, workspace, leaf).ok();
        }
        Ok(profile)
    }

    pub(crate) fn whatsapp_root(
        &self,
    ) -> Option<crate::whatsapp_link::protocol_store::WorkspaceRoot> {
        self.verified_path().ok()?;
        crate::whatsapp_link::protocol_store::WorkspaceRoot::from_verified(
            self.dir.try_clone().ok()?,
        )
        .ok()
    }

    pub(crate) fn pdf_input_root(&self) -> Option<PdfRoot> {
        self.pdf_input.clone()
    }

    pub(crate) fn pdf_copy_root(&self) -> Option<PdfCopyRoot> {
        self.pdf_copy.clone()
    }

    /// Recheck identity before handing this ordinary absolute path to the
    /// path-based Store, and again after startup. This is not atomic against
    /// arbitrary changes by the same UID; the lock coordinates Wasabi opens.
    pub(crate) fn verified_path(&self) -> Result<&Path, OpenError> {
        let (parent, leaf) = path_parts(&self.path)?;
        let parent = open_parent(&parent, self.user)?;
        let descriptor = fs::fstat(&self.dir).map_err(|_| OpenError::Changed)?;
        if !strict_leaf(&descriptor, self.user) || Identity::at(&descriptor) != self.directory {
            return Err(OpenError::Changed);
        }
        verify_named(&parent, &leaf, self.directory, self.user)?;
        if verify_contents(&self.dir, self.directory, self.user)? != self.database {
            return Err(OpenError::Changed);
        }
        verify_named(&parent, &leaf, self.directory, self.user)?;
        Ok(&self.path)
    }
}

#[cfg(test)]
mod tests;
