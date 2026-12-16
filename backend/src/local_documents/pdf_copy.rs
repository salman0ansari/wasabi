//! Only writes an explicitly requested, already verified PDF copy into a
//! fixed directory under the held Workspace. Never reads an output path or
//! asks the OS to open the PDF.

use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::Write,
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use rustix::{
    fs::{self, AtFlags, FileType, Mode, OFlags, RenameFlags, ResolveFlags, Stat},
    io::Errno,
    process::geteuid,
};

const CACHE: &str = "attachments-v1";
const COPIES: &str = "pdf-copies";
const LINKED_COPIES: &str = "whatsapp-downloads";
const FILE_MODE: Mode = Mode::RUSR.union(Mode::WUSR);
const TO_CHILD: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_XDEV)
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_MAGICLINKS);
const DIR_OPEN: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const TEMP_OPEN: OFlags = OFlags::RDWR
    .union(OFlags::CREATE)
    .union(OFlags::EXCL)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
// Keep the output path independently bounded even if a caller makes a
// programming error when preparing a document for this worker.
const COPY_BYTES_MAX: usize = 8 * 1024 * 1024;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdfCopyUnavailable;

impl std::fmt::Display for PdfCopyUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The verified PDF copy could not be saved in this Workspace.")
    }
}

impl std::error::Error for PdfCopyUnavailable {}

#[derive(Debug, PartialEq, Eq)]
pub enum PdfCopyOutcome {
    Saved { relative_path: String },
    AlreadyExists { relative_path: String },
    PossiblySaved { relative_path: String },
}

/// Built from the actual Workspace guard's FDs, not from a selectable path.
/// The media worker also binds this physical Workspace to its own Store.
#[derive(Clone)]
pub struct PdfCopyRoot(Arc<Root>);

struct Root {
    parent: OwnedFd,
    workspace: OwnedFd,
    workspace_leaf: OsString,
    parent_id: Identity,
    workspace_id: Identity,
    owner: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity(u64, u64);

impl Identity {
    fn of(stat: &Stat) -> Self {
        Self(stat.st_dev, stat.st_ino)
    }
}

type Result<T> = std::result::Result<T, PdfCopyUnavailable>;

fn copy_io<T>(result: std::result::Result<T, Errno>) -> Result<T> {
    result.map_err(|_| PdfCopyUnavailable)
}

fn private_directory(stat: &Stat, owner: u32) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::Directory
        && stat.st_uid == owner
        && stat.st_mode & 0o7777 == 0o700
}

fn owned_parent(stat: &Stat, owner: u32) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::Directory
        && stat.st_uid == owner
        && stat.st_mode & 0o022 == 0
}

fn private_regular(stat: &Stat, owner: u32) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_uid == owner
        && stat.st_mode & 0o7777 == 0o600
        && stat.st_nlink == 1
}

fn named(parent: &OwnedFd, leaf: &OsStr) -> Result<Stat> {
    copy_io(fs::statat(parent, leaf, AtFlags::SYMLINK_NOFOLLOW))
}

fn local_mount(dir: &OwnedFd) -> Result<bool> {
    // Linux UAPI magic values: ext2/3/4, tmpfs, XFS, Btrfs and F2FS.
    // Unknown, FUSE, network and pseudo filesystems fail closed.
    Ok(matches!(
        copy_io(fs::fstatfs(dir))?.f_type as u32,
        0xef53 | 0x0102_1994 | 0x5846_5342 | 0x9123_683e | 0xf2f5_2010
    ))
}

impl PdfCopyRoot {
    pub fn from_workspace_fds(
        parent: OwnedFd,
        workspace: OwnedFd,
        workspace_leaf: OsString,
    ) -> Result<Self> {
        let raw = workspace_leaf.as_os_str().as_bytes();
        if raw.is_empty()
            || raw.len() > 255
            || matches!(raw, b"." | b"..")
            || raw.contains(&b'/')
            || raw.contains(&0)
        {
            return Err(PdfCopyUnavailable);
        }
        let owner = geteuid().as_raw();
        let parent_stat = copy_io(fs::fstat(&parent))?;
        let workspace_stat = copy_io(fs::fstat(&workspace))?;
        if !owned_parent(&parent_stat, owner)
            || !private_directory(&workspace_stat, owner)
            || parent_stat.st_dev != workspace_stat.st_dev
            || !local_mount(&parent)?
        {
            return Err(PdfCopyUnavailable);
        }
        let root = Root {
            parent,
            workspace,
            workspace_leaf,
            parent_id: Identity::of(&parent_stat),
            workspace_id: Identity::of(&workspace_stat),
            owner,
        };
        root.revalidate()?;
        Ok(Self(Arc::new(root)))
    }

    pub(crate) fn binds(&self, directory: (u64, u64)) -> bool {
        self.0.workspace_id == Identity(directory.0, directory.1)
    }
}

impl Root {
    fn revalidate(&self) -> Result<()> {
        let parent = copy_io(fs::fstat(&self.parent))?;
        let workspace = copy_io(fs::fstat(&self.workspace))?;
        let named_workspace = named(&self.parent, &self.workspace_leaf)?;
        let current_workspace = copy_io(fs::openat2(
            &self.parent,
            &self.workspace_leaf,
            DIR_OPEN,
            Mode::empty(),
            TO_CHILD,
        ))?;
        let confined_workspace = copy_io(fs::fstat(&current_workspace))?;
        if !owned_parent(&parent, self.owner)
            || Identity::of(&parent) != self.parent_id
            || !private_directory(&workspace, self.owner)
            || Identity::of(&workspace) != self.workspace_id
            || !private_directory(&named_workspace, self.owner)
            || Identity::of(&named_workspace) != self.workspace_id
            || Identity::of(&confined_workspace) != self.workspace_id
        {
            return Err(PdfCopyUnavailable);
        }
        Ok(())
    }
}

struct Child {
    fd: OwnedFd,
    id: Identity,
}

impl Child {
    fn ensure(parent: &OwnedFd, leaf: &str, owner: u32) -> Result<Self> {
        let open = || fs::openat2(parent, leaf, DIR_OPEN, Mode::empty(), TO_CHILD);
        let fd = match open() {
            Ok(fd) => fd,
            Err(Errno::NOENT) => {
                match fs::mkdirat(parent, leaf, Mode::RWXU) {
                    Ok(()) => copy_io(fs::fsync(parent))?,
                    Err(Errno::EXIST) => {}
                    Err(_) => return Err(PdfCopyUnavailable),
                }
                copy_io(open())?
            }
            Err(_) => return Err(PdfCopyUnavailable),
        };
        let stat = copy_io(fs::fstat(&fd))?;
        if !private_directory(&stat, owner) {
            return Err(PdfCopyUnavailable);
        }
        let child = Self {
            fd,
            id: Identity::of(&stat),
        };
        child.revalidate(parent, leaf, owner)?;
        Ok(child)
    }

    fn revalidate(&self, parent: &OwnedFd, leaf: &str, owner: u32) -> Result<()> {
        let stat = named(parent, OsStr::new(leaf))?;
        let confined = copy_io(fs::openat2(parent, leaf, DIR_OPEN, Mode::empty(), TO_CHILD))?;
        if !private_directory(&stat, owner)
            || Identity::of(&stat) != self.id
            || Identity::of(&copy_io(fs::fstat(&confined))?) != self.id
        {
            return Err(PdfCopyUnavailable);
        }
        Ok(())
    }
}

struct Temp<'a> {
    dir: &'a OwnedFd,
    file: File,
    leaf: String,
    id: Identity,
    owner: u32,
    published: bool,
}

impl<'a> Temp<'a> {
    fn create(dir: &'a OwnedFd, owner: u32) -> Result<Self> {
        for _ in 0..32 {
            let sequence = TEMP_SEQUENCE.load(Ordering::Relaxed);
            let next = sequence.checked_add(1).ok_or(PdfCopyUnavailable)?;
            if TEMP_SEQUENCE
                .compare_exchange(sequence, next, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
            {
                continue;
            }
            let leaf = format!(".copy-{}-{sequence:016x}", std::process::id());
            match fs::openat(dir, leaf.as_str(), TEMP_OPEN, FILE_MODE) {
                Ok(fd) => {
                    let stat = copy_io(fs::fstat(&fd))?;
                    // From here cleanup only ever targets this exact inode
                    // while it remains under the name we exclusively made.
                    let temp = Self {
                        dir,
                        file: File::from(fd),
                        leaf,
                        id: Identity::of(&stat),
                        owner,
                        published: false,
                    };
                    copy_io(fs::fchmod(&temp.file, FILE_MODE))?;
                    temp.verify_len(0)?;
                    return Ok(temp);
                }
                Err(Errno::EXIST) => {}
                Err(_) => return Err(PdfCopyUnavailable),
            }
        }
        Err(PdfCopyUnavailable)
    }

    fn verify_len(&self, len: usize) -> Result<()> {
        let file = copy_io(fs::fstat(&self.file))?;
        let entry = named(self.dir, OsStr::new(&self.leaf))?;
        if !private_regular(&file, self.owner)
            || !private_regular(&entry, self.owner)
            || Identity::of(&entry) != self.id
            || Identity::of(&file) != self.id
            || file.st_size != len as i64
        {
            return Err(PdfCopyUnavailable);
        }
        Ok(())
    }
}

impl Drop for Temp<'_> {
    fn drop(&mut self) {
        if !self.published
            && named(self.dir, OsStr::new(&self.leaf)).is_ok_and(|entry| {
                FileType::from_raw_mode(entry.st_mode) == FileType::RegularFile
                    && entry.st_uid == self.owner
                    && entry.st_nlink == 1
                    && Identity::of(&entry) == self.id
            })
        {
            let _ = fs::unlinkat(self.dir, self.leaf.as_str(), AtFlags::empty());
        }
    }
}

// Use the same filesystem boundary as local saved PDFs. Only the strictly
// typed extension and the exact local message ID can generate a linked name.
pub(crate) fn publish_linked_copy(
    root: &PdfCopyRoot,
    id: i64,
    kind: crate::whatsapp_text::media::MediaKind,
    verified_bytes: &[u8],
    still_requested: impl Fn() -> bool,
) -> Result<PdfCopyOutcome> {
    let ext = match kind {
        crate::whatsapp_text::media::MediaKind::ImageJpeg => "jpg",
        crate::whatsapp_text::media::MediaKind::ImagePng => "png",
        crate::whatsapp_text::media::MediaKind::Pdf => "pdf",
        crate::whatsapp_text::media::MediaKind::AudioOpus
        | crate::whatsapp_text::media::MediaKind::VoiceOpus => "ogg",
        crate::whatsapp_text::media::MediaKind::StickerWebp => "webp",
        crate::whatsapp_text::media::MediaKind::VideoMp4 => "mp4",
    };
    publish_copy(
        root,
        LINKED_COPIES,
        &format!("WhatsApp-{id}.{ext}"),
        id,
        verified_bytes,
        still_requested,
        sync_copy_directory,
    )
}

pub(crate) fn publish_pdf_copy(
    root: &PdfCopyRoot,
    id: i64,
    verified_bytes: &[u8],
    still_requested: impl Fn() -> bool,
) -> Result<PdfCopyOutcome> {
    publish(
        root,
        id,
        verified_bytes,
        still_requested,
        sync_copy_directory,
    )
}

fn sync_copy_directory(dir: &OwnedFd) -> std::result::Result<(), Errno> {
    fs::fsync(dir)
}

fn publish(
    root: &PdfCopyRoot,
    id: i64,
    verified_bytes: &[u8],
    still_requested: impl Fn() -> bool,
    finish: impl FnOnce(&OwnedFd) -> std::result::Result<(), Errno>,
) -> Result<PdfCopyOutcome> {
    publish_copy(
        root,
        COPIES,
        &format!("PDF-{id}.pdf"),
        id,
        verified_bytes,
        still_requested,
        finish,
    )
}

fn publish_copy(
    root: &PdfCopyRoot,
    collection: &str,
    leaf: &str,
    id: i64,
    verified_bytes: &[u8],
    still_requested: impl Fn() -> bool,
    finish: impl FnOnce(&OwnedFd) -> std::result::Result<(), Errno>,
) -> Result<PdfCopyOutcome> {
    if id <= 0 || !(1..=COPY_BYTES_MAX).contains(&verified_bytes.len()) || !still_requested() {
        return Err(PdfCopyUnavailable);
    }
    let root = &root.0;
    root.revalidate()?;
    let cache = Child::ensure(&root.workspace, CACHE, root.owner)?;
    let copies = Child::ensure(&cache.fd, collection, root.owner)?;
    let revalidate = || {
        root.revalidate()?;
        cache.revalidate(&root.workspace, CACHE, root.owner)?;
        copies.revalidate(&cache.fd, collection, root.owner)
    };
    revalidate()?;
    if !still_requested() {
        return Err(PdfCopyUnavailable);
    }
    let relative_path = format!("{CACHE}/{collection}/{leaf}");
    let mut temp = Temp::create(&copies.fd, root.owner)?;
    temp.file
        .write_all(verified_bytes)
        .and_then(|()| temp.file.sync_all())
        .map_err(|_| PdfCopyUnavailable)?;
    temp.verify_len(verified_bytes.len())?;
    revalidate()?;
    if !still_requested() {
        return Err(PdfCopyUnavailable);
    }
    match fs::renameat_with(
        &copies.fd,
        temp.leaf.as_str(),
        &copies.fd,
        leaf,
        RenameFlags::NOREPLACE,
    ) {
        Ok(()) => temp.published = true,
        Err(Errno::EXIST) => return Ok(PdfCopyOutcome::AlreadyExists { relative_path }),
        Err(_) => return Err(PdfCopyUnavailable),
    }

    // Beyond this commit point we never remove the named file, even when
    // neighboring filesystem state changed or directory fsync failed.
    let finalized = (|| {
        copy_io(finish(&copies.fd))?;
        revalidate()?;
        let output = named(&copies.fd, OsStr::new(leaf))?;
        if !private_regular(&output, root.owner)
            || Identity::of(&output) != temp.id
            || output.st_size != verified_bytes.len() as i64
        {
            return Err(PdfCopyUnavailable);
        }
        Ok(())
    })();
    Ok(if finalized.is_ok() {
        PdfCopyOutcome::Saved { relative_path }
    } else {
        PdfCopyOutcome::PossiblySaved { relative_path }
    })
}

#[cfg(test)]
mod tests;
