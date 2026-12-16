//! Ownership of one protocol store under a genuine Studio Workspace.
//! The lock coordinates Wasabi processes. An active same-UID process with
//! authority to modify private files is not an isolation boundary.
use super::wire::{Binding, LinkMode, Scope};
use rustix::fs::{self, FileType, FlockOperation, Mode, OFlags, RenameFlags, ResolveFlags, Stat};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, OwnedFd},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const DIRECTORY: &str = "whatsapp-protocol-v1";
pub(crate) const STAGING: &str = ".whatsapp-protocol-v1-init";
const MARKER: &str = ".studio-owner";
const UNLINKED: &str = ".studio-unlink-receipt";
const UNLINK_PENDING: &str = ".studio-unlink-pending";
const UNLINK_STAGE: &str = ".studio-unlink-confirming";
const REMOVAL: &str = ".studio-removal-receipt";
const REMOVAL_STAGE: &str = ".studio-removal-recording";
const REMOVAL_MAGIC: &[u8] = b"wasabi-studio-observed-device-removal/1\n";
const REMOVAL_LEN: usize = REMOVAL_MAGIC.len() + Binding::LEN + 32 + 8;
const INTENT_MAGIC: &[u8] = b"wasabi-studio-unlink-intent/1\n";
const INTENT_LEN: usize = INTENT_MAGIC.len() + Binding::LEN + 32 + 8;
const UNLINK_MAGIC: &[u8] = b"wasabi-studio-authenticated-unlink/1\n";
const UNLINK_LEN: usize = UNLINK_MAGIC.len() + Binding::LEN + 32 + 8;
const RETIRED_PREFIX: &str = "whatsapp-protocol-retired-v1-";
const MAGIC: &[u8] = b"wasabi-studio-protocol-store/1\n";
const DB: &str = "protocol.sqlite3";
const LEAVE_FENCES: &str = "group-leave-intents-v1";
const CREATE_FENCES: &str = "group-create-intents-v1";
const REMOVE_FENCES: &str = "group-remove-intents-v1";
const REMOVE_MAGIC: &[u8] = b"wasabi-review-group-remove/1\n";
const ADD_FENCES: &str = "group-add-intents-v1";
const ADD_MAGIC: &[u8] = b"wasabi-review-group-add/1\n";
const ROLE_FENCES: &std::ffi::CStr = c"group-role-pending-v1";
const ROLE_MAGIC: &[u8] = b"wasabi-group-member-role-pending/1\n";
const POSTING_FENCES: &std::ffi::CStr = c"group-posting-pending-v1";
const POSTING_MAGIC: &[u8] = b"wasabi-group-posting-pending/1\n";
const GROUP_EDITING_FENCES: &std::ffi::CStr = c"group-editing-pending-v1";
const GROUP_EDITING_MAGIC: &[u8] = b"wasabi-group-editing-pending/1\n";
const GROUP_MEMBER_ADD_MODE_FENCES: &std::ffi::CStr = c"group-member-add-mode-pending-v1";
const GROUP_MEMBER_ADD_MODE_MAGIC: &[u8] = b"wasabi-group-member-add-mode-pending/1\n";
const GROUP_NAME_FENCES: &std::ffi::CStr = c"group-name-pending-v1";
const GROUP_NAME_MAGIC: &[u8] = b"wasabi-group-name-pending/1\n";
const GROUP_OWN_STAR_FENCES: &std::ffi::CStr = c"group-own-star-pending-v1";
const GROUP_OWN_STAR_MAGIC: &[u8] = b"wasabi-group-own-star-pending/1\n";
const GROUP_REACTION_FENCES: &str = "group-reaction-pending-v1";
const GROUP_REACTION_MAGIC: &[u8] = b"wasabi-group-reaction-pending/1\n";
const OWN_DIRECT_REACTION_FENCES: &std::ffi::CStr = c"direct-reaction-remove-pending-v1";
const OWN_DIRECT_REACTION_MAGIC: &[u8] = b"wasabi-direct-reaction-remove-pending/1\n";
const MESSAGE_PIN_FENCES: &str = "message-pin-pending-v1";
const MESSAGE_PIN_MAGIC: &[u8] = b"wasabi-message-pin-pending/1\n";
const PRIVATE_REMOVAL_FENCES: &std::ffi::CStr = c"direct-delete-for-me-pending-v1";
const PRIVATE_REMOVAL_MAGIC: &[u8] = b"wasabi-direct-delete-for-me-pending/1\n";
const CONTACT_BLOCK_FENCES: &std::ffi::CStr = c"contact-block-pending-v1";
const CONTACT_BLOCK_MAGIC: &[u8] = b"wasabi-contact-block-pending/1\n";
const READ_PRIVACY_FENCES: &std::ffi::CStr = c"own-read-receipt-privacy-pending-v1";
const READ_PRIVACY_MAGIC: &[u8] = b"wasabi-own-read-receipt-privacy-pending/1\n";
const OWN_ABOUT_FENCES: &std::ffi::CStr = c"own-about-pending-v1";
const OWN_ABOUT_MAGIC: &[u8] = b"wasabi-own-about-pending/1\n";
const DISPLAY_NAME_FENCES: &std::ffi::CStr = c"own-display-name-pending-v1";
const DISPLAY_NAME_MAGIC: &[u8] = b"wasabi-own-display-name-pending/1\n";
const DIRECT_CONTACT_FENCES: &std::ffi::CStr = c"direct-contact-card-send-pending-v1";
const DIRECT_CONTACT_MAGIC: &[u8] = b"wasabi-direct-contact-card-send-pending/1\n";
const STATIC_LOCATION_FENCES: &std::ffi::CStr = c"direct-location-send-pending-v1";
const STATIC_LOCATION_MAGIC: &[u8] = b"wasabi-direct-location-send-pending/1\n";
const GROUP_LOCATION_FENCES: &std::ffi::CStr = c"group-location-send-pending-v1";
const GROUP_LOCATION_MAGIC: &[u8] = b"wasabi-group-location-send-pending/1\n";
const OWN_FORWARD_FENCES: &std::ffi::CStr = c"own-text-forward-pending-v1";
const OWN_FORWARD_MAGIC: &[u8] = b"wasabi-own-text-forward-pending/1\n";
const DIRECT_POLL_FENCES: &std::ffi::CStr = c"direct-poll-send-pending-v1";
const GROUP_POLL_FENCES: &std::ffi::CStr = c"group-poll-send-pending-v1";
const GROUP_POLL_SEND_MAGIC: &[u8] = b"wasabi-group-poll-send-pending/1\n";
const GROUP_POLL_VOTE_FENCES: &std::ffi::CStr = c"group-poll-vote-pending-v1";
const GROUP_POLL_VOTE_MAGIC: &[u8] = b"wasabi-group-poll-vote-pending/1\n";
const DIRECT_POLL_SEND_MAGIC: &[u8] = b"wasabi-direct-poll-send-pending/1\n";
const CREATE_MAGIC: &[u8] = b"wasabi-review-group-create/1\n";
const LEAVE_MAGIC: &[u8] = b"wasabi-review-group-leave/1\n";
const MAX_GROUP_ACTION_FENCES: usize = 256;
const KEY: &str = ".studio-text-key";
const SIDECARS: &[&[u8]] = &[
    b"protocol.sqlite3-wal",
    b"protocol.sqlite3-shm",
    b"protocol.sqlite3-journal",
];
const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);
const FILE_NEW: OFlags = OFlags::WRONLY
    .union(OFlags::CREATE)
    .union(OFlags::EXCL)
    .union(OFlags::CLOEXEC);
const RESOLVE: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_MAGICLINKS)
    .union(ResolveFlags::NO_XDEV);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity([u8; 16]);

impl Identity {
    fn from(stat: &Stat) -> Self {
        let mut out = [0; 16];
        out[..8].copy_from_slice(&stat.st_dev.to_be_bytes());
        out[8..].copy_from_slice(&stat.st_ino.to_be_bytes());
        Self(out)
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unverified Studio protocol store",
    )
}

fn private_dir(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::Directory
        && stat.st_uid == rustix::process::geteuid().as_raw()
        && stat.st_mode & 0o7777 == 0o700
}

fn private_file(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_uid == rustix::process::geteuid().as_raw()
        && stat.st_mode & 0o7777 == 0o600
        && stat.st_nlink == 1
}

fn child(dir: impl AsFd, name: &std::ffi::CStr, flags: OFlags, mode: Mode) -> io::Result<OwnedFd> {
    Ok(fs::openat2(dir, name, flags, mode, RESOLVE)?)
}

fn directory(fd: impl AsFd) -> io::Result<Identity> {
    let stat = fs::fstat(fd)?;
    if !private_dir(&stat) {
        return Err(invalid());
    }
    Ok(Identity::from(&stat))
}

fn checked_file(fd: impl AsFd) -> io::Result<Stat> {
    let stat = fs::fstat(fd)?;
    if !private_file(&stat) {
        return Err(invalid());
    }
    Ok(stat)
}

fn binding(workspace: Identity, protocol: Identity, database: Identity) -> Binding {
    let mut bytes = Binding::default();
    bytes.0[..16].copy_from_slice(&workspace.0);
    bytes.0[16..32].copy_from_slice(&protocol.0);
    bytes.0[32..].copy_from_slice(&database.0);
    bytes
}

fn verify(dir: &OwnedFd, workspace: Identity) -> io::Result<Binding> {
    let protocol = directory(dir)?;
    let mut entries = fs::Dir::read_from(dir)?;
    let mut db = None;
    let mut marker = None;
    while let Some(entry) = entries.read() {
        let entry = entry?;
        let name = entry.file_name();
        let bytes = name.to_bytes();
        if matches!(bytes, b"." | b"..") {
            continue;
        }
        if [
            LEAVE_FENCES.as_bytes(),
            CREATE_FENCES.as_bytes(),
            REMOVE_FENCES.as_bytes(),
            ADD_FENCES.as_bytes(),
            ROLE_FENCES.to_bytes(),
            POSTING_FENCES.to_bytes(),
            GROUP_EDITING_FENCES.to_bytes(),
            GROUP_MEMBER_ADD_MODE_FENCES.to_bytes(),
            GROUP_NAME_FENCES.to_bytes(),
            GROUP_OWN_STAR_FENCES.to_bytes(),
            GROUP_REACTION_FENCES.as_bytes(),
            OWN_DIRECT_REACTION_FENCES.to_bytes(),
            MESSAGE_PIN_FENCES.as_bytes(),
            PRIVATE_REMOVAL_FENCES.to_bytes(),
            CONTACT_BLOCK_FENCES.to_bytes(),
            OWN_ABOUT_FENCES.to_bytes(),
            DISPLAY_NAME_FENCES.to_bytes(),
            READ_PRIVACY_FENCES.to_bytes(),
            DIRECT_POLL_FENCES.to_bytes(),
            GROUP_POLL_FENCES.to_bytes(),
            GROUP_POLL_VOTE_FENCES.to_bytes(),
            STATIC_LOCATION_FENCES.to_bytes(),
            GROUP_LOCATION_FENCES.to_bytes(),
            OWN_FORWARD_FENCES.to_bytes(),
            DIRECT_CONTACT_FENCES.to_bytes(),
        ]
        .contains(&bytes)
        {
            directory(child(dir, name, DIRECTORY_FLAGS, Mode::empty())?)?;
            continue;
        }
        if bytes != DB.as_bytes()
            && bytes != MARKER.as_bytes()
            && bytes != KEY.as_bytes()
            && bytes != UNLINKED.as_bytes()
            && bytes != UNLINK_PENDING.as_bytes()
            && bytes != UNLINK_STAGE.as_bytes()
            && bytes != REMOVAL.as_bytes()
            && bytes != REMOVAL_STAGE.as_bytes()
            && !SIDECARS.contains(&bytes)
        {
            return Err(invalid());
        }
        let meta = child(dir, name, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?;
        let stat = checked_file(&meta)?;
        if bytes == DB.as_bytes() {
            db = Some(Identity::from(&stat));
        } else if (bytes == KEY.as_bytes() && stat.st_size != 32)
            || (bytes == UNLINKED.as_bytes() && stat.st_size != UNLINK_LEN as i64)
            || (bytes == UNLINK_PENDING.as_bytes()
                && !(0..=INTENT_LEN as i64).contains(&stat.st_size))
            || (bytes == UNLINK_STAGE.as_bytes()
                && !(0..=UNLINK_LEN as i64).contains(&stat.st_size))
            || (bytes == REMOVAL.as_bytes() && stat.st_size != REMOVAL_LEN as i64)
            || (bytes == REMOVAL_STAGE.as_bytes()
                && !(0..=REMOVAL_LEN as i64).contains(&stat.st_size))
        {
            return Err(invalid());
        } else if bytes == MARKER.as_bytes() {
            if stat.st_size != (MAGIC.len() + Binding::LEN) as i64 {
                return Err(invalid());
            }
            marker = Some(Identity::from(&stat));
        }
    }
    let expected = binding(workspace, protocol, db.ok_or_else(invalid)?);
    let opened = child(
        dir,
        c".studio-owner",
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    if Identity::from(&checked_file(&opened)?) != marker.ok_or_else(invalid)? {
        return Err(invalid());
    }
    let mut actual = [0u8; MAGIC.len() + Binding::LEN + 1];
    let len = MAGIC.len() + Binding::LEN;
    let mut file = File::from(opened);
    file.read_exact(&mut actual[..len])?;
    if file.read(&mut actual[len..])? != 0
        || &actual[..MAGIC.len()] != MAGIC
        || actual[MAGIC.len()..len] != expected.0
    {
        return Err(invalid());
    }
    Ok(expected)
}

/// Only a completed, held marker can authorize any retirement. The opaque
/// device commitment never contains an address or credentials.
#[derive(Clone, Copy, PartialEq, Eq)]
struct HeldRetirement {
    binding: Binding,
    device: Scope,
    at_ms: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfirmedUnlink(HeldRetirement);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ObservedRemoval(HeldRetirement);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Retirement {
    Unlinked(ConfirmedUnlink),
    Removed(ObservedRemoval),
}

fn retirement_entry_exists(dir: &OwnedFd, leaf: &std::ffi::CStr) -> io::Result<bool> {
    match child(dir, leaf, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()) {
        Ok(file) => {
            checked_file(&file)?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn blocked_unlink(dir: &OwnedFd) -> io::Result<bool> {
    Ok(retirement_entry_exists(dir, c".studio-unlink-pending")?
        || retirement_entry_exists(dir, c".studio-unlink-receipt")?
        || retirement_entry_exists(dir, c".studio-unlink-confirming")?)
}

fn blocked_removal(dir: &OwnedFd) -> io::Result<bool> {
    Ok(retirement_entry_exists(dir, c".studio-removal-receipt")?
        || retirement_entry_exists(dir, c".studio-removal-recording")?)
}

fn blocked_reuse(dir: &OwnedFd) -> io::Result<bool> {
    Ok(blocked_unlink(dir)? || blocked_removal(dir)?)
}

fn read_end_record<const LEN: usize>(
    dir: &OwnedFd,
    binding: Binding,
    leaf: &std::ffi::CStr,
    magic: &[u8],
) -> io::Result<Option<HeldRetirement>> {
    let marker = match child(dir, leaf, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let pinned = checked_file(&marker)?;
    let ready = child(
        dir,
        leaf,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let received = checked_file(&ready)?;
    if pinned.st_size != LEN as i64
        || received.st_size != pinned.st_size
        || Identity::from(&received) != Identity::from(&pinned)
    {
        return Err(invalid());
    }
    let mut file = File::from(ready);
    let mut bytes = [0; LEN];
    file.read_exact(&mut bytes)?;
    let mut payload = bytes
        .strip_prefix(magic)
        .and_then(|rest| rest.strip_prefix(binding.0.as_slice()))
        .ok_or_else(invalid)?;
    let mut device = [0; 32];
    payload.read_exact(&mut device)?;
    let mut time = [0; 8];
    payload.read_exact(&mut time)?;
    let at_ms = i64::from_be_bytes(time);
    if device == [0; 32] || at_ms <= 0 || !payload.is_empty() || file.read(&mut [0])? != 0 {
        return Err(invalid());
    }
    Ok(Some(HeldRetirement {
        binding,
        device,
        at_ms,
    }))
}

fn read_unlink(dir: &OwnedFd, binding: Binding) -> io::Result<Option<ConfirmedUnlink>> {
    let Some(confirmed) =
        read_end_record::<UNLINK_LEN>(dir, binding, c".studio-unlink-receipt", UNLINK_MAGIC)?
    else {
        return Ok(None);
    };
    let pending =
        read_end_record::<INTENT_LEN>(dir, binding, c".studio-unlink-pending", INTENT_MAGIC)?
            .ok_or_else(invalid)?;
    if pending.device != confirmed.device {
        return Err(invalid());
    }
    Ok(Some(ConfirmedUnlink(confirmed)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkStoreState {
    Ready,
    UnlinkPending,
    Unlinked(ConfirmedUnlink),
    RemovalPending,
    Removed(ObservedRemoval),
}

impl LinkStoreState {
    fn from_held(dir: &OwnedFd, binding: Binding) -> io::Result<Self> {
        if blocked_removal(dir)? {
            // Different evidence flows must not bless each other's uncertain
            // output or allow a marker from another slot to be substituted.
            if blocked_unlink(dir)? {
                return Err(invalid());
            }
            let removed = read_end_record::<REMOVAL_LEN>(
                dir,
                binding,
                c".studio-removal-receipt",
                REMOVAL_MAGIC,
            )?;
            if removed.is_some() && retirement_entry_exists(dir, c".studio-removal-recording")? {
                return Err(invalid());
            }
            return Ok(match removed {
                Some(marker) => Self::Removed(ObservedRemoval(marker)),
                None => Self::RemovalPending,
            });
        }
        if let Some(confirmed) = read_unlink(dir, binding)? {
            Ok(Self::Unlinked(confirmed))
        } else if blocked_unlink(dir)? {
            Ok(Self::UnlinkPending)
        } else {
            Ok(Self::Ready)
        }
    }

    pub(crate) fn retirement(self) -> Option<Retirement> {
        match self {
            Self::Unlinked(record) => Some(Retirement::Unlinked(record)),
            Self::Removed(record) => Some(Retirement::Removed(record)),
            _ => None,
        }
    }
}

#[allow(
    dead_code,
    reason = "only Studio recognizes held archived protocol store entries"
)]
pub(crate) fn retired_leaf(name: &[u8]) -> bool {
    name.strip_prefix(RETIRED_PREFIX.as_bytes())
        .is_some_and(|hex| {
            hex.len() == 64
                && hex
                    .iter()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
        })
}

impl Retirement {
    fn held(self) -> HeldRetirement {
        match self {
            Self::Unlinked(record) => record.0,
            Self::Removed(record) => record.0,
        }
    }

    #[allow(dead_code, reason = "only Studio displays the local record time")]
    pub(crate) fn recorded_ms(self) -> i64 {
        self.held().at_ms
    }

    fn retired_name(self) -> String {
        use std::fmt::Write as _;
        let mut name = String::from(RETIRED_PREFIX);
        for byte in self.held().device {
            let _ = write!(&mut name, "{byte:02x}");
        }
        name
    }
}

pub(crate) struct WorkspaceRoot {
    directory: OwnedFd,
    identity: Identity,
}

pub(crate) struct Grant {
    pub(crate) directory: OwnedFd,
    pub(crate) binding: Binding,
}

impl WorkspaceRoot {
    #[allow(dead_code, reason = "the Studio side alone can mint a Workspace root")]
    pub(crate) fn from_verified(directory_fd: OwnedFd) -> io::Result<Self> {
        let identity = directory(&directory_fd)?;
        Ok(Self {
            directory: directory_fd,
            identity,
        })
    }

    fn named(&self) -> io::Result<OwnedFd> {
        child(
            &self.directory,
            c"whatsapp-protocol-v1",
            DIRECTORY_FLAGS,
            Mode::empty(),
        )
    }

    #[allow(
        dead_code,
        reason = "the Studio side alone presents the reconnect action"
    )]
    pub(crate) fn has_store(&self) -> bool {
        self.named()
            .and_then(|fd| verify(&fd, self.identity))
            .is_ok()
    }

    #[allow(dead_code, reason = "only Studio offers explicit fresh-store review")]
    pub(crate) fn link_state(&self) -> io::Result<LinkStoreState> {
        if directory(&self.directory)? != self.identity {
            return Err(invalid());
        }
        let dir = match self.named() {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(LinkStoreState::Ready);
            }
            Err(error) => return Err(error),
        };
        LinkStoreState::from_held(&dir, verify(&dir, self.identity)?)
    }

    #[allow(
        dead_code,
        reason = "only Studio may archive a retired store after explicit review"
    )]
    pub(crate) fn archive_retired(&self, expected: Retirement) -> io::Result<()> {
        if directory(&self.directory)? != self.identity {
            return Err(invalid());
        }
        // Never overwrite or repurpose interrupted new-store staging.
        match child(
            &self.directory,
            c".whatsapp-protocol-v1-init",
            DIRECTORY_FLAGS,
            Mode::empty(),
        ) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(invalid()),
        }
        let old = self.named()?;
        fs::flock(&old, FlockOperation::NonBlockingLockExclusive)?;
        let bound = verify(&old, self.identity)?;
        if bound != expected.held().binding
            || LinkStoreState::from_held(&old, bound)?.retirement() != Some(expected)
            || directory(self.named()?)? != directory(&old)?
        {
            return Err(invalid());
        }
        // Preserve the original inode and all its files. A no-clobber rename
        // on the held parent only retires the active name. This doesn't touch
        // the Workspace message database or start or create a new link.
        fs::fsync(&old)?;
        let retired = expected.retired_name();
        fs::renameat_with(
            &self.directory,
            DIRECTORY,
            &self.directory,
            retired.as_str(),
            RenameFlags::NOREPLACE,
        )?;
        let saved = child(
            &self.directory,
            std::ffi::CString::new(retired)
                .map_err(|_| invalid())?
                .as_c_str(),
            DIRECTORY_FLAGS,
            Mode::empty(),
        )?;
        if directory(&saved)? != directory(&old)?
            || verify(&saved, self.identity)? != bound
            || LinkStoreState::from_held(&saved, bound)?.retirement() != Some(expected)
        {
            return Err(invalid());
        }
        fs::fsync(&self.directory)?;
        Ok(())
    }

    #[allow(
        dead_code,
        reason = "the Studio side checks the held Workspace before starting a worker"
    )]
    pub(crate) fn acquire(&self, mode: LinkMode) -> io::Result<Grant> {
        if directory(&self.directory)? != self.identity {
            return Err(invalid());
        }
        let dir = match self.named() {
            Ok(found) => found,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound && mode != LinkMode::Reconnect =>
            {
                self.create()?;
                self.named()?
            }
            Err(error) => return Err(error),
        };
        fs::flock(&dir, FlockOperation::NonBlockingLockExclusive)?;
        let binding = verify(&dir, self.identity)?;
        if blocked_reuse(&dir)? || directory(self.named()?)? != directory(&dir)? {
            return Err(invalid());
        }
        Ok(Grant {
            directory: dir,
            binding,
        })
    }

    fn create(&self) -> io::Result<()> {
        // The Workspace already holds its directory lock. Do not adopt an
        // orphaned staging directory or replace another attempt's final entry.
        fs::mkdirat(
            &self.directory,
            STAGING,
            Mode::RUSR | Mode::WUSR | Mode::XUSR,
        )?;
        let dir = child(
            &self.directory,
            c".whatsapp-protocol-v1-init",
            DIRECTORY_FLAGS,
            Mode::empty(),
        )?;
        let protocol = directory(&dir)?;
        let db = child(&dir, c"protocol.sqlite3", FILE_NEW, Mode::RUSR | Mode::WUSR)?;
        let database = Identity::from(&checked_file(&db)?);
        fs::fsync(&db)?;
        let owner = child(&dir, c".studio-owner", FILE_NEW, Mode::RUSR | Mode::WUSR)?;
        checked_file(&owner)?;
        let mut owner = File::from(owner);
        owner.write_all(MAGIC)?;
        owner.write_all(&binding(self.identity, protocol, database).0)?;
        owner.sync_all()?;
        verify(&dir, self.identity)?;
        fs::fsync(&dir)?;
        if directory(child(
            &self.directory,
            c".whatsapp-protocol-v1-init",
            DIRECTORY_FLAGS,
            Mode::empty(),
        )?)? != protocol
        {
            return Err(invalid());
        }
        fs::renameat_with(
            &self.directory,
            STAGING,
            &self.directory,
            DIRECTORY,
            RenameFlags::NOREPLACE,
        )?;
        fs::fsync(&self.directory)?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code, reason = "only the worker chooses message action fences")]
pub(crate) enum MessageFenceKind {
    GroupReaction,
    OwnDirectReactionRemoval,
    DirectStaticLocation,
    GroupStaticLocation,
    OwnTextForward,
    DirectContactShare,
    GroupPoll,
    GroupPollVote,
    MessagePin,
    DeleteForMe,
}

impl MessageFenceKind {
    fn directory(self) -> &'static std::ffi::CStr {
        match self {
            Self::GroupReaction => c"group-reaction-pending-v1",
            Self::OwnDirectReactionRemoval => OWN_DIRECT_REACTION_FENCES,
            Self::DirectStaticLocation => STATIC_LOCATION_FENCES,
            Self::GroupStaticLocation => GROUP_LOCATION_FENCES,
            Self::OwnTextForward => OWN_FORWARD_FENCES,
            Self::DirectContactShare => DIRECT_CONTACT_FENCES,
            Self::GroupPoll => GROUP_POLL_FENCES,
            Self::GroupPollVote => GROUP_POLL_VOTE_FENCES,
            Self::MessagePin => c"message-pin-pending-v1",
            Self::DeleteForMe => PRIVATE_REMOVAL_FENCES,
        }
    }
    fn magic(self) -> &'static [u8] {
        match self {
            Self::GroupReaction => GROUP_REACTION_MAGIC,
            Self::OwnDirectReactionRemoval => OWN_DIRECT_REACTION_MAGIC,
            Self::DirectStaticLocation => STATIC_LOCATION_MAGIC,
            Self::GroupStaticLocation => GROUP_LOCATION_MAGIC,
            Self::OwnTextForward => OWN_FORWARD_MAGIC,
            Self::DirectContactShare => DIRECT_CONTACT_MAGIC,
            Self::GroupPoll => GROUP_POLL_SEND_MAGIC,
            Self::GroupPollVote => GROUP_POLL_VOTE_MAGIC,
            Self::MessagePin => MESSAGE_PIN_MAGIC,
            Self::DeleteForMe => PRIVATE_REMOVAL_MAGIC,
        }
    }
    fn valid(self, tag: u8) -> bool {
        match self {
            Self::GroupReaction => tag <= 7,
            Self::MessagePin => (8..=11).contains(&tag),
            Self::DeleteForMe
            | Self::OwnDirectReactionRemoval
            | Self::DirectStaticLocation
            | Self::GroupStaticLocation
            | Self::OwnTextForward
            | Self::DirectContactShare
            | Self::GroupPoll
            | Self::GroupPollVote => tag == 0,
        }
    }
}

// No Drop cleanup: a lost worker/response keeps this exact intent fenced.
pub(crate) struct GroupActionFence {
    directory: OwnedFd,
    leaf: std::ffi::CString,
    file: File,
}

impl GroupActionFence {
    #[allow(dead_code, reason = "only the worker sees a typed send result")]
    pub(crate) fn release(self) -> io::Result<()> {
        let named = child(
            &self.directory,
            &self.leaf,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        if Identity::from(&checked_file(&named)?) != Identity::from(&checked_file(&self.file)?) {
            return Err(invalid());
        }
        fs::unlinkat(&self.directory, self.leaf.as_c_str(), fs::AtFlags::empty())?;
        fs::fsync(&self.directory)?;
        Ok(())
    }
}

pub(crate) struct WorkerStore {
    directory: OwnedFd,
    binding: Binding,
}

impl WorkerStore {
    /// Stderr is deliberately an inherited directory capability, not a logging
    /// stream. Duplicate the same file description so its flock remains held.
    #[allow(
        dead_code,
        reason = "only the isolated worker receives a directory capability"
    )]
    pub(crate) fn receive(authority: impl AsFd, binding: Binding) -> io::Result<Self> {
        let directory = authority.as_fd().try_clone_to_owned()?;
        fs::flock(&directory, FlockOperation::NonBlockingLockExclusive)?;
        let out = Self { directory, binding };
        out.verify()?;
        if blocked_reuse(&out.directory)? {
            return Err(invalid());
        }
        Ok(out)
    }

    fn write_end_record(
        &self,
        leaf: &std::ffi::CStr,
        magic: &[u8],
        device: Scope,
    ) -> io::Result<()> {
        let at_ms = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| invalid())?
                .as_millis(),
        )
        .map_err(|_| invalid())?;
        if device == [0; 32] || at_ms <= 0 {
            return Err(invalid());
        }
        let file = child(&self.directory, leaf, FILE_NEW, Mode::RUSR | Mode::WUSR)?;
        checked_file(&file)?;
        let mut file = File::from(file);
        file.write_all(magic)?;
        file.write_all(&self.binding.0)?;
        file.write_all(&device)?;
        file.write_all(&at_ms.to_be_bytes())?;
        file.sync_all()
    }

    /// Written and fsynced before allowing the SDK call to start. Neither
    /// an unconfirmed effect nor a cancellation clears this exact-slot fence.
    #[allow(dead_code, reason = "only the worker can admit the verified unlink")]
    pub(crate) fn fence_unlink(&self, device: Scope) -> io::Result<()> {
        self.verify_cwd()?;
        if blocked_reuse(&self.directory)? {
            return Err(invalid());
        }
        self.write_end_record(c".studio-unlink-pending", INTENT_MAGIC, device)?;
        fs::fsync(&self.directory)?;
        Ok(())
    }

    /// Only called on the typed server-confirmed removal branch. Partial
    /// writes are never a permission to rotate. No store files are removed.
    #[allow(
        dead_code,
        reason = "the worker alone receives the actual unlink outcome"
    )]
    pub(crate) fn record_confirmed_unlink(&self, device: Scope) -> io::Result<()> {
        self.verify_cwd()?;
        let pending = read_end_record::<INTENT_LEN>(
            &self.directory,
            self.binding,
            c".studio-unlink-pending",
            INTENT_MAGIC,
        )?
        .ok_or_else(invalid)?;
        if device != pending.device
            || blocked_removal(&self.directory)?
            || read_unlink(&self.directory, self.binding)?.is_some()
        {
            return Err(invalid());
        }
        self.write_end_record(c".studio-unlink-confirming", UNLINK_MAGIC, device)?;
        fs::renameat_with(
            &self.directory,
            UNLINK_STAGE,
            &self.directory,
            UNLINKED,
            RenameFlags::NOREPLACE,
        )?;
        fs::fsync(&self.directory)?;
        Ok(())
    }

    /// Record only an exact passive result for this still-held slot. This is
    /// not a Wasabi unlink request, a rename, or authorization to start over.
    /// A partial stage is a reuse veto, not a completed retirement proof.
    #[allow(
        dead_code,
        reason = "only the linked worker can attest a remote removal"
    )]
    pub(crate) fn record_observed_removal(&self, device: Scope) -> io::Result<()> {
        self.verify_cwd()?;
        if blocked_reuse(&self.directory)? {
            return Err(invalid());
        }
        self.write_end_record(c".studio-removal-recording", REMOVAL_MAGIC, device)?;
        fs::fsync(&self.directory)?;
        self.verify_cwd()?;
        let staged = read_end_record::<REMOVAL_LEN>(
            &self.directory,
            self.binding,
            c".studio-removal-recording",
            REMOVAL_MAGIC,
        )?
        .ok_or_else(invalid)?;
        if staged.device != device || blocked_unlink(&self.directory)? {
            return Err(invalid());
        }
        fs::renameat_with(
            &self.directory,
            REMOVAL_STAGE,
            &self.directory,
            REMOVAL,
            RenameFlags::NOREPLACE,
        )?;
        fs::fsync(&self.directory)?;
        Ok(())
    }

    /// Duplicate the inherited, locked protocol-store capability, without
    /// touching files until a user opens group info or confirms Leave.
    #[allow(dead_code, reason = "only the linked worker can reserve a group leave")]
    pub(crate) fn share_group_action(&self) -> io::Result<Self> {
        Ok(Self {
            directory: self.directory.as_fd().try_clone_to_owned()?,
            binding: self.binding,
        })
    }

    fn group_action_directory(&self, leaf: &std::ffi::CStr) -> io::Result<OwnedFd> {
        let dir = child(&self.directory, leaf, DIRECTORY_FLAGS, Mode::empty())?;
        directory(&dir)?;
        Ok(dir)
    }

    fn group_action_leaf(peer: Scope) -> io::Result<std::ffi::CString> {
        use std::fmt::Write as _;
        if peer == [0; 32] {
            return Err(invalid());
        }
        let mut name = String::with_capacity(64);
        for byte in peer {
            let _ = write!(&mut name, "{byte:02x}");
        }
        std::ffi::CString::new(name).map_err(|_| invalid())
    }

    #[allow(
        dead_code,
        reason = "only the worker consults its one-shot group leave fences"
    )]
    pub(crate) fn group_leave_attempted(&self, peer: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(peer)?;
        match self.group_action_directory(c"group-leave-intents-v1") {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// A partial or lost-ack fence blocks reuse across process restarts. No
    /// group data is removed; only a new explicit server command is gated.
    #[allow(
        dead_code,
        reason = "only the worker can create a durable group leave fence"
    )]
    pub(crate) fn reserve_group_leave(
        &self,
        scope: Scope,
        peer: Scope,
        revision: Scope,
    ) -> io::Result<()> {
        if revision == [0; 32] {
            return Err(invalid());
        }
        self.reserve_group_action(
            c"group-leave-intents-v1",
            LEAVE_MAGIC,
            scope,
            peer,
            &revision,
        )
    }

    #[allow(
        dead_code,
        reason = "only the worker may reserve an explicit group creation"
    )]
    pub(crate) fn group_create_attempted(&self, intent: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(intent)?;
        match self.group_action_directory(c"group-create-intents-v1") {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(
        dead_code,
        reason = "only the worker may reserve an explicit group creation"
    )]
    pub(crate) fn reserve_group_create(&self, scope: Scope, intent: Scope) -> io::Result<()> {
        self.reserve_group_action(c"group-create-intents-v1", CREATE_MAGIC, scope, intent, &[])
    }

    #[allow(dead_code, reason = "only the worker consults reviewed removals")]
    pub(crate) fn group_removal_attempted(&self, intent: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(intent)?;
        match self.group_action_directory(c"group-remove-intents-v1") {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(dead_code, reason = "only the worker may reserve a reviewed removal")]
    pub(crate) fn reserve_group_removal(
        &self,
        scope: Scope,
        intent: Scope,
        proof: Scope,
    ) -> io::Result<()> {
        if proof == [0; 32] {
            return Err(invalid());
        }
        self.reserve_group_action(
            c"group-remove-intents-v1",
            REMOVE_MAGIC,
            scope,
            intent,
            &proof,
        )
    }

    #[allow(dead_code, reason = "only the worker consults admitted group adds")]
    pub(crate) fn group_add_attempted(&self, intent: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(intent)?;
        match self.group_action_directory(c"group-add-intents-v1") {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(dead_code, reason = "only the worker may reserve a reviewed group add")]
    pub(crate) fn reserve_group_add(
        &self,
        scope: Scope,
        intent: Scope,
        proof: Scope,
    ) -> io::Result<()> {
        if proof == [0; 32] {
            return Err(invalid());
        }
        self.reserve_group_action(c"group-add-intents-v1", ADD_MAGIC, scope, intent, &proof)
    }

    #[allow(
        dead_code,
        reason = "only the worker checks pending group posting changes"
    )]
    pub(crate) fn group_posting_pending(&self, item: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(POSTING_FENCES) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(dead_code, reason = "only the worker admits a reviewed posting change")]
    pub(crate) fn reserve_group_posting(
        &self,
        scope: Scope,
        item: Scope,
        admins_only: bool,
        revision: Scope,
    ) -> io::Result<GroupActionFence> {
        if revision == [0; 32] {
            return Err(invalid());
        }
        let mut witness = [0; 33];
        witness[0] = u8::from(admins_only);
        witness[1..].copy_from_slice(&revision);
        self.group_action_record(POSTING_FENCES, POSTING_MAGIC, scope, item, &witness)
    }

    #[allow(dead_code, reason = "only the worker reads editing-permission holds")]
    pub(crate) fn group_editing_pending(&self, item: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(GROUP_EDITING_FENCES) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(
        dead_code,
        reason = "only the worker admits an editing-permission change"
    )]
    pub(crate) fn reserve_group_editing(
        &self,
        scope: Scope,
        item: Scope,
        admins_only: bool,
        revision: Scope,
    ) -> io::Result<GroupActionFence> {
        if revision == [0; 32] {
            return Err(invalid());
        }
        let mut witness = [0; 33];
        witness[0] = u8::from(admins_only);
        witness[1..].copy_from_slice(&revision);
        self.group_action_record(
            GROUP_EDITING_FENCES,
            GROUP_EDITING_MAGIC,
            scope,
            item,
            &witness,
        )
    }

    #[allow(
        dead_code,
        reason = "only the worker checks pending member-add permission changes"
    )]
    pub(crate) fn group_member_add_mode_pending(&self, item: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(GROUP_MEMBER_ADD_MODE_FENCES) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(
        dead_code,
        reason = "only the worker admits a member-add permission change"
    )]
    pub(crate) fn reserve_group_member_add_mode(
        &self,
        scope: Scope,
        item: Scope,
        mode: super::wire::GroupMemberAddMode,
        revision: Scope,
    ) -> io::Result<GroupActionFence> {
        if revision == [0; 32] {
            return Err(invalid());
        }
        let mut witness = [0; 33];
        witness[0] = mode as u8;
        witness[1..].copy_from_slice(&revision);
        self.group_action_record(
            GROUP_MEMBER_ADD_MODE_FENCES,
            GROUP_MEMBER_ADD_MODE_MAGIC,
            scope,
            item,
            &witness,
        )
    }

    #[allow(
        dead_code,
        reason = "only the worker checks an exact pending group name change"
    )]
    pub(crate) fn group_name_pending(&self, item: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(GROUP_NAME_FENCES) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(
        dead_code,
        reason = "only the worker admits an exact group name change"
    )]
    pub(crate) fn reserve_group_name(
        &self,
        scope: Scope,
        item: Scope,
        revision: Scope,
    ) -> io::Result<GroupActionFence> {
        if revision == [0; 32] {
            return Err(invalid());
        }
        self.group_action_record(GROUP_NAME_FENCES, GROUP_NAME_MAGIC, scope, item, &revision)
    }

    #[allow(
        dead_code,
        reason = "only the worker checks pending group role actions"
    )]
    pub(crate) fn group_role_pending(&self, item: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(ROLE_FENCES) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(dead_code, reason = "only the worker admits a reviewed role action")]
    pub(crate) fn reserve_group_role(
        &self,
        scope: Scope,
        item: Scope,
        change: super::wire::GroupMemberChange,
        proof: Scope,
    ) -> io::Result<GroupActionFence> {
        if !change.is_role() || proof == [0; 32] {
            return Err(invalid());
        }
        let mut witness = [0; 33];
        witness[0] = change as u8;
        witness[1..].copy_from_slice(&proof);
        self.group_action_record(ROLE_FENCES, ROLE_MAGIC, scope, item, &witness)
    }

    #[allow(dead_code, reason = "only the worker reads the account privacy hold")]
    pub(crate) fn read_privacy_pending(&self, item: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(READ_PRIVACY_FENCES) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(
        dead_code,
        reason = "only the worker admits a read-receipt privacy change"
    )]
    pub(crate) fn reserve_read_privacy(
        &self,
        scope: Scope,
        item: Scope,
        reviewed: super::wire::ReadPrivacyValue,
        requested: super::wire::ReadPrivacyValue,
    ) -> io::Result<GroupActionFence> {
        if reviewed == requested {
            return Err(invalid());
        }
        self.group_action_record(
            READ_PRIVACY_FENCES,
            READ_PRIVACY_MAGIC,
            scope,
            item,
            &[reviewed as u8, requested as u8],
        )
    }

    // Only a sufficiently new, durably observed state for this exact account
    // and target can retire a previous ambiguous handoff. A local SDK result,
    // absence, reconnect, or observation of the opposite state cannot.
    #[allow(dead_code, reason = "only the protocol worker reads this fence")]
    pub(crate) fn group_own_star_pending(
        &self,
        scope: Scope,
        item: Scope,
        seen: Option<(i64, bool)>,
    ) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        let dir = match self.group_action_directory(GROUP_OWN_STAR_FENCES) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let marker = match child(&dir, &leaf, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()) {
            Ok(fd) => fd,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        const LEN: usize = GROUP_OWN_STAR_MAGIC.len() + Binding::LEN + 32 + 32 + 9;
        let pinned = checked_file(&marker)?;
        if scope == [0; 32] || pinned.st_size != LEN as i64 {
            return Err(invalid());
        }
        let opened = child(
            &dir,
            &leaf,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let actual = checked_file(&opened)?;
        if Identity::from(&actual) != Identity::from(&pinned) || actual.st_size != pinned.st_size {
            return Err(invalid());
        }
        let mut file = File::from(opened);
        let mut record = [0; LEN];
        file.read_exact(&mut record)?;
        let witness = record
            .strip_prefix(GROUP_OWN_STAR_MAGIC)
            .and_then(|r| r.strip_prefix(self.binding.0.as_slice()))
            .and_then(|r| r.strip_prefix(scope.as_slice()))
            .and_then(|r| r.strip_prefix(item.as_slice()))
            .ok_or_else(invalid)?;
        let [tag, floor @ ..] = witness else {
            return Err(invalid());
        };
        let floor = i64::from_be_bytes(floor.try_into().map_err(|_| invalid())?);
        if *tag > 1 || floor <= 0 || file.read(&mut [0])? != 0 {
            return Err(invalid());
        }
        if seen.is_some_and(|(version, starred)| version >= floor && starred == (*tag == 1)) {
            GroupActionFence {
                directory: dir,
                leaf,
                file,
            }
            .release()?;
            Ok(false)
        } else {
            Ok(true)
        }
    }

    #[allow(dead_code, reason = "only the protocol worker reserves this fence")]
    pub(crate) fn reserve_group_own_star(
        &self,
        scope: Scope,
        item: Scope,
        floor: i64,
        starred: bool,
    ) -> io::Result<GroupActionFence> {
        if floor <= 0 {
            return Err(invalid());
        }
        let mut witness = [0; 9];
        witness[0] = u8::from(starred);
        witness[1..].copy_from_slice(&floor.to_be_bytes());
        self.group_action_record(
            GROUP_OWN_STAR_FENCES,
            GROUP_OWN_STAR_MAGIC,
            scope,
            item,
            &witness,
        )
    }

    #[allow(dead_code, reason = "only the worker checks pending message actions")]
    pub(crate) fn message_action_pending(
        &self,
        kind: MessageFenceKind,
        item: Scope,
    ) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(kind.directory()) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(dead_code, reason = "only the worker can admit a message action")]
    pub(crate) fn reserve_message_action(
        &self,
        kind: MessageFenceKind,
        scope: Scope,
        item: Scope,
        tag: u8,
    ) -> io::Result<GroupActionFence> {
        if !kind.valid(tag) {
            return Err(invalid());
        }
        self.group_action_record(kind.directory(), kind.magic(), scope, item, &[tag])
    }

    #[allow(
        dead_code,
        reason = "only the worker checks pending provider privacy actions"
    )]
    pub(crate) fn contact_block_pending(&self, item: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(CONTACT_BLOCK_FENCES) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(dead_code, reason = "only the worker admits provider privacy actions")]
    pub(crate) fn reserve_contact_block(
        &self,
        scope: Scope,
        item: Scope,
        blocking: bool,
    ) -> io::Result<GroupActionFence> {
        self.group_action_record(
            CONTACT_BLOCK_FENCES,
            CONTACT_BLOCK_MAGIC,
            scope,
            item,
            &[u8::from(blocking)],
        )
    }

    #[allow(
        dead_code,
        reason = "only the worker knows the current account's About update"
    )]
    pub(crate) fn about_pending(&self, item: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(OWN_ABOUT_FENCES) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(dead_code, reason = "only the worker admits provider profile updates")]
    pub(crate) fn reserve_about(
        &self,
        scope: Scope,
        item: Scope,
        clear: bool,
    ) -> io::Result<GroupActionFence> {
        self.group_action_record(
            OWN_ABOUT_FENCES,
            OWN_ABOUT_MAGIC,
            scope,
            item,
            &[u8::from(clear)],
        )
    }

    #[allow(
        dead_code,
        reason = "only the worker checks pending own display-name changes"
    )]
    pub(crate) fn display_name_pending(&self, item: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(DISPLAY_NAME_FENCES) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(dead_code, reason = "only the worker admits own display-name changes")]
    pub(crate) fn reserve_display_name(
        &self,
        scope: Scope,
        item: Scope,
    ) -> io::Result<GroupActionFence> {
        // The fence holds this account and setting only, never either name.
        self.group_action_record(DISPLAY_NAME_FENCES, DISPLAY_NAME_MAGIC, scope, item, &[])
    }

    #[allow(
        dead_code,
        reason = "only the worker checks pending direct poll publishes"
    )]
    pub(crate) fn direct_poll_pending(&self, item: Scope) -> io::Result<bool> {
        self.verify_cwd()?;
        let leaf = Self::group_action_leaf(item)?;
        match self.group_action_directory(DIRECT_POLL_FENCES) {
            Ok(dir) => unlink_entry_exists(&dir, &leaf),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[allow(dead_code, reason = "only the worker can admit a direct poll publish")]
    pub(crate) fn reserve_direct_poll(
        &self,
        scope: Scope,
        item: Scope,
    ) -> io::Result<GroupActionFence> {
        self.group_action_record(DIRECT_POLL_FENCES, DIRECT_POLL_SEND_MAGIC, scope, item, &[])
    }

    fn reserve_group_action(
        &self,
        dir_name: &std::ffi::CStr,
        magic: &[u8],
        scope: Scope,
        item: Scope,
        witness: &[u8],
    ) -> io::Result<()> {
        self.group_action_record(dir_name, magic, scope, item, witness)
            .map(|_| ())
    }

    fn group_action_record(
        &self,
        dir_name: &std::ffi::CStr,
        magic: &[u8],
        scope: Scope,
        item: Scope,
        witness: &[u8],
    ) -> io::Result<GroupActionFence> {
        self.verify_cwd()?;
        if scope == [0; 32] {
            return Err(invalid());
        }
        let leaf = Self::group_action_leaf(item)?;
        match fs::mkdirat(
            &self.directory,
            dir_name,
            Mode::RUSR | Mode::WUSR | Mode::XUSR,
        ) {
            Ok(()) => fs::fsync(&self.directory)?,
            Err(rustix::io::Errno::EXIST) => (),
            Err(error) => return Err(error.into()),
        }
        let dir = self.group_action_directory(dir_name)?;
        let mut entries = fs::Dir::read_from(&dir)?;
        let mut count = 0;
        while let Some(entry) = entries.read() {
            if !matches!(entry?.file_name().to_bytes(), b"." | b"..") {
                count += 1;
                if count >= MAX_GROUP_ACTION_FENCES {
                    return Err(invalid());
                }
            }
        }
        let fd = child(&dir, &leaf, FILE_NEW, Mode::RUSR | Mode::WUSR)?;
        checked_file(&fd)?;
        let mut file = File::from(fd);
        file.write_all(magic)?;
        file.write_all(&self.binding.0)?;
        file.write_all(&scope)?;
        file.write_all(&item)?;
        file.write_all(witness)?;
        file.sync_all()?;
        fs::fsync(&dir)?;
        fs::fsync(&self.directory)?;
        Ok(GroupActionFence {
            directory: dir,
            leaf,
            file,
        })
    }

    /// Used only under the existing exclusive grant. A half-written key
    /// (even after a process abort) is refused, never silently overwritten:
    /// older local route capsules must not be used by another key holder.
    #[allow(dead_code, reason = "only the worker owns the text routing key")]
    pub(crate) fn text_key(
        &self,
        fill: impl FnOnce(&mut [u8; 32]) -> io::Result<()>,
    ) -> io::Result<[u8; 32]> {
        self.verify()?;
        let pinned = match child(
            &self.directory,
            c".studio-text-key",
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut key = [0; 32];
                fill(&mut key)?;
                let fd = child(
                    &self.directory,
                    c".studio-text-key",
                    FILE_NEW,
                    Mode::RUSR | Mode::WUSR,
                )?;
                checked_file(&fd)?;
                let mut file = File::from(fd);
                file.write_all(&key)?;
                file.sync_all()?;
                fs::fsync(&self.directory)?;
                return Ok(key);
            }
            Err(err) => return Err(err),
        };
        let metadata = checked_file(&pinned)?;
        if metadata.st_size != 32 {
            return Err(invalid());
        }
        let read = child(
            &self.directory,
            c".studio-text-key",
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let received = checked_file(&read)?;
        if Identity::from(&received) != Identity::from(&metadata) || received.st_size != 32 {
            return Err(invalid());
        }
        let mut read = File::from(read);
        let mut key = [0; 32];
        read.read_exact(&mut key)?;
        if key == [0; 32] || read.read(&mut [0])? != 0 {
            return Err(invalid());
        }
        Ok(key)
    }

    /// Called only inside the single-purpose process before its Tokio runtime.
    #[allow(
        dead_code,
        reason = "only the isolated worker sets its process working directory"
    )]
    pub(crate) fn enter(&self) -> io::Result<()> {
        self.verify()?;
        rustix::process::fchdir(&self.directory)?;
        self.verify_cwd()
    }

    #[allow(
        dead_code,
        reason = "only the worker checks its process working directory"
    )]
    pub(crate) fn verify_cwd(&self) -> io::Result<()> {
        let here = fs::open(c".", DIRECTORY_FLAGS, Mode::empty())?;
        if directory(&here)? != directory(&self.directory)? {
            return Err(invalid());
        }
        self.verify()
    }

    #[allow(
        dead_code,
        reason = "the worker verifies just before SDK open and dialing"
    )]
    pub(crate) fn verify(&self) -> io::Result<()> {
        let scope = Identity(self.binding.0[..16].try_into().map_err(|_| invalid())?);
        if verify(&self.directory, scope)? != self.binding {
            return Err(invalid());
        }
        Ok(())
    }
}
