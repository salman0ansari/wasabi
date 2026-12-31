//! The window: link screen, inbox and thread.
//!
//! `Wasabi` is the whole state; `view` draws it and handlers change it.
//! Drawing never touches the database: reads run in the background and
//! their results are applied on the UI thread.

mod attach;
mod call;
mod chats;
mod compose;
mod contact;
mod emoji;
mod files;
pub(crate) mod float;
pub(crate) mod frame;
mod fuzzy;
mod gif;
mod history;
mod icons;
mod info;
mod interactive;
mod keys;
mod layout;
mod link;
// Each system has window buttons of its own; one of them is enough.
#[cfg(all(test, target_os = "linux"))]
mod look_tests;
mod media;
mod mention;
mod nav;
mod new_chat;
mod options;
mod photo;
mod picker;
mod plugins;
mod poll;
mod popup;
mod portrait;
mod prefs;
mod privacy;
mod profile;
mod prompt;
mod rt;
mod select;
mod share;
mod sidebar;
mod smiley;
mod sound_check;
mod storage;
mod theme;
mod thread;
mod updater;
mod updates;
mod vcard;
mod video;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use rune::{Cursor, Cx, El, GrowthSpec, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use tokio::sync::mpsc::UnboundedSender;

use crate::model::{
    ChatSummary, Kind, Link, MediaKey, Message, Status, format_pair_code, phone_digits,
};
use crate::notify;
use crate::paths::Paths;
use crate::settings::Settings;
use crate::store::{SearchHit, Store};
use crate::wa::{ChatAction, Command, Update};
pub(crate) use chats::InitialInbox;
use icons::{Icon, icon};
use rt::{BODY, SMALL, SharedString, Task, TextField, When, color, style};

/// Messages loaded per page when opening a chat or scrolling up.
const PAGE: usize = 60;

pub struct Wasabi {
    /// Reaches this state from any thread.
    app: rune::AppHandle<Wasabi>,
    /// The window's size when last drawn, in points.
    window: Cell<(f32, f32)>,
    maximized: Cell<bool>,
    release: updater::State,
    can_update: bool,
    reduced_motion: Cell<bool>,
    /// The window has the keyboard.
    focused: bool,
    keys: keys::Keys,
    calls: call::State,
    check: sound_check::Check,
    portraits: portrait::Portraits,
    /// Decoded photos and stickers, loaded the first time they're drawn.
    pictures: media::Pictures,
    /// The GIFs on screen.
    gifs: gif::Gifs,
    own_jid: Option<String>,
    /// Our WhatsApp name, as others see it.
    own_name: Option<String>,
    pub(crate) placement: frame::Placement,
    pending_save: Option<Task>,
    paths: Arc<Paths>,
    commands: UnboundedSender<Command>,
    link: Link,
    chats: Vec<ChatSummary>,
    /// Changes on unlink so delayed reads cannot repopulate the window.
    account_generation: u64,
    chats_refresh: rt::Refresh,
    thread_refresh: rt::Refresh,
    /// The chats the sidebar lists: the inbox or the archive.
    inbox: chats::Inbox,
    show_archived: bool,
    page: nav::Page,
    chat_filter: nav::Filter,
    more_filters: bool,
    selected: Option<String>,
    opening: Option<Task>,
    thread: Option<Thread>,
    viewer: Option<media::Viewer>,
    /// The profile photo showing full size.
    photo: Option<photo::PhotoView>,
    /// The Channels followed, listed on the Updates page.
    channels: Vec<ChatSummary>,
    updates: updates::Updates,
    status: Option<updates::StatusView>,
    active: Option<files::Active>,
    attachment: Option<attach::Draft>,
    once: Rc<std::collections::HashSet<MediaKey>>,
    video: Option<(MediaKey, tempfile::TempPath)>,
    /// First click on Unlink arms it; the second click unlinks.
    unlink_armed: bool,
    composer: TextField,
    smileys: smiley::Smileys,
    /// Unsent text per chat, as last saved; ahead of the stored copy.
    drafts: std::collections::HashMap<String, String>,
    /// Bumped per keystroke, so only the last pause saves a draft.
    draft_seq: u64,
    settings: Settings,
    /// Where the Settings page is, and what it has asked WhatsApp.
    prefs: prefs::State,
    has_tray: bool,
    phone: PhoneLink,
    opener: notify::Opener,
    /// The small window of a call, once there is one.
    float: Option<float::Float>,
    /// The message the next one sent replies to.
    replying_to: Option<Message>,
    /// Our message being edited in the message box.
    editing: Option<Message>,
    /// Something that went wrong, shown above the message box.
    problem: Option<SharedString>,
    search: Search,
    new_chat: new_chat::State,
    /// Selected result in the search sidebar.
    highlight: Option<i64>,
    arrival: Option<(i64, std::time::Instant)>,
    /// The message just jumped to, tinted for a moment.
    flash: Option<i64>,
    popup: Option<popup::Popup>,
    /// Selecting messages in the open chat.
    selecting: Option<select::Selection>,
    /// Starred messages, newest first, for the Starred page.
    starred: Rc<Vec<SearchHit>>,
    /// The Calls page.
    history: history::Calls,
    /// The storage manager in Settings.
    manager: storage::Manager,
    mentions: mention::Mentions,
    info: info::InfoPanel,
    poll_form: Option<poll::PollForm>,
    /// A template, list or buttons message being written.
    compose_form: Option<compose::ComposeForm>,
    prompt: Option<prompt::Prompt>,
    /// Business messages: the open list and what was just pressed.
    interactive: interactive::State,
    shared: vcard::State,
    plugins: plugins::PluginsView,
    /// Messages hidden by a plugin that the user chose to see.
    revealed: std::collections::HashSet<i64>,
    picker: Picker,
    emoji_tabs: emoji::EmojiTabs,
    /// The chat we told we're typing in, and when.
    typing: Option<(String, std::time::Instant)>,
    typing_seq: u64,
    /// Text wasabi put in the message box itself: not typing.
    set_by_us: Option<String>,
}

/// The overlay for picking a chat or a command.
struct Picker {
    mode: Option<PickerMode>,
    filter: TextField,
    /// The filter, trimmed and in lower case.
    query: String,
}

impl Default for Picker {
    fn default() -> Self {
        Picker {
            mode: None,
            filter: TextField::new("picker", "Type to filter"),
            query: String::new(),
        }
    }
}

enum PickerMode {
    /// Where to forward the messages in these rows, oldest first.
    Forward(Vec<i64>),
    /// Ctrl+K: commands and chats.
    Palette,
    /// An emoji, for a reaction or the message box.
    Emoji(emoji::EmojiTarget),
    /// Someone to add to this group.
    AddMember(String),
    /// Someone to ring into the call with this number.
    AddToCall(u64),
    /// The chats this plugin may see and send to.
    PluginScope(String),
    /// Contacts to share with a chat.
    Contacts(share::Sharing),
}

/// One choice in the picker.
enum Choice {
    Command(String, PaletteCommand),
    Chat { jid: String, name: String },
}

#[derive(Clone, Copy)]
enum PaletteCommand {
    Pick(crate::media::Pick),
    Record,
    Search,
    SearchChat,
    CreatePoll,
    Plugins,
    /// The plugin command at this place in the list.
    Plugin(usize),
    /// The plugin panel at this place in the list.
    PluginPanel(usize),
    NewGroup,
    JoinGroup,
    /// A link to a call, with video or not.
    CallLink(bool),
    GroupInfo,
    Rename,
    Describe,
    AddMember,
    InviteLink,
    LeaveGroup,
    ToggleArchive,
    ToggleCloseToTray,
    Preview(crate::settings::Preview),
    Chat(crate::wa::ChatAction),
    Starred,
    Calls,
    SelectMessages,
}

/// The sidebar search: what's typed and what it found.
struct Search {
    input: TextField,
    query: SharedString,
    hits: Rc<Vec<SearchHit>>,
    /// Older messages may match too.
    more: bool,
    /// Nothing has been found yet for what's typed now.
    pending: bool,
    contacts: Vec<crate::store::Member>,
    /// Search only this chat: its jid and name.
    scope: Option<(String, SharedString)>,
    /// The search under way, or the wait before it. The next one replaces it,
    /// see `Wasabi::stop_search`.
    task: Option<Task>,
}

impl Default for Search {
    fn default() -> Self {
        Search {
            input: TextField::new("search", "Search or start new chat"),
            query: "".into(),
            hits: Rc::default(),
            more: false,
            pending: false,
            contacts: Vec::new(),
            scope: None,
            task: None,
        }
    }
}

/// Linking by phone number instead of the QR code.
struct PhoneLink {
    /// Showing the phone-number form instead of the QR code.
    active: bool,
    input: TextField,
    waiting: bool,
    /// Invalid number, the code to enter, or why there is none.
    result: Option<Result<String, String>>,
}

impl Default for PhoneLink {
    fn default() -> Self {
        PhoneLink {
            active: false,
            input: TextField::new("phone", "Phone number with country code"),
            waiting: false,
            result: None,
        }
    }
}

struct Thread {
    jid: String,
    name: SharedString,
    messages: Rc<Vec<Message>>,
    /// Scrolled to the newest message, so new ones scroll into view.
    at_bottom: bool,
    quote_jump: Option<Task>,
    loading_older: bool,
    reached_start: bool,
    phone: Option<Task>,
    asked: bool,
    /// The chat's version when its messages were last read; None reloads.
    version: Option<(i64, i64)>,
    /// The message pinned in this chat, shown in a bar under the header.
    pinned: Option<crate::store::PinnedMessage>,
    /// When the security code changed here, oldest first.
    security: Vec<i64>,
}

/// The element key of the open chat's scrolling list. It differs per chat,
/// so a newly opened chat starts at its newest message.
fn thread_key(jid: &str) -> String {
    format!("thread-{jid}")
}

/// The element key of a message's row in the thread.
fn message_key(row: i64) -> String {
    format!("m{row}")
}

/// Where background work runs.
fn background() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(6)
            .thread_name("ui-work")
            .enable_time()
            .build()
            .expect("a runtime for background work")
    })
}

impl Wasabi {
    pub fn new(
        app: rune::AppHandle<Wasabi>,
        paths: Paths,
        commands: UnboundedSender<Command>,
        mut updates: UnboundedReceiver<Update>,
        inbox: InitialInbox,
        settings: Settings,
        opener: notify::Opener,
    ) -> Self {
        // Apply updates from the WhatsApp thread on the UI thread, in order.
        let handle = app.clone();
        background().spawn(async move {
            while let Some(first) = updates.next().await {
                // Coalesce a burst (e.g. history sync) into one refresh.
                let mut batch = vec![first];
                while let Ok(more) = updates.try_recv() {
                    batch.push(more);
                }
                handle.update_if(move |this, tx| this.apply(batch, tx));
            }
        });

        theme::apply(theme::load(
            settings.dark_mode,
            settings.theme_preset.as_deref(),
        ));
        prefs::apply(&settings);
        let mut this = Self::empty(app, paths, commands, settings, opener);
        this.watch_config();
        this.start_updater();
        inbox.show(&mut this);
        this
    }

    fn empty(
        app: rune::AppHandle<Wasabi>,
        paths: Paths,
        commands: UnboundedSender<Command>,
        settings: Settings,
        opener: notify::Opener,
    ) -> Self {
        Wasabi {
            app,
            window: Cell::new((1360., 920.)),
            maximized: Cell::new(false),
            release: updater::State::Idle,
            can_update: false,
            reduced_motion: Cell::new(false),
            focused: false,
            keys: keys::Keys::load(&[]),
            calls: Default::default(),
            check: Default::default(),
            portraits: Default::default(),
            pictures: Default::default(),
            gifs: Default::default(),
            own_jid: None,
            own_name: None,
            placement: frame::Placement::load(),
            pending_save: None,
            paths: Arc::new(paths),
            commands,
            link: Link::Starting,
            chats: Vec::new(),
            account_generation: 0,
            chats_refresh: Default::default(),
            thread_refresh: Default::default(),
            inbox: Default::default(),
            show_archived: false,
            page: Default::default(),
            chat_filter: Default::default(),
            more_filters: false,
            selected: None,
            opening: None,
            thread: None,
            viewer: None,
            photo: None,
            channels: Vec::new(),
            updates: Default::default(),
            status: None,
            active: None,
            attachment: None,
            once: Default::default(),
            video: None,
            unlink_armed: false,
            composer: TextField::new("composer", "Type a message").multiline(),
            smileys: Default::default(),
            drafts: Default::default(),
            draft_seq: 0,
            settings,
            prefs: Default::default(),
            has_tray: false,
            phone: Default::default(),
            opener,
            float: None,
            replying_to: None,
            editing: None,
            problem: None,
            search: Default::default(),
            new_chat: Default::default(),
            highlight: None,
            arrival: None,
            flash: None,
            popup: None,
            selecting: None,
            starred: Rc::default(),
            history: Default::default(),
            manager: Default::default(),
            mentions: Default::default(),
            info: Default::default(),
            poll_form: None,
            compose_form: None,
            prompt: None,
            interactive: Default::default(),
            shared: Default::default(),
            plugins: Default::default(),
            revealed: Default::default(),
            picker: Default::default(),
            emoji_tabs: Default::default(),
            typing: None,
            typing_seq: 0,
            set_by_us: None,
        }
    }

    /// Every text field there is right now.
    fn fields(&mut self) -> Vec<&mut TextField> {
        let mut fields = vec![
            &mut self.composer,
            &mut self.search.input,
            &mut self.new_chat.filter,
            &mut self.picker.filter,
            &mut self.phone.input,
            &mut self.info.contact.filter,
            &mut self.prefs.search,
            &mut self.prefs.profile.input,
        ];
        if let Some(form) = &mut self.poll_form {
            fields.extend(form.fields());
        }
        if let Some(form) = &mut self.compose_form {
            fields.extend(form.fields());
        }
        if let Some(prompt) = &mut self.prompt {
            fields.push(&mut prompt.input);
        }
        fields.extend(self.plugins.fields());
        fields
    }

    /// Runs every turn: tell the app about text fields that changed.
    /// Returns whether anything did.
    pub fn poll(&mut self, _now: f64, tx: &mut Tx) -> bool {
        let mut changed = Vec::new();
        for field in self.fields() {
            if field.edit.text != field.seen {
                field.seen = field.edit.text.clone();
                changed.push((field.key, field.seen.clone()));
            }
        }
        let any = !changed.is_empty();
        self.interactive.keep_for(self.selected.as_deref());
        self.shared.keep_for(self.selected.as_deref());
        for (key, text) in changed {
            self.field_changed(key, text, tx);
        }
        any
    }

    /// A field's text changed, by typing or from code.
    fn field_changed(&mut self, key: &'static str, text: String, tx: &mut Tx) {
        match key {
            "composer" => self.composer_changed(text, tx),
            "search" => self.run_search(text.into()),
            new_chat::FILTER => self.filter_new_chat(),
            "picker" => self.picker.query = text.trim().to_lowercase(),
            // Forms read their fields when sent.
            _ => {}
        }
    }

    /// Enter in a field with something in it. `text` is trimmed.
    fn field_submitted(&mut self, key: &'static str, text: String, tx: &mut Tx) {
        match key {
            "composer" => {
                if !self.pick_on_enter(&text, tx) {
                    self.set_by_us = Some(String::new());
                    self.composer.set("");
                    self.send(text, tx);
                }
            }
            "phone" => self.request_pair_code(&text),
            // Enter takes the first match.
            "picker" => {
                self.picker.query = text.to_lowercase();
                if matches!(self.picker.mode, Some(PickerMode::Emoji(_))) {
                    if let Some(emoji) = self.first_emoji() {
                        self.choose_emoji(emoji, tx);
                    }
                } else if let Some(choice) = self.choices().into_iter().next() {
                    self.choose(choice, tx);
                }
            }
            "search" | "settings-search" | new_chat::FILTER => {}
            "settings-edit" => self.save_profile_field(tx),
            _ if self.prompt.is_some() => self.answer(tx),
            _ if self.poll_form.is_some() => self.poll_submitted(key, tx),
            _ if self.composing() => self.compose_submitted(key, tx),
            _ => self.plugin_field_submitted(key, text, tx),
        }
    }

    /// Put the cursor where typing goes: the message box, or nowhere.
    fn focus_main(&self, tx: &mut Tx) {
        // A message box under a call would take keys unseen.
        let hidden = self.call_screen_open();
        if self.selected.is_some() && self.selecting.is_none() && !hidden {
            tx.focus_when_shown(self.composer.key, false);
        } else {
            tx.blur();
        }
    }

    pub fn view(&self, cx: &mut Cx<Wasabi>) -> El {
        let (width, height) = cx.window_size();
        self.window.set((width, height));
        self.maximized.set(cx.is_maximized());
        self.follow_system(cx.system_dark());
        let reduced = self.settings.reduce_motion || cx.system_reduced_motion();
        cx.reduced_motion(reduced);
        media::set_animate(self.settings.animate_stickers && !reduced);
        if self.reduced_motion.replace(reduced) && !reduced {
            self.app.update_if(|this, _| {
                this.start_gifs();
                false
            });
        }
        // Named, or Rune takes one screen for another and slides its parts over.
        // A call put away sits above the app, which gets what is left.
        let bar = self.call_bar(width);
        let under = self.call_bar_height();
        self.window.set((width, height - under));
        let body = match &self.link {
            Link::Pairing { qr } => self.render_link(qr.clone()).key("link"),
            Link::Starting if self.chats.is_empty() => {
                centered(muted("Connecting to WhatsApp…")).key("connecting")
            }
            _ => self.render_main().key("home"),
        };
        self.window.set((width, height));
        let body = match bar {
            Some(bar) => col().key("with-call").child(bar).child(body),
            None => body,
        };
        let overlay = match &self.picker.mode {
            Some(PickerMode::Emoji(_)) => Some(self.emoji_panel()),
            Some(_) => Some(self.render_picker()),
            None => None,
        };
        let layers = [
            self.viewer.as_ref().map(|v| v.render(self)),
            // Above the viewer, whose bar opens menus too.
            self.popup_layer(),
            self.render_status(),
            overlay,
            self.poll_form_view(),
            self.compose_view(),
            self.prompt_view(),
            self.list_dialog_view(),
            self.contacts_dialog_view(),
            self.photo_layer(),
            self.call_card(width, height),
        ];
        el().key("root")
            .size(width, height)
            .fill(color(theme::bg()))
            .when(!self.maximized.get(), |d| {
                d.border(1., color(theme::border()))
            })
            .child(body)
            .children(
                self.call_screen(width, height)
                    .map(|screen| screen.absolute(0., 0.)),
            )
            .child(self.controls())
            .children(
                layers
                    .into_iter()
                    .flatten()
                    .map(|layer| el().absolute(0., 0.).size(width, height).child(layer)),
            )
            .children(frame::edges(!self.maximized.get()))
    }

    /// The colour behind an open chat.
    fn chat_background(&self) -> u32 {
        let own = self.selected_chat().and_then(|c| c.background);
        own.unwrap_or(self.settings.chat_colour)
            .shade(theme::is_dark())
            .unwrap_or_else(theme::bg)
    }

    fn render_main(&self) -> El {
        let (width, height) = self.window.get();
        let l = layout::Layout::new(width, self.placement.inbox, self.placement.info);
        let panel = self.panel_layer(&l);
        let docked = panel.is_some() && !l.overlay;
        let space = width - layout::RAIL - l.inbox - if docked { l.info } else { 0. };
        let main = el()
            .key("main")
            .size(space, height)
            .clip_soft(0.)
            .on_drop_files(|s: &mut Wasabi, paths, tx| s.drop_files(paths.to_vec(), tx))
            .when(self.thread.is_some(), |d| {
                d.fill(color(self.chat_background()))
            })
            .when(self.thread.is_some() && self.settings.wallpaper, |d| {
                d.child(
                    layout::wallpaper(space, height)
                        .key("chat-wallpaper")
                        .absolute(0., 0.),
                )
            })
            .child(self.render_thread(space).key(if self.thread.is_some() {
                "conversation"
            } else {
                "empty-thread"
            }));
        row()
            .size(width, height)
            .child(self.rail().key("rail"))
            .child(self.render_sidebar(l.inbox))
            .child(main)
            .children(panel)
            .child(self.divider(layout::Divider::Inbox, layout::RAIL + l.inbox))
            .when(docked, |d| {
                d.child(self.divider(layout::Divider::Info, width - l.info))
            })
    }
}

/// A read-only connection of the UI's, reused: opening one parses the whole
/// schema, and reads come with every change from WhatsApp. Kept with the
/// file it was opened on, so a database replaced after unlinking is reopened.
struct Reader {
    path: std::path::PathBuf,
    /// Which file it was opened on, see [`file_id`].
    file: (u64, u64),
    store: Store,
}
type Slot = std::sync::Mutex<Option<Reader>>;
static READER: Slot = Slot::new(None);
/// A full inbox read can take longer than a frame. Leave the foreground
/// reader free for opening a conversation and paging through its history.
static INBOX: Slot = Slot::new(None);
/// Searching reads far more than anything else, so it has a connection of its
/// own: a chat opens at once while a search is still running.
static SEARCHER: Slot = Slot::new(None);
/// Ends what [`SEARCHER`] is reading.
static STOP_SEARCHER: std::sync::Mutex<Option<rusqlite::InterruptHandle>> =
    std::sync::Mutex::new(None);

/// End the search that is running, if one is. One that hasn't started yet
/// isn't touched.
fn stop_reading_aside() {
    let stop = STOP_SEARCHER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(stop) = &*stop {
        stop.interrupt();
    }
}

/// Run a read on the UI's connection. A missing database (nothing linked yet)
/// reads as empty.
fn read<T: Default>(
    paths: &Paths,
    f: impl FnOnce(&Store) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    read_on(&READER, paths, f)
}

/// [`read`], out of the way of the other reads.
fn read_aside<T: Default>(
    paths: &Paths,
    f: impl FnOnce(&Store) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    read_on(&SEARCHER, paths, f)
}

fn read_on<T: Default>(
    slot: &Slot,
    paths: &Paths,
    f: impl FnOnce(&Store) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let Ok(file) = std::fs::metadata(&paths.app_db) else {
        return Ok(T::default());
    };
    let id = file_id(&file);
    let mut reader = slot.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(&*reader, Some(r) if r.path == paths.app_db && r.file == id) {
        *reader = Some(Reader {
            path: paths.app_db.clone(),
            file: id,
            store: Store::open_read(&paths.app_db)?,
        });
        if std::ptr::eq(slot, &SEARCHER) {
            let stop = reader.as_ref().map(|r| r.store.stopper());
            *STOP_SEARCHER.lock().unwrap_or_else(|e| e.into_inner()) = stop;
        }
    }
    let Some(Reader { store, .. }) = reader.as_ref() else {
        return Ok(T::default());
    };
    // The WhatsApp thread migrates the schema; until then there's nothing to read.
    if !store.is_ready()? {
        return Ok(T::default());
    }
    f(store).inspect_err(|e| {
        if !crate::store::was_stopped(e) {
            log::error!("read failed: {e:#}");
        }
    })
}

/// Tells a database from one made in its place.
#[cfg(unix)]
fn file_id(file: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (file.dev(), file.ino())
}

/// Windows won't delete an open file, so the readers are closed before the
/// database is (see [`close_readers`]) and this need not tell much apart.
#[cfg(windows)]
fn file_id(file: &std::fs::Metadata) -> (u64, u64) {
    use std::os::windows::fs::MetadataExt;
    (file.creation_time(), 0)
}

/// Let go of the database, for it to be deleted.
#[cfg(windows)]
pub(crate) fn close_readers() {
    for slot in [&READER, &INBOX, &SEARCHER] {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn centered(child: El) -> El {
    col().w_full().h_full().center().child(child)
}

fn muted(label: impl Into<String>) -> El {
    text(label.into()).font(BODY).color(color(theme::muted()))
}

fn local(ts: i64) -> chrono::DateTime<chrono::Local> {
    chrono::DateTime::from_timestamp(ts, 0)
        .unwrap_or_default()
        .with_timezone(&chrono::Local)
}

fn day(ts: i64) -> chrono::NaiveDate {
    local(ts).date_naive()
}

/// The time of day as the clock setting has it.
fn short_clock(ts: i64) -> String {
    local(ts).format(clock_format()).to_string()
}

fn clock_format() -> &'static str {
    if prefs::clock_24h() {
        "%H:%M"
    } else {
        "%-I:%M %P"
    }
}

fn short_time(ts: i64) -> String {
    let today = chrono::Local::now().date_naive();
    let d = day(ts);
    match today.signed_duration_since(d).num_days() {
        0 => short_clock(ts),
        1 => "Yesterday".into(),
        2..=6 => local(ts).format("%A").to_string(),
        _ => local(ts).format("%d/%m/%y").to_string(),
    }
}

fn day_label(ts: i64) -> String {
    let today = chrono::Local::now().date_naive();
    match today.signed_duration_since(day(ts)).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => local(ts).format("%A, %-d %B %Y").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlink_drops_account_state_without_saving_a_draft() {
        let spec = rune::AppSpec::without_init("test", (800., 600.), |_: &Wasabi, _| el());
        let app = rune::App::new_with(spec, || unreachable!());
        let (commands, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let paths = Paths {
            account: root.join("account"),
            wa_db: root.join("whatsapp.db"),
            app_db: root.join("wasabi.db"),
            root,
        };
        let mut state = Wasabi::empty(
            app.handle(),
            paths,
            commands,
            Settings::default(),
            futures::channel::mpsc::unbounded().0,
        );
        state.selected = Some("chat".into());
        state.composer.set("unsaved");
        state.drafts.insert("chat".into(), "private".into());
        state.search.input.set("search");
        state.search.scope = Some(("chat".into(), "name".into()));
        state.revealed.insert(10);
        state.own_name = Some("first account".into());
        let generation = state.account_generation;
        assert!(state.chats_refresh.begin());
        assert!(state.apply(vec![Update::Wiped], &mut Tx::default()));
        assert_ne!(state.account_generation, generation);
        assert!(state.chats_refresh.begin());
        assert!(state.selected.is_none() && state.own_name.is_none());
        assert!(state.composer.text().is_empty() && state.drafts.is_empty());
        assert!(state.search.input.text().is_empty() && state.search.scope.is_none());
        assert!(state.revealed.is_empty());
        assert!(rx.try_recv().is_err());
    }

    /// Unlinking, with the window still holding its connection.
    #[test]
    fn an_open_database_can_be_wiped() {
        let dir = tempfile::tempdir().unwrap();
        let account = dir.path().join("account");
        std::fs::create_dir(&account).unwrap();
        let paths = Paths {
            wa_db: account.join("whatsapp.db"),
            app_db: account.join("wasabi.db"),
            account,
            root: dir.path().to_owned(),
        };
        drop(Store::open(&paths.app_db).unwrap());
        read(&paths, |_| Ok(())).unwrap();
        read_aside(&paths, |_| Ok(())).unwrap();
        read_on(&INBOX, &paths, |_| Ok(())).unwrap();
        crate::wa::wipe(&paths).unwrap();
        assert!(!paths.account.exists());
    }
}
