//! SQLite text preview. The worker owns disk I/O; the shell only projects
//! typed database pages, never inserts a second, optimistic copy of a row.

mod archive;
mod chat_controls;
#[cfg(target_os = "linux")]
pub(crate) mod closed_inbound;
#[cfg(target_os = "linux")]
pub(crate) mod closed_outbound;
mod draft_editor;
mod favourites;
pub(crate) mod forward_batch;
mod forward_text;
mod gallery;
mod groups;
#[cfg(target_os = "linux")]
mod linked_find;
#[cfg(target_os = "linux")]
mod linked_send_review;
mod local_chat_rename;
pub(crate) mod local_reactions;
pub(crate) mod media;
mod media_viewer;
pub(crate) mod message_info;
pub(crate) mod message_stars;
mod new_chat;
pub(crate) mod pdf_input;
pub(crate) mod pdf_tray;
mod queued_cancel_panel;
mod queued_text_editor;
pub(crate) mod reading_position;
mod search;
pub(crate) mod unread;
#[cfg(target_os = "linux")]
mod whatsapp_text;
pub(crate) mod workspace_message_pin;
pub(crate) mod workspace_pin_set;
pub(crate) use search::Hit;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use wasabi_backend::application::{Error, LocalApplication, Ticket};
use wasabi_backend::desktop_preferences::{
    DesktopPreferenceChange, DesktopPreferenceOutcome, DesktopPreferenceVersion, DesktopPreferences,
};
use wasabi_backend::{Delivery, Message as Row};

use crate::{
    activity_time,
    model::{Chat, Message, Model},
};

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

struct LatestPage {
    rows: Vec<Row>,
    preview_ids: Vec<i64>,
    #[cfg(target_os = "linux")]
    mention_ids: Vec<i64>,
}

enum LatestRead {
    Plain(Ticket<Vec<Row>>),
    #[cfg(target_os = "linux")]
    Linked(Ticket<wasabi_backend::whatsapp_text::link_previews::TimelinePage>),
}

impl LatestRead {
    fn poll(&self) -> Option<Result<LatestPage, Error>> {
        match self {
            Self::Plain(ticket) => ticket.poll().map(|reply| {
                reply.map(|rows| LatestPage {
                    rows,
                    preview_ids: Vec::new(),
                    #[cfg(target_os = "linux")]
                    mention_ids: Vec::new(),
                })
            }),
            #[cfg(target_os = "linux")]
            Self::Linked(ticket) => ticket.poll().map(|reply| {
                reply.map(|page| LatestPage {
                    rows: page.rows,
                    preview_ids: page.preview_ids,
                    mention_ids: page.mention_ids,
                })
            }),
        }
    }
}

#[derive(Default)]
struct ChatSync {
    read: Option<LatestRead>,
    refresh: bool,
    reveal: Option<u64>,
    notice: Option<&'static str>,
    read_failed: bool,
    // An accepted edit may settle after leaving its popup/route. Refresh
    // only upon an authorized latest view of this same profile/chat.
    queued_text_dirty: bool,
}

enum ProfileGuard {
    Preview {
        _lock: File,
    },
    #[cfg(target_os = "linux")]
    Workspace(crate::offline_profile::OwnedOfflineProfile),
}

impl ProfileGuard {
    fn is_workspace(&self) -> bool {
        match self {
            Self::Preview { .. } => false,
            #[cfg(target_os = "linux")]
            Self::Workspace(_) => true,
        }
    }

    fn verify(&self, directory: &Path) -> Result<(), OpenError> {
        #[cfg(not(target_os = "linux"))]
        let _ = directory;
        #[cfg(target_os = "linux")]
        if let Self::Workspace(profile) = self
            && profile
                .verified_path()
                .map_err(|error| OpenError(error.message()))?
                != directory
        {
            return Err(OpenError("The workspace directory changed while opening."));
        }
        Ok(())
    }
}

pub(crate) struct DurableText {
    // The worker's Drop joins before the owned profile lock is released.
    app: LocalApplication,
    profile: ProfileGuard,
    controls: chat_controls::ChatControls,
    #[cfg(target_os = "linux")]
    closed_inbound: closed_inbound::ClosedInbound,
    #[cfg(target_os = "linux")]
    closed_outbound: closed_outbound::ClosedOutbound,
    #[cfg(target_os = "linux")]
    whatsapp_chats: HashMap<u64, whatsapp_text::LinkedRoute>,
    #[cfg(target_os = "linux")]
    whatsapp_draft_badges: whatsapp_text::DraftBadges,
    #[cfg(target_os = "linux")]
    whatsapp_recent_write: Option<Option<wasabi_backend::whatsapp_text::compose_drafts::Route>>,
    archive: archive::Archive,
    favourites: favourites::Favourites,
    forward_text: forward_text::ForwardDialog,
    forward_batch: forward_batch::BatchForward,
    queued_text_editor: queued_text_editor::QueuedTextEditor,
    queued_cancel: queued_cancel_panel::QueuedCancelPanel,
    local_chat_rename: local_chat_rename::RenamePanel,
    local_reactions: local_reactions::LocalReactions,
    reaction_view: local_reactions::ViewEpoch,
    workspace_message_pin: workspace_message_pin::WorkspacePinUi,
    workspace_pin_editor: workspace_pin_set::WorkspacePinEditor,
    groups: groups::Groups,
    new_chats: new_chat::NewChats,
    activity_zone: activity_time::SystemZone,
    chats: BTreeMap<u64, ChatSync>,
    phases: HashMap<u64, Delivery>,
    image_rows: HashSet<u64>,
    #[cfg(target_os = "linux")]
    link_preview_rows: HashSet<u64>,
    #[cfg(target_os = "linux")]
    group_mention_view: Option<u64>,
    #[cfg(target_os = "linux")]
    group_mention_rows: HashSet<u64>,
    media: media::Media,
    pdf_tray: pdf_tray::PdfTray,
    message_stars: message_stars::MessageStars,
    message_info: message_info::Inspector,
    starred_rail: message_stars::rail::StarredRail,
    media_available: bool,
    media_request_scope: u128,
    media_uncertain: BTreeMap<u64, String>,
    drafts: draft_editor::DraftEditor,
    reading: reading_position::ReadingPositions,
    broken: bool,
    search: search::Search,
    navigation: search::Navigation,
    #[cfg(target_os = "linux")]
    linked_find: linked_find::FindPanel,
    #[cfg(target_os = "linux")]
    linked_send_review: linked_send_review::Panel,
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
        Self::start(
            directory,
            ProfileGuard::Preview {
                _lock: profile_lock,
            },
            media_available,
            Model::default(),
            activity_time::SystemZone::discover,
        )
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn open_workspace(directory: &Path) -> Result<(Self, Model), OpenError> {
        Self::open_workspace_with_zone(directory, activity_time::SystemZone::discover)
    }

    #[cfg(target_os = "linux")]
    fn open_workspace_with_zone(
        directory: &Path,
        activity_zone: fn() -> activity_time::SystemZone,
    ) -> Result<(Self, Model), OpenError> {
        let workspace = crate::offline_profile::OwnedOfflineProfile::acquire(directory)
            .map_err(|error| OpenError(error.message()))?;
        Self::open_owned_workspace(workspace, activity_zone)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn open_primary_workspace() -> Result<(Self, Model), OpenError> {
        let home =
            std::env::var_os("HOME").ok_or(OpenError("Wasabi needs an owned home directory."))?;
        let workspace =
            crate::offline_profile::OwnedOfflineProfile::acquire_primary(Path::new(&home))
                .map_err(|error| OpenError(error.message()))?;
        Self::open_owned_workspace(workspace, activity_time::SystemZone::discover)
    }

    #[cfg(target_os = "linux")]
    fn open_owned_workspace(
        workspace: crate::offline_profile::OwnedOfflineProfile,
        activity_zone: fn() -> activity_time::SystemZone,
    ) -> Result<(Self, Model), OpenError> {
        let path = workspace
            .verified_path()
            .map_err(|error| OpenError(error.message()))?
            .to_owned();
        Self::start(
            &path,
            ProfileGuard::Workspace(workspace),
            true,
            Model::empty_workspace(),
            activity_zone,
        )
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn whatsapp_root(
        &self,
    ) -> Option<crate::whatsapp_link::protocol_store::WorkspaceRoot> {
        match &self.profile {
            ProfileGuard::Workspace(profile) => profile.whatsapp_root(),
            ProfileGuard::Preview { .. } => None,
        }
    }

    fn start(
        directory: &Path,
        profile: ProfileGuard,
        media_available: bool,
        mut model: Model,
        activity_zone: fn() -> activity_time::SystemZone,
    ) -> Result<(Self, Model), OpenError> {
        let workspace = profile.is_workspace();
        let mut random = [0; 16];
        getrandom::fill(&mut random)
            .map_err(|_| OpenError("Could not initialize independent message request keys."))?;
        profile.verify(directory)?;
        let app = LocalApplication::start(directory.to_owned()).map_err(|_| {
            if workspace {
                OpenError("Could not open the local workspace database.")
            } else {
                OpenError("Could not open the SQLite text preview.")
            }
        })?;
        profile.verify(directory)?;
        let mut session = Self {
            app,
            profile,
            controls: chat_controls::ChatControls::default(),
            #[cfg(target_os = "linux")]
            closed_inbound: closed_inbound::ClosedInbound::default(),
            #[cfg(target_os = "linux")]
            closed_outbound: closed_outbound::ClosedOutbound::default(),
            #[cfg(target_os = "linux")]
            whatsapp_chats: HashMap::new(),
            #[cfg(target_os = "linux")]
            whatsapp_draft_badges: whatsapp_text::DraftBadges::default(),
            #[cfg(target_os = "linux")]
            whatsapp_recent_write: None,
            archive: archive::Archive::default(),
            favourites: favourites::Favourites::default(),
            forward_text: forward_text::ForwardDialog::new(u128::from_be_bytes(random)),
            forward_batch: forward_batch::BatchForward::default(),
            queued_text_editor: queued_text_editor::QueuedTextEditor::default(),
            queued_cancel: queued_cancel_panel::QueuedCancelPanel::default(),
            local_chat_rename: local_chat_rename::RenamePanel::default(),
            local_reactions: local_reactions::LocalReactions::default(),
            reaction_view: local_reactions::ViewEpoch::default(),
            workspace_message_pin: workspace_message_pin::WorkspacePinUi::default(),
            workspace_pin_editor: workspace_pin_set::WorkspacePinEditor::default(),
            groups: groups::Groups::default(),
            new_chats: new_chat::NewChats::default(),
            activity_zone: activity_zone(),
            chats: BTreeMap::new(),
            phases: HashMap::new(),
            image_rows: HashSet::new(),
            #[cfg(target_os = "linux")]
            link_preview_rows: HashSet::new(),
            #[cfg(target_os = "linux")]
            group_mention_view: None,
            #[cfg(target_os = "linux")]
            group_mention_rows: HashSet::new(),
            media: media::Media::default(),
            pdf_tray: pdf_tray::PdfTray::default(),
            message_stars: message_stars::MessageStars::default(),
            message_info: message_info::Inspector::default(),
            starred_rail: message_stars::rail::StarredRail::default(),
            media_available,
            media_request_scope: u128::from_be_bytes(random),
            media_uncertain: BTreeMap::new(),
            drafts: draft_editor::DraftEditor::new(u128::from_be_bytes(random)),
            reading: reading_position::ReadingPositions::default(),
            broken: false,
            search: search::Search::default(),
            navigation: search::Navigation::default(),
            #[cfg(target_os = "linux")]
            linked_find: linked_find::FindPanel::default(),
            #[cfg(target_os = "linux")]
            linked_send_review: linked_send_review::Panel::default(),
        };
        if !workspace {
            for (index, chat) in model.chats.iter_mut().enumerate() {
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
                    .map_err(|_| {
                        OpenError("Could not prepare the preview's sample conversations.")
                    })?;
                let rows = session
                    .app
                    .page(id, None, PAGE_LIMIT)
                    .and_then(Ticket::wait)
                    .map_err(|_| {
                        OpenError("Could not load the preview's saved message history.")
                    })?;
                session.replace_rows(chat, rows);
                if index < draft_editor::INITIAL_LIMIT {
                    let draft = session
                        .app
                        .draft(id)
                        .and_then(Ticket::wait)
                        .map_err(|_| OpenError("Could not load the preview's saved drafts."))?;
                    session.drafts.initialize(chat, draft);
                }
                session.chats.insert(chat.id, ChatSync::default());
            }
        }
        session
            .initialize_groups(&mut model)
            .map_err(|_| OpenError("Could not load saved local groups."))?;
        let direct_ready = session.initialize_local_chats(&mut model);
        #[cfg(target_os = "linux")]
        if workspace {
            session
                .initialize_whatsapp_chats(&mut model)
                .map_err(|_| OpenError("Could not read this workspace’s saved WhatsApp chats."))?;
        }
        let archive_ready = session.initialize_archive(&mut model);
        if workspace && !(direct_ready && archive_ready) {
            return Err(OpenError(
                "Could not read saved workspace chats. No sample chats were created.",
            ));
        }
        session
            .controls
            .initialize(&session.app, &mut model)
            .map_err(|_| OpenError("Could not load the preview's saved chat preferences."))?;
        #[cfg(target_os = "linux")]
        if workspace {
            session.restore_whatsapp_chat(&mut model);
        }
        Ok((session, model))
    }

    pub(crate) fn is_whatsapp_group(&self, chat: u64) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.whatsapp_chats
                .get(&chat)
                .is_some_and(|route| route.group)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = chat;
            false
        }
    }

    pub(crate) fn is_whatsapp_chat(&self, chat: u64) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.whatsapp_chat_scope(chat).is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = chat;
            false
        }
    }

    pub(crate) fn is_workspace(&self) -> bool {
        self.profile.is_workspace()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn pdf_input_root(&self) -> Option<pdf_input::PdfRoot> {
        match &self.profile {
            ProfileGuard::Workspace(workspace) => workspace.pdf_input_root(),
            ProfileGuard::Preview { .. } => None,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn pdf_copy_root(&self) -> Option<wasabi_backend::local_documents::PdfCopyRoot> {
        match &self.profile {
            ProfileGuard::Workspace(workspace) => workspace.pdf_copy_root(),
            ProfileGuard::Preview { .. } => None,
        }
    }

    fn replace_rows(&mut self, chat: &mut Chat, rows: Vec<Row>) {
        #[cfg(target_os = "linux")]
        if self.group_mention_view == Some(chat.id) {
            self.group_mention_rows.clear();
        }
        for old in &chat.messages {
            self.phases.remove(&old.id);
            self.image_rows.remove(&old.id);
            #[cfg(target_os = "linux")]
            self.link_preview_rows.remove(&old.id);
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

    fn replace_latest_page(&mut self, chat: &mut Chat, page: LatestPage) {
        let LatestPage {
            rows,
            preview_ids,
            #[cfg(target_os = "linux")]
            mention_ids,
        } = page;
        self.replace_rows(chat, rows);
        #[cfg(target_os = "linux")]
        if self.group_mention_view == Some(chat.id) {
            self.group_mention_rows.extend(
                mention_ids
                    .into_iter()
                    .filter_map(|id| u64::try_from(id).ok()),
            );
        }
        #[cfg(target_os = "linux")]
        self.link_preview_rows.extend(
            preview_ids
                .into_iter()
                .filter_map(|id| u64::try_from(id).ok()),
        );
        #[cfg(not(target_os = "linux"))]
        let _ = preview_ids;
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn set_group_mention_view(&mut self, chat: Option<u64>) {
        if self.group_mention_view == chat {
            return;
        }
        self.group_mention_view = chat;
        self.group_mention_rows.clear();
        if let Some(state) = chat.and_then(|id| self.chats.get_mut(&id)) {
            // If this chat already has an ordinary page, request the
            // scoped presence bits only now that its timeline is open.
            state.refresh = true;
        }
    }

    pub(crate) fn has_saved_group_mention(&self, chat: u64, id: u64) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.group_mention_view == Some(chat)
                && self.group_mention_rows.contains(&id)
                && self
                    .whatsapp_compose_route(chat)
                    .is_some_and(|route| route.group)
                && self.archive_contains(chat, false)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (chat, id);
            false
        }
    }

    pub(crate) fn has_saved_link_preview(&self, id: u64) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.link_preview_rows.contains(&id)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = id;
            false
        }
    }

    pub(crate) fn is_image(&self, id: u64) -> bool {
        self.image_rows.contains(&id) || self.context_is_image(id)
    }

    fn displayed_delivery(&self, id: u64) -> Option<Delivery> {
        // A terminal marker from either owned page is not masked by an
        // older cached context for the same local row ID.
        let context = self.context_phase(id);
        let latest = self.phases.get(&id).copied();
        if context == Some(Delivery::CanceledLocally) || latest == Some(Delivery::CanceledLocally) {
            Some(Delivery::CanceledLocally)
        } else {
            context.or(latest)
        }
    }

    pub(crate) fn is_linked_bubble_text(&self, chat: u64, row: &crate::model::Message) -> bool {
        self.is_whatsapp_chat(chat)
            && !row.revoked_on_whatsapp
            && !row.is_linked_poll()
            && matches!(
                self.displayed_delivery(row.id),
                Some(
                    Delivery::WhatsAppReceived
                        | Delivery::WhatsAppGroupReceived
                        | Delivery::WhatsAppSubmissionUnknown
                        | Delivery::WhatsAppSubmitted
                        | Delivery::WhatsAppNotStarted
                        | Delivery::WhatsAppSent
                        | Delivery::WhatsAppDelivered
                        | Delivery::WhatsAppRead
                        | Delivery::WhatsAppSelfEcho
                        | Delivery::WhatsAppOtherDevice
                )
            )
    }

    pub(crate) fn uses_linked_clipboard_policy(&self, chat: u64, id: u64) -> bool {
        // The route may be absent from the native cache while a row already
        // carries linked provenance (including a durable preview on another
        // platform). Don't fall back to copying painted text in that gap.
        let linked = |phase: Delivery| {
            !matches!(
                phase,
                Delivery::Queued
                    | Delivery::Leased
                    | Delivery::RetryScheduled
                    | Delivery::Uncertain
                    | Delivery::Confirmed
                    | Delivery::Rejected
                    | Delivery::Received
                    | Delivery::CanceledLocally
            )
        };
        self.is_whatsapp_chat(chat)
            || self.phases.get(&id).copied().is_some_and(linked)
            || self.context_phase(id).is_some_and(linked)
    }

    pub(crate) fn is_own_device_history(&self, id: u64) -> bool {
        self.displayed_delivery(id) == Some(Delivery::WhatsAppOtherDevice)
    }

    pub(crate) fn is_linked_incoming_text(&self, id: u64) -> bool {
        self.displayed_delivery(id) == Some(Delivery::WhatsAppReceived)
    }

    pub(crate) fn linked_group_sender_candidate(&self, row: &crate::model::Message) -> bool {
        !row.mine
            && !row.revoked_on_whatsapp
            && !row.edited_on_whatsapp
            && self.displayed_delivery(row.id) == Some(Delivery::WhatsAppGroupReceived)
    }

    pub(crate) fn linked_reaction_details_candidate(&self, row: &crate::model::Message) -> bool {
        !row.mine
            && !row.revoked_on_whatsapp
            && !row.edited_on_whatsapp
            && !row.is_linked_poll()
            && !self.is_linked_location(row.id)
            && row.linked_reactions.iter().any(|count| *count > 0)
            && matches!(
                self.displayed_delivery(row.id),
                Some(Delivery::WhatsAppReceived | Delivery::WhatsAppGroupReceived)
            )
    }

    pub(crate) fn can_linked_reply(&self, row: &crate::model::Message) -> bool {
        !row.revoked_on_whatsapp
            && !row.edited_on_whatsapp
            && (self.is_linked_incoming_text(row.id)
                || (row.linked_group_reply
                    && self.displayed_delivery(row.id) == Some(Delivery::WhatsAppGroupReceived)))
    }

    pub(crate) fn is_linked_own_text(&self, id: u64) -> bool {
        matches!(
            self.displayed_delivery(id),
            Some(Delivery::WhatsAppSent | Delivery::WhatsAppDelivered | Delivery::WhatsAppRead)
        )
    }

    pub(crate) fn linked_intact_own_direct_text(
        &self,
        chat: u64,
        row: &crate::model::Message,
    ) -> bool {
        row.mine
            && !row.revoked_on_whatsapp
            && !row.edited_on_whatsapp
            && !row.edited
            && !row.forwarded_locally
            && row.reply_to.is_none()
            && row.linked_quote.is_none()
            && !row.is_linked_poll()
            && !self.is_whatsapp_group(chat)
            && self.is_linked_own_text(row.id)
    }

    pub(crate) fn linked_own_copy_candidate(&self, chat: u64, row: &crate::model::Message) -> bool {
        self.linked_intact_own_direct_text(chat, row)
            && !row.text.is_empty()
            && !self.is_image(row.id)
            && !self.is_linked_attachment(row.id)
            && !self.is_linked_location(row.id)
            && !self.has_saved_link_preview(row.id)
    }

    pub(crate) fn linked_intact_own_group_text(
        &self,
        chat: u64,
        row: &crate::model::Message,
    ) -> bool {
        row.mine
            && self.is_whatsapp_group(chat)
            && self.displayed_delivery(row.id) == Some(Delivery::WhatsAppSent)
            && !row.revoked_on_whatsapp
            && !row.edited_on_whatsapp
            && !row.edited
            && !row.forwarded_locally
            && row.reply_to.is_none()
            && row.linked_quote.is_none()
            && !row.is_linked_poll()
            && !self.is_linked_location(row.id)
            && !self.is_linked_attachment(row.id)
    }

    pub(crate) fn linked_own_actions(
        &self,
        chat: u64,
        row: &crate::model::Message,
    ) -> (bool, bool) {
        #[cfg(target_os = "linux")]
        if row.mine
            && !row.revoked_on_whatsapp
            && self.is_linked_own_text(row.id)
            && let (Some(created), Some(now)) = (row.created_ms, now_millis())
        {
            use wasabi_backend::whatsapp_text::own_mutations::Kind;
            let group = self.is_whatsapp_group(chat);
            return (
                !group && row.reply_to.is_none() && Kind::Edit.permits(created, now),
                (!group || self.displayed_delivery(row.id) == Some(Delivery::WhatsAppSent))
                    && Kind::DeleteForEveryone.permits(created, now),
            );
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (chat, row);
        (false, false)
    }

    pub(crate) fn group_receipt_info_available(
        &self,
        chat: u64,
        row: &crate::model::Message,
    ) -> bool {
        row.mine
            && !row.revoked_on_whatsapp
            && self.is_whatsapp_group(chat)
            && self.displayed_delivery(row.id) == Some(Delivery::WhatsAppSent)
    }

    pub(crate) fn is_linked_location(&self, id: u64) -> bool {
        matches!(
            self.displayed_delivery(id),
            Some(Delivery::WhatsAppLocationReceived | Delivery::WhatsAppGroupLocationReceived)
        )
    }

    pub(crate) fn is_linked_attachment(&self, id: u64) -> bool {
        matches!(
            self.displayed_delivery(id),
            Some(Delivery::WhatsAppMediaReceived | Delivery::WhatsAppGroupMediaReceived)
        )
    }

    pub(crate) fn is_canceled_locally(&self, id: u64) -> bool {
        self.displayed_delivery(id) == Some(Delivery::CanceledLocally)
    }

    pub(crate) fn status(&self, id: u64) -> Option<&'static str> {
        Some(match self.displayed_delivery(id)? {
            Delivery::Received => "Recorded locally",
            Delivery::WhatsAppReceived
            | Delivery::WhatsAppGroupReceived
            | Delivery::WhatsAppLocationReceived
            | Delivery::WhatsAppGroupLocationReceived => "Received on WhatsApp",
            Delivery::WhatsAppSubmissionUnknown => "WhatsApp send status unknown",
            Delivery::WhatsAppSubmitted => "Handed to WhatsApp connection",
            Delivery::WhatsAppNotStarted => "Not submitted to WhatsApp",
            Delivery::WhatsAppSent => "Sent",
            Delivery::WhatsAppDelivered => "Delivered",
            Delivery::WhatsAppRead => "Read",
            Delivery::WhatsAppSelfEcho => "Observed on your WhatsApp account",
            Delivery::WhatsAppOtherDevice => "Observed from another linked device",
            Delivery::WhatsAppMediaReceived | Delivery::WhatsAppGroupMediaReceived => {
                "WhatsApp attachment"
            }
            Delivery::WhatsAppPollReceived | Delivery::WhatsAppGroupPollReceived => {
                "Read-only WhatsApp poll"
            }
            Delivery::Queued => "Queued locally",
            Delivery::Leased => "Claimed in store",
            Delivery::RetryScheduled => "Retry recorded",
            Delivery::Uncertain => "Needs review",
            Delivery::Confirmed => "Marked confirmed in store",
            Delivery::Rejected => "Marked rejected in store",
            Delivery::CanceledLocally => "Canceled locally",
        })
    }

    pub(crate) fn status_in_chat(&self, chat: u64, id: u64) -> Option<&'static str> {
        if self.is_whatsapp_group(chat)
            && self.displayed_delivery(id) == Some(Delivery::WhatsAppSent)
        {
            return Some("Acknowledged by WhatsApp");
        }
        self.status(id)
    }

    pub(crate) fn queued_mutation_open(&self) -> bool {
        self.queued_edit_dialog_open() || self.queued_cancel_dialog_open()
    }

    pub(crate) fn scoped_editor_open(&self) -> bool {
        self.pdf_tray_open()
            || self.workspace_forward_batch_open()
            || self.message_info_open()
            || self.queued_mutation_open()
            || self.rename_dialog_open()
            || self.local_reaction_open()
            || self.workspace_pin_set_open()
    }

    fn mark_queued_text_cache_dirty(&mut self, chat: u64) {
        if let Some(state) = self.chats.get_mut(&chat) {
            state.queued_text_dirty = true;
            // Discard only the older read response, never accepted Store work
            // or an unrelated composer reveal. Next read follows on the FIFO.
            state.read = None;
            self.search.invalidate_after_text_write(Instant::now());
            self.invalidate_workspace_pin(chat);
        }
    }

    fn refresh_queued_text_history(&mut self, chat: u64) {
        if let Some(state) = self.chats.get_mut(&chat) {
            state.queued_text_dirty = false;
        }
        self.refresh(chat);
    }

    pub(crate) fn locked(&self, chat: u64) -> bool {
        !self.is_whatsapp_chat(chat) && self.drafts.locked(chat)
    }
    pub(crate) fn submitting(&self) -> bool {
        self.groups.writing()
            || self.controls.applying()
            || self.drafts.pending()
            || self.local_chat_create_pending()
    }
    pub(crate) fn can_queue(&self, chat: u64) -> bool {
        !self.broken && !self.is_whatsapp_chat(chat) && self.drafts.can_queue(chat)
    }
    pub(crate) fn unsaved_chat(&self, model: &Model) -> Option<u64> {
        self.drafts
            .unsaved_chat(model, |chat| !self.is_whatsapp_chat(chat))
            .or_else(|| self.media_uncertain.keys().next().copied())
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
            .or_else(|| {
                self.archived_locally(chat)
                    .then_some("Archived locally · Delivery off")
            })
    }

    pub(crate) fn draft_controls(&mut self, ui: &mut eframe::egui::Ui, model: &mut Model) {
        let Some(id) = model
            .active_id()
            .filter(|&chat| !self.is_whatsapp_chat(chat))
        else {
            return;
        };
        if let Some(notice) = self.drafts.notice(model.selected()) {
            ui.label(notice);
        }
        if let Some(saved) = self.drafts.conflicting_draft(id) {
            let summary = if saved.text.is_empty() {
                if saved.reply_to.is_some() {
                    "(quote only)"
                } else {
                    "(empty)"
                }
                .to_owned()
            } else {
                saved
                    .text
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(72)
                    .collect()
            };
            ui.label(eframe::egui::RichText::new(format!("Saved version: {summary}")).weak());
            ui.horizontal_wrapped(|ui| {
                if ui.button("Keep my draft").clicked() {
                    self.drafts
                        .resolve(model.selected_mut(), false, Instant::now());
                    ui.ctx().request_repaint();
                }
                if ui.button("Use saved draft").clicked() {
                    self.drafts
                        .resolve(model.selected_mut(), true, Instant::now());
                    crate::composer::reset_editor(ui.ctx(), id);
                    ui.ctx().request_repaint();
                }
            });
        } else if !self.broken
            && self.drafts.retry_available(id)
            && ui
                .button(self.drafts.retry_label(model.selected()))
                .clicked()
        {
            self.drafts.retry(model.selected(), Instant::now());
            ui.ctx().request_repaint();
        }
    }

    pub(crate) fn chat_preferences_menu(
        &mut self,
        ui: &mut eframe::egui::Ui,
        model: &Model,
        anchor: &eframe::egui::Response,
        ordinary_visible: bool,
    ) {
        let Some(chat) = model.active_chat() else {
            return;
        };
        let availability = chat_controls::MenuAvailability {
            disabled: self.broken,
            gallery: self.can_open_media_dialog(ui.ctx()),
            rename: self.may_rename_chat(ui.ctx(), model, ordinary_visible),
            saved_pdfs: self.may_open_pdf_tray(ui.ctx(), model, ordinary_visible),
            #[cfg(target_os = "linux")]
            saved_send_status: self.can_review_saved_sends(ui.ctx(), model, ordinary_visible),
        };
        match self
            .controls
            .menu(&self.app, ui, chat.id, anchor, availability)
        {
            Some(chat_controls::ChatMenu::Gallery) => {
                self.open_gallery(ui.ctx(), chat.id, &chat.name)
            }
            Some(chat_controls::ChatMenu::Rename) => {
                self.begin_local_chat_rename(ui.ctx(), model, ordinary_visible)
            }
            Some(chat_controls::ChatMenu::SavedPdfs) => {
                self.begin_pdf_tray(ui.ctx(), model, ordinary_visible);
            }
            #[cfg(target_os = "linux")]
            Some(chat_controls::ChatMenu::SavedSendStatus) => {
                self.begin_saved_send_review(ui.ctx(), model, ordinary_visible);
            }
            None => {}
        }
    }
    pub(crate) fn uncertain_key(&self, chat: u64) -> Option<&str> {
        self.drafts
            .uncertain_key(chat)
            .or_else(|| self.media_uncertain.get(&chat).map(String::as_str))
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
        if let Some(chat) = model.active_chat().filter(|chat| self.can_queue(chat.id)) {
            self.drafts.request_queue(chat);
        }
    }

    /// Only enqueues bounded worker commands and polls in a UI frame. A
    /// successful consume is projected by refreshing authoritative history.
    pub(crate) fn poll(&mut self, model: &mut Model, flush_drafts: bool) -> (Vec<u64>, bool) {
        #[cfg(target_os = "linux")]
        let closed_diagnostic_pending = self.closed_inbound.poll() | self.poll_closed_outbound();
        #[cfg(not(target_os = "linux"))]
        let closed_diagnostic_pending = false;
        self.activity_zone.refresh(Instant::now());
        self.retain_media_chat(model.active_id());
        #[cfg(target_os = "linux")]
        let local = {
            let linked = &self.whatsapp_chats;
            move |chat| !linked.contains_key(&chat)
        };
        #[cfg(not(target_os = "linux"))]
        let local = |_| true;
        let progress = self.drafts.poll(
            &self.app,
            model,
            Instant::now(),
            flush_drafts,
            self.broken,
            local,
        );
        self.broken |= progress.worker_stopped;
        let reset = progress.reset;
        for (id, row) in progress.queued {
            let state = self.chats.entry(id).or_default();
            self.controls.mark_inbox_dirty();
            self.controls.refresh_summary(id);
            state.reveal = Some(row);
            state.refresh = true;
            state.notice = Some("Saved locally. Refreshing history…");
        }
        let mut pages = Vec::new();
        let mut repaint = self.poll_groups(model) | self.poll_local_chats(model) | progress.again;
        let active = model.active_id();
        let hide_latest_reveal = active
            .is_some_and(|chat| self.context_chat(chat).is_some() || self.history_pending(chat));
        for (&id, state) in &mut self.chats {
            if let Some(result) = state.read.as_ref().and_then(LatestRead::poll) {
                state.read = None;
                match result {
                    Ok(rows) => {
                        pages.push((id, rows));
                        if !state.refresh {
                            if let Some(row_id) = state.reveal.take()
                                && active == Some(id)
                                && !hide_latest_reveal
                            {
                                model.jump_to = Some(row_id);
                            }
                            state.notice = None;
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
                #[cfg(target_os = "linux")]
                let page = if let Some(route) = self.whatsapp_chats.get(&id) {
                    self.app
                        .whatsapp_page_with_previews(
                            wasabi_backend::whatsapp_text::compose_drafts::Route {
                                conversation: id as i64,
                                account: route.account,
                                peer: route.peer,
                                group: route.group,
                            },
                            PAGE_LIMIT,
                            active == Some(id) && self.group_mention_view == Some(id),
                        )
                        .map(LatestRead::Linked)
                } else {
                    self.app
                        .page(id as i64, None, PAGE_LIMIT)
                        .map(LatestRead::Plain)
                };
                #[cfg(not(target_os = "linux"))]
                let page = self
                    .app
                    .page(id as i64, None, PAGE_LIMIT)
                    .map(LatestRead::Plain);
                match page {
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
            repaint |= state.read.is_some() || state.refresh && !self.broken;
        }
        for (id, page) in pages {
            if let Some(chat) = model.chats.iter_mut().find(|chat| chat.id == id) {
                let latest_changed = chat.messages.last().map(|old| old.id)
                    != page.rows.first().map(|row| row.id as u64);
                self.replace_latest_page(chat, page);
                if latest_changed && self.controls.is_favourite(id) {
                    // Text and PNG history refreshes share this committed
                    // path; both can change a Favourites page sort key.
                    self.controls.refresh_summary(id);
                }
            }
        }
        let preferences = self.controls.poll(&self.app, model);
        let archive = self.poll_archive(model);
        let favourites = self.poll_favourites(model);
        (
            reset,
            repaint || preferences || archive || favourites || closed_diagnostic_pending,
        )
    }

    pub(crate) fn activity_clock(&self) -> activity_time::FrameClock<'_> {
        self.activity_zone.now()
    }

    /// Read once during profile open, before the first rendered frame.
    pub(crate) fn initial_desktop_preferences(&self) -> Result<DesktopPreferences, OpenError> {
        self.app
            .desktop_preferences()
            .and_then(Ticket::wait)
            .map_err(|_| OpenError("Could not load the profile's desktop settings."))
    }

    pub(crate) fn save_desktop_preferences(
        &self,
        expected: DesktopPreferenceVersion,
        change: DesktopPreferenceChange,
    ) -> Result<Ticket<DesktopPreferenceOutcome>, Error> {
        self.app.update_desktop_preferences(expected, change)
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
    let mine = !matches!(
        row.delivery,
        Delivery::Received
            | Delivery::WhatsAppReceived
            | Delivery::WhatsAppGroupReceived
            | Delivery::WhatsAppMediaReceived
            | Delivery::WhatsAppGroupMediaReceived
            | Delivery::WhatsAppPollReceived
            | Delivery::WhatsAppGroupPollReceived
            | Delivery::WhatsAppLocationReceived
            | Delivery::WhatsAppGroupLocationReceived
    );
    #[cfg(target_os = "linux")]
    let linked_group_reply = row
        .group_author
        .as_ref()
        .is_some_and(|author| author.replyable);
    #[cfg(not(target_os = "linux"))]
    let linked_group_reply = false;
    let author = match row.delivery {
        Delivery::Received => "Local input".into(),
        Delivery::WhatsAppReceived
        | Delivery::WhatsAppMediaReceived
        | Delivery::WhatsAppPollReceived
        | Delivery::WhatsAppLocationReceived => "WhatsApp".into(),
        Delivery::WhatsAppGroupReceived
        | Delivery::WhatsAppGroupMediaReceived
        | Delivery::WhatsAppGroupPollReceived
        | Delivery::WhatsAppGroupLocationReceived => {
            #[cfg(target_os = "linux")]
            if let Some(author) = row.group_author {
                let code = u32::from_be_bytes(
                    author.actor[..4]
                        .try_into()
                        .expect("fixed author fingerprint"),
                );
                let label = author.label.as_deref().unwrap_or("Participant");
                format!("{label} · {code:08X}")
            } else {
                "Group participant".into()
            }
            #[cfg(not(target_os = "linux"))]
            {
                "Group participant".into()
            }
        }
        _ => "You".into(),
    };
    #[cfg(target_os = "linux")]
    let text = match row.received_media {
        Some(attachment) => {
            let kind = attachment.declared.kind.label();
            let mut caption = if let Some(n) = attachment.declared.byte_size {
                format!("{kind} · {n} bytes reported")
            } else {
                kind.to_owned()
            };
            if let Some(seconds) = attachment.declared.duration_seconds {
                use std::fmt::Write as _;
                let _ = write!(
                    &mut caption,
                    " · {}:{:02} reported",
                    seconds / 60,
                    seconds % 60
                );
            }
            if attachment.has_caption {
                caption.push('\n');
                caption.push_str(&row.body);
            }
            caption
        }
        None => row.body,
    };
    #[cfg(not(target_os = "linux"))]
    let text = row.body;
    Message {
        id,
        author,
        text,
        mine,
        day: format!("{} · UTC", civil_date(seconds / 86_400)),
        time: format!("{hours:02}:{minutes:02}"),
        created_ms: Some(row.created_ms),
        forwarded_locally: row.forwarded_locally,
        starred: false,
        // SQLite rows get only Store truth. The sample `edited` flag and
        // separate JSON mode retain their existing behavior.
        edited: row.edited_locally,
        reaction: None,
        #[cfg(target_os = "linux")]
        linked_quote: row.linked_quote.map(|quote| quote.body),
        #[cfg(not(target_os = "linux"))]
        linked_quote: None,
        linked_group_reply,
        #[cfg(target_os = "linux")]
        linked_poll: row.linked_poll,
        #[cfg(target_os = "linux")]
        linked_reactions: row.linked_reactions,
        #[cfg(not(target_os = "linux"))]
        linked_reactions: [0; 7],
        #[cfg(target_os = "linux")]
        edited_on_whatsapp: row.edited_on_whatsapp,
        #[cfg(not(target_os = "linux"))]
        edited_on_whatsapp: false,
        #[cfg(target_os = "linux")]
        revoked_on_whatsapp: row.revoked_on_whatsapp,
        #[cfg(not(target_os = "linux"))]
        revoked_on_whatsapp: false,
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
