//! Resolve the packaged executable locally, only after an explicit Link action.

use rustix::{
    fs::{self, CWD, MemfdFlags, Mode, OFlags, SealFlags},
    io::Errno,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::PathBuf,
};

const NAME: &str = "wasabi-studio-whatsapp-session";
const MAX_BYTES: u64 = 128 * 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::other("matching WhatsApp companion unavailable")
}

pub(super) fn exec_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

pub(super) fn open() -> io::Result<File> {
    let studio = std::env::current_exe()?;
    let parent = studio.parent().ok_or_else(invalid)?;
    let dir = fs::openat(
        CWD,
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let dir = File::from(dir);
    let user = rustix::process::geteuid().as_raw();
    let trusted = |uid| uid == 0 || uid == user;
    let package = dir.metadata()?;
    if !trusted(package.uid()) || package.mode() & 0o022 != 0 {
        return Err(invalid());
    }
    let pinned = File::from(fs::openat(
        &dir,
        NAME,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let info = pinned.metadata()?;
    if !info.is_file()
        || !trusted(info.uid())
        || info.mode() & 0o7022 != 0
        || info.mode() & 0o111 == 0
        || info.nlink() != 1
        || !(64..=MAX_BYTES).contains(&info.len())
    {
        return Err(invalid());
    }

    if let Some(expected) = option_env!("WASABI_STUDIO_COMPANION_SHA256") {
        // Bundles embed the exact image digest built by the isolated worker
        // workspace. Copy only the held inode, seal it and execute that image,
        // not the sibling name a concurrent package update might replace.
        let source = File::open(exec_path(&pinned))?;
        let reopened = source.metadata()?;
        if !reopened.is_file() || reopened.dev() != info.dev() || reopened.ino() != info.ino() {
            return Err(invalid());
        }
        seal(source, info.len(), expected)
    } else {
        // Source builds without a package can use an explicitly co-built
        // sibling. The private pipe versions still have to match.
        Ok(pinned)
    }
}

fn seal(mut source: File, length: u64, expected: &str) -> io::Result<File> {
    let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
    let image = match fs::memfd_create(NAME, flags | MemfdFlags::EXEC) {
        Err(Errno::INVAL) => fs::memfd_create(NAME, flags),
        result => result,
    }?;
    let mut image = File::from(image);
    let mut magic = [0; 4];
    source.read_exact(&mut magic)?;
    if &magic != b"\x7fELF" {
        return Err(invalid());
    }
    image.write_all(&magic)?;
    let mut hash = Sha256::new();
    hash.update(magic);
    let mut block = [0; 32_768];
    let mut read = magic.len() as u64;
    loop {
        let n = source.read(&mut block)?;
        if n == 0 {
            break;
        }
        read += n as u64;
        if read > length {
            return Err(invalid());
        }
        hash.update(&block[..n]);
        image.write_all(&block[..n])?;
    }
    if read != length || format!("{:x}", hash.finalize()) != expected {
        return Err(invalid());
    }
    fs::fchmod(&image, Mode::RUSR | Mode::XUSR)?;
    fs::fcntl_add_seals(
        &image,
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL,
    )?;
    Ok(image)
}
