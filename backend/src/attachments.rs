//! Blocking, local-only staging for Wasabi's private Linux profile.
//!
//! Cache entries are content-addressed and published once, never overwritten.
//! A staged object is not an outbox reference: a cancelled send or a crash
//! can leave an unreferenced object or an unpublished partial. There is no GC
//! here. Reference tracking and coordinated recovery belong to a later layer.
//! Run these bounded blocking operations off the UI/async executor thread.
//!
//! This is an attachment cache, not a media decoder, renderer or client.
//! The type check recognizes only a conservative PNG/JPEG envelope. It does
//! not certify that compressed image data is decodable or safe to display.

use std::{
    fmt,
    fs::File,
    io::{self, Read, Write},
    path::{Component, Path},
    str::FromStr,
    sync::atomic::{AtomicU64, Ordering},
};

use rustix::{
    fd::OwnedFd,
    fs::{
        AtFlags, CWD, FileType, Mode, OFlags, RenameFlags, fchmod, fstat, fsync, mkdirat, openat,
        renameat_with, unlinkat,
    },
    io::Errno,
    process::geteuid,
};
use sha2::{Digest, Sha256};

/// The caller may supply a smaller cap, but not a larger one.
pub const MAX_ATTACHMENT_BYTES: u64 = 16 * 1024 * 1024;
const CACHE: &str = "attachments-v1";
const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const SEALED: Mode = Mode::RUSR;
static NEXT_PARTIAL: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Png,
    Jpeg,
}

impl Kind {
    pub const fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

/// Hash of the exact bytes, serialized as 64 lowercase hexadecimal
/// characters. No raw string is ever used to look up a cache path.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct AttachmentId([u8; 32]);

impl fmt::Display for AttachmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for AttachmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Do not leak an identifier derived from private media in logs.
        f.write_str("AttachmentId(…)")
    }
}

impl FromStr for AttachmentId {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        fn nibble(byte: u8) -> Result<u8> {
            match byte {
                b'0'..=b'9' => Ok(byte - b'0'),
                b'a'..=b'f' => Ok(byte - b'a' + 10),
                _ => Err(Error::InvalidId),
            }
        }

        if value.len() != 64 {
            return Err(Error::InvalidId);
        }
        let mut hash = [0; 32];
        for (out, pair) in hash.iter_mut().zip(value.as_bytes().chunks_exact(2)) {
            *out = nibble(pair[0])? << 4 | nibble(pair[1])?;
        }
        Ok(Self(hash))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub id: AttachmentId,
    pub kind: Kind,
    pub size: u64,
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    InvalidProfile,
    UnsafeEntry,
    InvalidId,
    InvalidLimit,
    Empty,
    TooLarge,
    KindMismatch,
    NotFound,
    Corrupt,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Io(_) => "Local attachment operation failed",
            Self::InvalidProfile => "An existing, private, absolute profile directory is required",
            Self::UnsafeEntry => "Attachment cache entry is not a sealed private file or directory",
            Self::InvalidId => "Invalid attachment identifier",
            Self::InvalidLimit => "Invalid byte limit for attachment",
            Self::Empty => "Attachment is empty",
            Self::TooLarge => "Attachment exceeds the byte limit",
            Self::KindMismatch => "Attachment does not match the requested PNG/JPEG type",
            Self::NotFound => "Attachment was not found in this profile",
            Self::Corrupt => "Cached attachment failed integrity verification",
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        if let Self::Io(error) = self {
            Some(error)
        } else {
            None
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<Errno> for Error {
    fn from(errno: Errno) -> Self {
        Self::Io(errno.into())
    }
}

type Result<T> = std::result::Result<T, Error>;

pub struct AttachmentCache {
    dir: OwnedFd,
}

/// Retains the selected profile's directory identity without opening or
/// creating an attachment cache. Owned only by the app/store, never callers.
pub(crate) struct AttachmentProfile(OwnedFd, (u64, u64));

impl AttachmentProfile {
    pub(crate) fn capture(profile: &Path) -> Result<Self> {
        let dir = open_profile(profile)?;
        let stat = fstat(&dir)?;
        Ok(Self(dir, (stat.st_dev, stat.st_ino)))
    }

    pub(crate) fn duplicate(&self) -> Result<Self> {
        Ok(Self(self.0.try_clone()?, self.1))
    }

    pub(crate) fn identity(&self) -> (u64, u64) {
        self.1
    }

    pub(crate) fn still_at(&self, path: &Path) -> Result<bool> {
        let before = fstat(&self.0)?;
        let after = fstat(open_profile(path)?)?;
        Ok(before.st_dev == after.st_dev && before.st_ino == after.st_ino)
    }

    pub(crate) fn open_cache(&self, create: bool) -> Result<AttachmentCache> {
        if create {
            match mkdirat(&self.0, CACHE, Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(error) => return Err(error.into()),
            }
        }
        let dir =
            openat(&self.0, CACHE, DIRECTORY_FLAGS, Mode::empty()).map_err(
                |error| match error {
                    Errno::LOOP | Errno::NOTDIR => Error::UnsafeEntry,
                    Errno::NOENT => Error::NotFound,
                    _ => error.into(),
                },
            )?;
        if !is_private_dir(&dir)? {
            return Err(Error::UnsafeEntry);
        }
        if create {
            fsync(&self.0)?;
        }
        Ok(AttachmentCache { dir })
    }
}

impl AttachmentCache {
    /// Opens this profile's private cache. The existing profile must be
    /// absolute, owner-only, and owned by the process. No symlink components
    /// or parent traversal are allowed. Subsequent I/O is relative to the
    /// opened directory, not to a path that can be redirected afterward.
    pub fn open(profile: &Path) -> Result<Self> {
        AttachmentProfile::capture(profile)?.open_cache(true)
    }

    /// Reads at most limit + 1 bytes, hashes the bounded stream, checks the
    /// requested media envelope, and atomically publishes an immutable object.
    /// On success it is safe to create a separate durable reference to the ID.
    /// An existing same-ID entry is verified, not trusted merely by its name.
    pub fn stage(&self, reader: impl Read, kind: Kind, limit: u64) -> Result<Attachment> {
        if !(1..=MAX_ATTACHMENT_BYTES).contains(&limit) {
            return Err(Error::InvalidLimit);
        }

        let mut partial = Partial::new(&self.dir)?;
        let scanned = stream(reader, limit, &mut partial.file)?;
        let info = scanned.attachment(kind)?;
        fchmod(&partial.file, SEALED)?;
        partial.file.sync_all()?;

        match renameat_with(
            &self.dir,
            &partial.name,
            &self.dir,
            info.id.to_string(),
            RenameFlags::NOREPLACE,
        ) {
            Ok(()) => {
                partial.renamed = true;
            }
            Err(Errno::EXIST) => {
                let existing = self.verify(info.id, kind, io::sink())?;
                if existing.size != info.size {
                    return Err(Error::Corrupt);
                }
            }
            Err(error) => return Err(error.into()),
        }
        // A failed fsync after publication can leave an unreferenced object.
        // Never undo it: another staging operation might already reference it.
        fsync(&self.dir)?;
        Ok(info)
    }

    /// Returns a bounded copy only after the complete bytes, size and type
    /// have been verified against a sealed regular file in this profile.
    /// Neither a filesystem path nor an unverified stream escapes this API.
    pub fn read(&self, id: AttachmentId, kind: Kind) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.verify(id, kind, &mut bytes)?;
        Ok(bytes)
    }

    /// For callers that own a fixed memory budget. The slice is scratch until
    /// success: bytes written before a digest failure must not be published.
    pub(crate) fn read_into_exact(
        &self,
        id: AttachmentId,
        kind: Kind,
        out: &mut [u8],
    ) -> Result<()> {
        let expected = out.len() as u64;
        self.verify_expected(id, kind, Some(expected), out)?;
        Ok(())
    }

    fn verify(&self, id: AttachmentId, kind: Kind, out: impl Write) -> Result<Attachment> {
        self.verify_expected(id, kind, None, out)
    }

    fn verify_expected(
        &self,
        id: AttachmentId,
        kind: Kind,
        expected: Option<u64>,
        out: impl Write,
    ) -> Result<Attachment> {
        let file = openat(
            &self.dir,
            id.to_string(),
            // NONBLOCK prevents a substituted FIFO from blocking before fstat.
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| match error {
            Errno::NOENT => Error::NotFound,
            Errno::LOOP => Error::UnsafeEntry,
            _ => error.into(),
        })?;
        let stat = fstat(&file)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
            || Mode::from_raw_mode(stat.st_mode) != SEALED
            || stat.st_uid != geteuid().as_raw()
            || stat.st_nlink != 1
        {
            return Err(Error::UnsafeEntry);
        }
        let size = u64::try_from(stat.st_size).map_err(|_| Error::Corrupt)?;
        if !(1..=MAX_ATTACHMENT_BYTES).contains(&size) || expected.is_some_and(|n| n != size) {
            return Err(Error::Corrupt);
        }
        let scanned = stream(File::from(file), size, out).map_err(|error| match error {
            Error::Empty | Error::TooLarge => Error::Corrupt,
            other => other,
        })?;
        if scanned.id != id || scanned.size != size {
            return Err(Error::Corrupt);
        }
        scanned.attachment(kind)
    }
}

fn open_profile(path: &Path) -> Result<OwnedFd> {
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(Error::InvalidProfile);
    }
    let mut dir = openat(CWD, "/", DIRECTORY_FLAGS, Mode::empty())?;
    for part in parts {
        let Component::Normal(component) = part else {
            return Err(Error::InvalidProfile);
        };
        dir = openat(&dir, component, DIRECTORY_FLAGS, Mode::empty()).map_err(|error| {
            if matches!(error, Errno::LOOP | Errno::NOTDIR | Errno::NOENT) {
                Error::InvalidProfile
            } else {
                error.into()
            }
        })?;
    }
    if !is_private_dir(&dir)? {
        return Err(Error::InvalidProfile);
    }
    Ok(dir)
}

fn is_private_dir(dir: &OwnedFd) -> Result<bool> {
    let stat = fstat(dir)?;
    Ok(FileType::from_raw_mode(stat.st_mode) == FileType::Directory
        && Mode::from_raw_mode(stat.st_mode) == Mode::RWXU
        && stat.st_uid == geteuid().as_raw())
}

struct Partial<'a> {
    dir: &'a OwnedFd,
    file: File,
    name: String,
    renamed: bool,
}

impl<'a> Partial<'a> {
    fn new(dir: &'a OwnedFd) -> Result<Self> {
        for _ in 0..128 {
            let next = NEXT_PARTIAL.fetch_add(1, Ordering::Relaxed);
            let name = format!(".partial-{}-{next:016x}", std::process::id());
            match openat(
                dir,
                &name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            ) {
                Ok(fd) => {
                    return Ok(Self {
                        dir,
                        file: File::from(fd),
                        name,
                        renamed: false,
                    });
                }
                Err(Errno::EXIST) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "No local staging name was available",
        )
        .into())
    }
}

impl Drop for Partial<'_> {
    fn drop(&mut self) {
        if !self.renamed {
            let _ = unlinkat(self.dir, &self.name, AtFlags::empty());
        }
    }
}

struct Scanned {
    id: AttachmentId,
    size: u64,
    envelope: Envelope,
}

impl Scanned {
    fn attachment(self, kind: Kind) -> Result<Attachment> {
        if !self.envelope.recognizes(kind, self.size) {
            return Err(Error::KindMismatch);
        }
        Ok(Attachment {
            id: self.id,
            kind,
            size: self.size,
        })
    }
}

fn stream(mut reader: impl Read, limit: u64, mut out: impl Write) -> Result<Scanned> {
    let mut hasher = Sha256::new();
    let mut buffer = [0; 16 * 1024];
    let mut envelope = Envelope {
        prefix: [0; 33],
        head: 0,
        tail: [0; 12],
    };
    let mut size = 0_u64;
    loop {
        let cap = (limit - size + 1).min(buffer.len() as u64) as usize;
        let n = match reader.read(&mut buffer[..cap]) {
            Ok(0) => break,
            Ok(n) if n <= cap => n,
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Reader returned invalid length",
                )
                .into());
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        size += n as u64;
        if size > limit {
            return Err(Error::TooLarge);
        }
        let chunk = &buffer[..n];
        hasher.update(chunk);
        envelope.update(chunk);
        out.write_all(chunk)?;
    }
    if size == 0 {
        return Err(Error::Empty);
    }
    Ok(Scanned {
        id: AttachmentId(hasher.finalize().into()),
        size,
        envelope,
    })
}

struct Envelope {
    prefix: [u8; 33],
    head: usize,
    tail: [u8; 12],
}

impl Envelope {
    fn update(&mut self, data: &[u8]) {
        let n = data.len().min(self.prefix.len() - self.head);
        self.prefix[self.head..self.head + n].copy_from_slice(&data[..n]);
        self.head += n;
        let end = self.tail.len();
        if data.len() >= end {
            self.tail.copy_from_slice(&data[data.len() - end..]);
        } else {
            self.tail.copy_within(data.len().., 0);
            self.tail[end - data.len()..].copy_from_slice(data);
        }
    }

    fn recognizes(&self, kind: Kind, size: u64) -> bool {
        match kind {
            Kind::Png => png(&self.prefix, &self.tail, size),
            Kind::Jpeg => jpeg(&self.prefix, &self.tail, size),
        }
    }
}

fn png(head: &[u8; 33], tail: &[u8; 12], size: u64) -> bool {
    // PNG signature, canonical first chunk, at least space for an IDAT and
    // the canonical IEND. Check the critical IHDR CRC, not image decompression.
    if size < 57
        || &head[..16] != b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"
        || tail != b"\x00\x00\x00\x00IEND\xae\x42\x60\x82"
    {
        return false;
    }
    let dimension = |bytes: [u8; 4]| (1..=0x7fff_ffff).contains(&u32::from_be_bytes(bytes));
    let allowed_depth = match head[25] {
        0 => matches!(head[24], 1 | 2 | 4 | 8 | 16),
        3 => matches!(head[24], 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(head[24], 8 | 16),
        _ => false,
    };
    let mut crc = u32::MAX;
    for byte in &head[12..29] {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 1 { 0xedb8_8320 } else { 0 };
        }
    }
    dimension([head[16], head[17], head[18], head[19]])
        && dimension([head[20], head[21], head[22], head[23]])
        && allowed_depth
        && head[26] == 0
        && head[27] == 0
        && head[28] <= 1
        && (!crc).to_be_bytes() == head[29..33]
}

fn jpeg(head: &[u8; 33], tail: &[u8; 12], size: u64) -> bool {
    // A segment-bearing JFIF/Exif or ordinary JPEG prelude and an EOI
    // trailer. A prefix alone does not qualify as a JPEG attachment.
    let marker = head[3];
    let segment_len = u64::from(u16::from_be_bytes([head[4], head[5]]));
    size >= 24
        && head[..3] == [0xff, 0xd8, 0xff]
        && matches!(marker, 0xe0..=0xef | 0xdb | 0xfe)
        && segment_len >= 2
        && 4 + segment_len + 2 < size
        && tail[10..] == [0xff, 0xd9]
}

#[cfg(test)]
#[path = "attachment_tests.rs"]
mod tests;
