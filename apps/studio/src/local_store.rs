//! One versioned snapshot per Studio profile. No account data or transport.
//! An unreadable/unsupported snapshot is left untouched; that run stays temporary.

use std::collections::HashSet;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::model::{Chat, Model};

const SCHEMA: u32 = 1;
const SNAPSHOT: &str = "state.json";
const LOCK: &str = "state.lock";
const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;
const DRAFT_DELAY: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenError {
    NoDataDirectory,
    Io,
    Busy,
    Corrupt,
    Unsupported(u32),
    TooLarge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveError {
    Invalid,
    TooLarge,
    Io,
}

struct LocalStore {
    directory: PathBuf,
    _lock: File,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    schema: u32,
    dark: bool,
    active: u64,
    next_id: u64,
    chats: Vec<Chat>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Changes {
    None,
    Draft,
    Immediate,
}

impl Snapshot {
    fn capture(model: &Model) -> Self {
        Self {
            schema: SCHEMA,
            dark: model.dark,
            active: model.active,
            next_id: model.next_id(),
            chats: model.chats.clone(),
        }
    }

    fn into_model(self) -> Model {
        Model::from_local_state(self.dark, self.active, self.next_id, self.chats)
    }

    fn changes(&self, model: &Model) -> Changes {
        if self.dark != model.dark
            || self.active != model.active
            || self.next_id != model.next_id()
            || self.chats.len() != model.chats.len()
        {
            return Changes::Immediate;
        }
        let mut changes = Changes::None;
        for (saved, current) in self.chats.iter().zip(&model.chats) {
            if saved.id != current.id
                || saved.name != current.name
                || saved.initials != current.initials
                || saved.about != current.about
                || saved.unread != current.unread
                || saved.group != current.group
                || saved.pinned != current.pinned
                || saved.muted != current.muted
                || saved.messages != current.messages
            {
                return Changes::Immediate;
            }
            if saved.draft != current.draft || saved.reply_to != current.reply_to {
                changes = Changes::Draft;
            }
        }
        changes
    }

    fn valid(&self) -> bool {
        let mut chat_ids = HashSet::new();
        let mut message_ids = HashSet::new();
        if self.active == 0 || self.next_id == 0 {
            return false;
        }
        for chat in &self.chats {
            if chat.id == 0 || !chat_ids.insert(chat.id) {
                return false;
            }
            let mut chat_messages = HashSet::new();
            for m in &chat.messages {
                if m.id == 0
                    || m.id >= self.next_id
                    || !message_ids.insert(m.id)
                    || m.reply_to.is_some_and(|id| !chat_messages.contains(&id))
                {
                    return false;
                }
                chat_messages.insert(m.id);
            }
            if chat.reply_to.is_some_and(|id| !chat_messages.contains(&id)) {
                return false;
            }
        }
        chat_ids.contains(&self.active)
    }
}

fn resolve_profile(xdg: Option<PathBuf>, home: Option<PathBuf>) -> Result<PathBuf, OpenError> {
    xdg.filter(|p| p.is_absolute())
        .or_else(|| {
            home.filter(|p| p.is_absolute())
                .map(|p| p.join(".local/share"))
        })
        .map(|p| p.join("wasabi-studio"))
        .ok_or(OpenError::NoDataDirectory)
}

fn regular_or_missing(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(io::ErrorKind::InvalidData.into()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

impl LocalStore {
    fn open(directory: PathBuf) -> Result<(Self, Model), OpenError> {
        let mut create = fs::DirBuilder::new();
        create.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            create.mode(0o700);
        }
        create.create(&directory).map_err(|_| OpenError::Io)?;
        if !fs::symlink_metadata(&directory)
            .map_err(|_| OpenError::Io)?
            .is_dir()
        {
            return Err(OpenError::Io);
        }

        let guard = directory.join(LOCK);
        regular_or_missing(&guard).map_err(|_| OpenError::Io)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let lock = options.open(guard).map_err(|_| OpenError::Io)?;
        lock.try_lock().map_err(|err| match err {
            std::fs::TryLockError::WouldBlock => OpenError::Busy,
            std::fs::TryLockError::Error(_) => OpenError::Io,
        })?;
        let store = Self {
            directory,
            _lock: lock,
        };
        let model = store.load()?.unwrap_or_default();
        Ok((store, model))
    }

    fn load(&self) -> Result<Option<Model>, OpenError> {
        let path = self.directory.join(SNAPSHOT);
        if !regular_or_missing(&path).map_err(|_| OpenError::Io)? {
            return Ok(None);
        }
        let file = File::open(path).map_err(|_| OpenError::Io)?;
        let mut bytes = Vec::new();
        file.take(MAX_STATE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| OpenError::Io)?;
        if bytes.len() > MAX_STATE_BYTES {
            return Err(OpenError::TooLarge);
        }
        #[derive(Deserialize)]
        struct Version {
            schema: u32,
        }
        let Version { schema } = serde_json::from_slice(&bytes).map_err(|_| OpenError::Corrupt)?;
        if schema != SCHEMA {
            return Err(OpenError::Unsupported(schema));
        }
        let snapshot: Snapshot = serde_json::from_slice(&bytes).map_err(|_| OpenError::Corrupt)?;
        if !snapshot.valid() {
            return Err(OpenError::Corrupt);
        }
        Ok(Some(snapshot.into_model()))
    }

    fn write(&self, snapshot: &Snapshot) -> Result<(), SaveError> {
        if !snapshot.valid() {
            return Err(SaveError::Invalid);
        }
        let bytes = serde_json::to_vec(snapshot).map_err(|_| SaveError::Invalid)?;
        if bytes.len() > MAX_STATE_BYTES {
            return Err(SaveError::TooLarge);
        }
        let path = self.directory.join(SNAPSHOT);
        regular_or_missing(&path).map_err(|_| SaveError::Io)?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".state-")
            .tempfile_in(&self.directory)
            .map_err(|_| SaveError::Io)?;
        tmp.write_all(&bytes).map_err(|_| SaveError::Io)?;
        tmp.as_file().sync_all().map_err(|_| SaveError::Io)?;
        tmp.persist(path).map_err(|_| SaveError::Io)?;
        // On Linux the rename isn't crash-durable until the parent is synced.
        // A failure here is conservatively treated as unconfirmed, even though
        // the new snapshot may already be visible after the atomic rename.
        #[cfg(unix)]
        File::open(&self.directory)
            .and_then(|folder| folder.sync_all())
            .map_err(|_| SaveError::Io)?;
        Ok(())
    }
}

pub(crate) struct LocalSession {
    store: Result<LocalStore, OpenError>,
    saved: Snapshot,
    draft_pending_since: Option<Instant>,
    save_error: Option<SaveError>,
}

impl LocalSession {
    pub(crate) fn open_profile() -> (Self, Model) {
        let path = resolve_profile(
            env::var_os("XDG_DATA_HOME").map(PathBuf::from),
            env::var_os("HOME").map(PathBuf::from),
        );
        Self::open(path)
    }

    #[cfg(test)]
    pub(crate) fn open_test_profile(path: PathBuf) -> (Self, Model) {
        Self::open(Ok(path))
    }

    fn open(path: Result<PathBuf, OpenError>) -> (Self, Model) {
        let (store, model) = match path.and_then(LocalStore::open) {
            Ok((store, model)) => (Ok(store), model),
            Err(error) => (Err(error), Model::default()),
        };
        (
            Self {
                store,
                saved: Snapshot::capture(&model),
                draft_pending_since: None,
                save_error: None,
            },
            model,
        )
    }

    pub(crate) fn warning(&self) -> Option<&'static str> {
        if let Err(error) = &self.store {
            return Some(match error {
                OpenError::NoDataDirectory | OpenError::Io => {
                    "Local profile unavailable. Changes in this window won't be saved."
                }
                OpenError::Busy => {
                    "This profile is open elsewhere. Changes in this window won't be saved."
                }
                OpenError::Corrupt => {
                    "Local profile is damaged. It won't be overwritten. Restore or move state.json before restarting."
                }
                OpenError::Unsupported(_) => {
                    "Local profile version isn't supported. It won't be overwritten. Use a compatible version or move state.json."
                }
                OpenError::TooLarge => {
                    "Local profile is too large to open. It won't be overwritten."
                }
            });
        }
        self.save_error.map(|error| match error {
            SaveError::Invalid => "Invalid local changes couldn't be saved. Your previous snapshot wasn't overwritten.",
            SaveError::TooLarge => "Local profile reached its storage limit. Recent changes aren't saved.",
            SaveError::Io => "Studio couldn't confirm saving recent changes. Retry before closing.",
        })
    }

    pub(crate) fn can_retry_save(&self) -> bool {
        self.store.is_ok() && self.save_error.is_some()
    }

    /// Flush message and metadata changes immediately; coalesce draft-only
    /// changes. No filesystem work on idle frames or transient search.
    pub(crate) fn autosave(&mut self, model: &Model, now: Instant) -> Option<Duration> {
        if self.store.is_err() || self.save_error.is_some() {
            return None;
        }
        match self.saved.changes(model) {
            Changes::None => self.draft_pending_since = None,
            Changes::Draft => {
                let time = *self.draft_pending_since.get_or_insert(now);
                let delay = DRAFT_DELAY.saturating_sub(now.saturating_duration_since(time));
                if !delay.is_zero() {
                    return Some(delay);
                }
                self.flush(model);
            }
            Changes::Immediate => {
                self.flush(model);
            }
        }
        None
    }

    /// False means there are still changes that could not be saved.
    pub(crate) fn flush(&mut self, model: &Model) -> bool {
        self.draft_pending_since = None;
        if self.saved.changes(model) == Changes::None {
            self.save_error = None;
            return true;
        }
        let Ok(store) = &self.store else { return false };
        let snapshot = Snapshot::capture(model);
        match store.write(&snapshot) {
            Ok(()) => {
                self.saved = snapshot;
                self.save_error = None;
                true
            }
            Err(error) => {
                self.save_error = Some(error);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests;
