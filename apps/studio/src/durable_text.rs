//! SQLite text preview. The worker owns disk I/O; the shell only projects
//! typed database pages, never inserts a second, optimistic copy of a row.

mod chat_controls;
mod groups;
pub(crate) mod media;
mod search;
pub(crate) use search::Hit;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path};
use std::time::{SystemTime, UNIX_EPOCH};

use wasabi_backend::application::{Error, LocalApplication, Ticket};
use wasabi_backend::{Delivery, Message as Row, MessageId, SendText};

use crate::model::{Chat, Message, Model};

const MARKER: &str = ".wasabi-durable-text-preview";
const MAGIC: &[u8] = b"wasabi-studio-durable-text/v1\n";
const DATABASE_FILES: &[&str] = &[
    "wasabi-backend.sqlite3",
    "wasabi-backend.sqlite3-wal",
    "wasabi-backend.sqlite3-shm",
    "wasabi-backend.sqlite3-journal",
];
const PAGE_LIMIT: usize = 100;

#[derive(Debug)]
pub(crate) struct OpenError(&'static str);

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for OpenError {}

fn prepare_profile(path: &Path) -> Result<bool, OpenError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || matches!(
            path.file_name().and_then(|part| part.to_str()),
            None | Some("wasabi" | "wasabi-studio")
        )
    {
        return Err(OpenError(
            "Choose a separate absolute private preview directory.",
        ));
    }
    let parent = path
        .parent()
        .ok_or(OpenError("The preview needs a parent directory."))?;
    if parent.canonicalize().ok().as_deref() != Some(parent) {
        return Err(OpenError(
            "The preview's parent must exist and not use a symlink.",
        ));
    }

    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(_) => {
            return Err(OpenError(
                "Could not create the dedicated preview directory.",
            ));
        }
    }
    let info = fs::symlink_metadata(path)
        .map_err(|_| OpenError("Could not inspect the dedicated preview directory."))?;
    if !info.is_dir() || info.mode() & 0o077 != 0 {
        return Err(OpenError(
            "Use a private preview directory (0700), not a symlink.",
        ));
    }
    let marker_path = path.join(MARKER);
    let mut marker = false;
    let mut database_present = false;
    let mut cache_present = false;
    let mut media_available = true;
    for item in
        fs::read_dir(path).map_err(|_| OpenError("Could not read the preview directory."))?
    {
        let item = item.map_err(|_| OpenError("Could not inspect a preview directory entry."))?;
        let name = item.file_name();
        if name == media::CACHE {
            media_available = media::safe_cache_root(&item.path(), info.uid());
            cache_present = true;
            continue;
        }
        let metadata = fs::symlink_metadata(item.path())
            .map_err(|_| OpenError("Could not inspect a preview file."))?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.mode() & 0o077 != 0
            || metadata.uid() != info.uid()
        {
            return Err(OpenError("The preview directory contains an unsafe entry."));
        }
        if name == MARKER {
            marker = true;
        } else if name
            .to_str()
            .is_some_and(|name| DATABASE_FILES.contains(&name))
        {
            database_present = true;
        } else {
            return Err(OpenError("The preview directory contains unrelated files."));
        }
    }
    if marker {
        if fs::metadata(&marker_path).ok().map(|file| file.len()) != Some(MAGIC.len() as u64)
            || !fs::read(&marker_path).is_ok_and(|bytes| bytes == MAGIC)
        {
            return Err(OpenError("This isn't a recognized text preview profile."));
        }
    } else {
        if database_present || cache_present {
            return Err(OpenError(
                "Choose an empty directory, not an existing database.",
            ));
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(marker_path)
            .and_then(|mut file| {
                file.write_all(MAGIC)?;
                file.sync_all()
            })
            .map_err(|_| OpenError("Could not mark the dedicated text preview directory."))?;
    }
    Ok(media_available)
}

struct Request {
    key: String,
    payload: String,
    now_ms: i64,
}

struct Submission {
    ticket: Ticket<MessageId>,
    request: Request,
}

#[derive(Default)]
struct ChatSync {
    sending: Option<Submission>,
    retry: Option<Request>,
    read: Option<Ticket<Vec<Row>>>,
    refresh: bool,
    reveal: Option<u64>,
    notice: Option<&'static str>,
    read_failed: bool,
}

pub(crate) struct DurableText {
    app: LocalApplication,
    _profile_lock: File,
    controls: chat_controls::ChatControls,
    groups: groups::Groups,
    chats: BTreeMap<u64, ChatSync>,
    phases: HashMap<u64, Delivery>,
    image_rows: HashSet<u64>,
    media: media::Media,
    media_available: bool,
    request_scope: u128,
    request_count: u64,
    uncertain: BTreeMap<u64, String>,
    broken: bool,
    search: search::Search,
    navigation: search::Navigation,
}

impl DurableText {
    /// Initialization runs before the first frame. Seed only fixture chat
    /// identities, never the JSON preview's sample messages.
    pub(crate) fn open(directory: &Path) -> Result<(Self, Model), OpenError> {
        let media_available = prepare_profile(directory)?;
        let profile_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(directory.join(MARKER))
            .map_err(|_| OpenError("Could not open the text preview profile lock."))?;
        profile_lock
            .try_lock()
            .map_err(|_| OpenError("This text preview profile is already open."))?;
        let mut random = [0; 16];
        getrandom::fill(&mut random)
            .map_err(|_| OpenError("Could not initialize independent message request keys."))?;
        let app = LocalApplication::start(directory.to_owned())
            .map_err(|_| OpenError("Could not open the SQLite text preview."))?;
        let mut model = Model::default();
        let mut session = Self {
            app,
            _profile_lock: profile_lock,
            controls: chat_controls::ChatControls::default(),
            groups: groups::Groups::default(),
            chats: BTreeMap::new(),
            phases: HashMap::new(),
            image_rows: HashSet::new(),
            media: media::Media::default(),
            media_available,
            request_scope: u128::from_be_bytes(random),
            request_count: 0,
            uncertain: BTreeMap::new(),
            broken: false,
            search: search::Search::default(),
            navigation: search::Navigation::default(),
        };
        for chat in &mut model.chats {
            let id = chat.id as i64;
            chat.about = "SQLite preview · No delivery".into();
            // The sample flags are for the non-SQLite preview only.
            chat.group = false;
            chat.unread = 0;
            chat.pinned = false;
            chat.muted = false;
            session
                .app
                .track_conversation(id, &chat.name)
                .and_then(Ticket::wait)
                .map_err(|_| OpenError("Could not prepare the preview's sample conversations."))?;
            let rows = session
                .app
                .page(id, None, PAGE_LIMIT)
                .and_then(Ticket::wait)
                .map_err(|_| OpenError("Could not load the preview's saved message history."))?;
            session.replace_rows(chat, rows);
            session.chats.insert(chat.id, ChatSync::default());
        }
        session
            .initialize_groups(&mut model)
            .map_err(|_| OpenError("Could not load saved local groups."))?;
        session
            .controls
            .initialize(&session.app, &mut model)
            .map_err(|_| OpenError("Could not load the preview's saved chat preferences."))?;
        Ok((session, model))
    }

    fn replace_rows(&mut self, chat: &mut Chat, rows: Vec<Row>) {
        for old in &chat.messages {
            self.phases.remove(&old.id);
            self.image_rows.remove(&old.id);
        }
        chat.messages = rows
            .into_iter()
            .rev()
            .map(|row| {
                let id = row.id as u64;
                self.phases.insert(id, row.delivery);
                if row.image.is_some() {
                    self.image_rows.insert(id);
                }
                project_row(row)
            })
            .collect();
    }

    pub(crate) fn is_image(&self, id: u64) -> bool {
        self.image_rows.contains(&id) || self.context_is_image(id)
    }

    pub(crate) fn status(&self, id: u64) -> Option<&'static str> {
        Some(
            match self
                .context_phase(id)
                .or_else(|| self.phases.get(&id).copied())?
            {
                Delivery::Received => "Recorded locally",
                Delivery::Queued => "Queued locally",
                Delivery::Leased => "Claimed in store",
                Delivery::RetryScheduled => "Retry recorded",
                Delivery::Uncertain => "Needs review",
                Delivery::Confirmed => "Marked confirmed in store",
                Delivery::Rejected => "Marked rejected in store",
            },
        )
    }

    pub(crate) fn locked(&self, chat: u64) -> bool {
        self.chats
            .get(&chat)
            .is_some_and(|state| state.sending.is_some())
    }
    pub(crate) fn submitting(&self) -> bool {
        self.groups.writing()
            || self.controls.applying()
            || self.chats.values().any(|state| state.sending.is_some())
    }
    pub(crate) fn disabled(&self) -> bool {
        self.broken
    }
    pub(crate) fn notice(&self, chat: u64) -> Option<&'static str> {
        if self.broken {
            return Some(
                "The database worker stopped. Reopen and verify what was saved before retrying.",
            );
        }
        self.chats
            .get(&chat)
            .and_then(|state| state.notice)
            .or_else(|| self.controls.notice(chat))
    }

    pub(crate) fn chat_preferences_menu(
        &mut self,
        ui: &mut eframe::egui::Ui,
        chat: u64,
        anchor: &eframe::egui::Response,
    ) {
        self.controls.menu(&self.app, ui, chat, anchor, self.broken);
    }
    pub(crate) fn uncertain_key(&self, chat: u64) -> Option<&str> {
        self.uncertain.get(&chat).map(String::as_str)
    }
    pub(crate) fn needs_refresh(&self, chat: u64) -> bool {
        !self.broken && self.chats.get(&chat).is_some_and(|state| state.read_failed)
    }
    pub(crate) fn refresh(&mut self, chat: u64) {
        if let Some(state) = self.chats.get_mut(&chat) {
            state.read_failed = false;
            state.refresh = true;
        }
    }

    pub(crate) fn submit(&mut self, model: &Model) {
        let id = model.active;
        if self.broken || self.locked(id) || model.selected().draft.trim().is_empty() {
            return;
        }
        let Some(state) = self.chats.get_mut(&id) else {
            return;
        };
        let payload = model.selected().draft.trim();
        if payload.len() > 16_384 || payload.contains('\0') {
            state.notice = Some("Use nonempty text of at most 16 KiB. Your draft was kept.");
            return;
        }
        let request = if state
            .retry
            .as_ref()
            .is_some_and(|old| old.payload == payload)
        {
            state.retry.take().expect("matched retry request")
        } else {
            let Some(counter) = self.request_count.checked_add(1) else {
                state.notice = Some("Open the preview again to continue composing.");
                return;
            };
            self.request_count = counter;
            let key = format!("{:032x}:{counter:016x}", self.request_scope);
            let now_ms = now_millis();
            let Some(now_ms) = now_ms else {
                state.notice = Some("Could not read a valid system time. Your draft was kept.");
                return;
            };
            Request {
                key,
                payload: payload.into(),
                now_ms,
            }
        };
        let result = self.app.stage_text(SendText {
            conversation: id as i64,
            request_key: &request.key,
            text: &request.payload,
            reply_to: None,
            now_ms: request.now_ms,
        });
        match result {
            Ok(ticket) => {
                state.retry = None;
                state.sending = Some(Submission { ticket, request });
                state.notice = Some("Saving to the local outbox…");
            }
            Err(Error::QueueFull) => {
                state.retry = Some(request);
                state.notice = Some("The local queue is full. Your draft was kept.")
            }
            Err(Error::WorkerClosed) => self.broken = true,
            Err(_) => {
                state.notice = Some("Use nonempty text of at most 16 KiB. Your draft was kept.")
            }
        }
    }

    /// The frame only submits and polls. The returned chat ID identifies
    /// the editor whose draft was acknowledged (not whichever is open next).
    pub(crate) fn poll(&mut self, model: &mut Model) -> (Option<u64>, bool) {
        let mut focus = None;
        let mut pages = Vec::new();
        let mut repaint = self.poll_groups(model);
        let hide_latest_reveal =
            self.context_chat(model.active).is_some() || self.history_pending(model.active);
        for (&id, state) in &mut self.chats {
            if let Some(result) = state.sending.as_ref().and_then(|send| send.ticket.poll()) {
                let submission = state.sending.take().expect("polled submission");
                match result {
                    Ok(row_id) => {
                        self.controls.mark_inbox_dirty();
                        if let Some(chat) = model.chats.iter_mut().find(|chat| chat.id == id) {
                            chat.draft.clear();
                        }
                        if model.active == id {
                            focus = Some(id);
                        }
                        state.reveal = Some(row_id as u64);
                        state.refresh = true;
                        state.notice = Some("Saved locally. Refreshing history…");
                    }
                    Err(Error::WorkerClosed) => {
                        // Never auto-queue an uncertain operation with a new key.
                        self.uncertain.insert(id, submission.request.key);
                        self.broken = true;
                    }
                    Err(_) => {
                        state.retry = Some(submission.request);
                        state.notice = Some("Could not save locally. Your draft was kept.");
                    }
                }
            }
            if let Some(result) = state.read.as_ref().and_then(Ticket::poll) {
                state.read = None;
                match result {
                    Ok(rows) => {
                        pages.push((id, rows));
                        if !state.refresh {
                            if let Some(row_id) = state.reveal.take()
                                && model.active == id
                                && !hide_latest_reveal
                            {
                                model.jump_to = Some(row_id);
                            }
                            if state.sending.is_none() && state.retry.is_none() {
                                state.notice = None;
                            }
                        }
                    }
                    Err(Error::WorkerClosed) => self.broken = true,
                    Err(_) => {
                        state.read_failed = true;
                        state.notice =
                            Some("Could not refresh history. Saved rows remain in the database.");
                    }
                }
            }
            if state.refresh && state.read.is_none() && !self.broken {
                match self.app.page(id as i64, None, PAGE_LIMIT) {
                    Ok(ticket) => {
                        state.read = Some(ticket);
                        state.refresh = false;
                    }
                    Err(Error::QueueFull) => {}
                    Err(Error::WorkerClosed) => self.broken = true,
                    Err(_) => {
                        state.refresh = false;
                        state.read_failed = true;
                        state.notice = Some("Could not refresh the saved messages.");
                    }
                }
            }
            repaint |=
                state.sending.is_some() || state.read.is_some() || state.refresh && !self.broken;
        }
        for (id, rows) in pages {
            if let Some(chat) = model.chats.iter_mut().find(|chat| chat.id == id) {
                self.replace_rows(chat, rows);
            }
        }
        (focus, self.controls.poll(&self.app, model) || repaint)
    }

    pub(crate) fn close(self) -> Result<(), Error> {
        self.app.close()
    }
}

fn project_row(row: Row) -> Message {
    let id = row.id as u64;
    let seconds = row.created_ms / 1000;
    let minutes = (seconds / 60) % 60;
    let hours = (seconds / 3600) % 24;
    let mine = row.delivery != Delivery::Received;
    Message {
        id,
        author: if mine { "You" } else { "Local input" }.into(),
        text: row.body,
        mine,
        day: format!("{} · UTC", civil_date(seconds / 86_400)),
        time: format!("{hours:02}:{minutes:02}"),
        starred: false,
        edited: false,
        reaction: None,
        reply_to: row.reply_to.map(|id| id as u64),
    }
}

fn now_millis() -> Option<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
}

// UTC calendar date from SQLite's epoch timestamp, using Gregorian cycles.
fn civil_date(days_since_epoch: i64) -> String {
    let days = days_since_epoch + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_in_cycle = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_in_cycle + 2) / 5 + 1;
    let month = month_in_cycle + if month_in_cycle < 10 { 3 } else { -9 };
    let year = 400 * era + year_of_era + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests;
