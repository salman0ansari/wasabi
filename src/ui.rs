//! The window: link screen, inbox and thread.
//!
//! Rendering never touches the database. Reads run on GPUI's background
//! executor, and results are applied on the UI thread.

mod attach;
mod emoji;
mod files;
pub(crate) mod frame;
mod fuzzy;
mod info;
mod layout;
mod media;
mod mention;
mod motion;
mod nav;
mod plugins;
mod poll;
mod popup;
mod portrait;
mod prefs;
mod prompt;
mod select;

use std::rc::Rc;
use std::sync::Arc;

use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{
    Context, Entity, Focusable, FollowMode, Hsla, IntoElement, ListAlignment, ListState, Render,
    SharedString, Subscription, WeakEntity, Window, canvas, div, fill, list, point, prelude::*, px,
    rgb, rgba, size, uniform_list,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::input::{self, Changed, PastedImage, Submitted, TextInput};
use crate::model::{
    ChatSummary, Kind, Link, MediaKey, Message, Status, format_pair_code, phone_digits,
};
use crate::notify;
use crate::paths::Paths;
use crate::settings::Settings;
use crate::store::{SearchHit, Store};
use crate::wa::{ChatAction, Command, Update};

/// Messages loaded per page when opening a chat or scrolling up.
const PAGE: usize = 60;

mod theme;
mod updates;

use gpui_kit_assets::IconName as Icon;
gpui_kit_assets::icon_assets!(pub(crate) Icons, [
    ChevronDown, MessageCircleMore, CircleDashed, Phone, Users, Star, Archive, Puzzle, Settings,
    CircleUserRound, Search, ListFilter, Video, EllipsisVertical, FaceSlightlySmiling,
    Mic, Paperclip, SendHorizontal, X, Minus, Square, Copy, ChevronRight, ArrowLeft,
    Bell, Pencil, Pin, Moon, Sun, Check, CheckCheck, Image, FileText, Sticker,
    ChartColumn, BellOff, Reply, Download, Play, Pause, UserRound, LogOut, Clock,
    Link, File, Music, Heart, Trash, Forward, Plus, Info, MessageSquare, CircleMinus
]);
fn icon(name: Icon, size: f32) -> gpui::Svg {
    gpui::svg()
        .path(name.path())
        .size(px(size))
        .flex_none()
        .text_color(rgb(theme::muted()))
}

pub struct Wasabi {
    motion: motion::Motion,
    portraits: Entity<portrait::Portraits>,
    own_jid: Option<String>,
    /// Our WhatsApp name, as others see it.
    own_name: Option<String>,
    pub(crate) placement: frame::Placement,
    resizing: Option<layout::Divider>,
    pending_save: Option<gpui::Task<()>>,
    paths: Arc<Paths>,
    commands: UnboundedSender<Command>,
    link: Link,
    chats: Vec<ChatSummary>,
    /// The chats the sidebar lists: the inbox or the archive. Shared with
    /// the list renderer; cloning the Rc is free.
    inbox: Rc<Vec<ChatSummary>>,
    /// Which list the inbox shows, so moves animate only within one list.
    inbox_view: (nav::Page, bool, nav::Filter),
    show_archived: bool,
    page: nav::Page,
    chat_filter: nav::Filter,
    more_filters: bool,
    selected: Option<String>,
    thread: Option<Thread>,
    viewer: Option<media::Viewer>,
    /// The Channels followed, listed on the Updates page.
    channels: Vec<ChatSummary>,
    updates: updates::Updates,
    status: Option<updates::StatusView>,
    active: Option<files::Active>,
    attachment: Option<attach::Draft>,
    once: Rc<std::collections::HashSet<crate::model::MediaKey>>,
    video: Option<(MediaKey, tempfile::NamedTempFile)>,
    /// First click on Unlink arms it; the second click unlinks.
    unlink_armed: bool,
    font: SharedString,
    /// Colour emoji fonts to try before the system's own fallback.
    emoji_fonts: Option<gpui::FontFallbacks>,
    composer: Entity<TextInput>,
    _composer_sub: Subscription,
    _draft_sub: Subscription,
    _paste_sub: Subscription,
    /// Unsent text per chat, as last saved; ahead of the stored copy.
    drafts: std::collections::HashMap<String, String>,
    /// Bumped per keystroke, so only the last pause saves a draft.
    draft_seq: u64,
    settings: Settings,
    has_tray: bool,
    phone: PhoneLink,
    opener: notify::Opener,
    /// The message the next one sent replies to.
    replying_to: Option<Message>,
    /// Our message being edited in the message box.
    editing: Option<Message>,
    /// Something that went wrong, shown above the message box.
    problem: Option<SharedString>,
    search: Search,
    /// Selected result in the search sidebar.
    highlight: Option<i64>,
    popup: Option<popup::Popup>,
    /// Selecting messages in the open chat.
    selecting: Option<select::Selection>,
    /// Starred messages, newest first, for the Starred page.
    starred: Rc<Vec<SearchHit>>,
    mentions: mention::Mentions,
    info: info::InfoPanel,
    poll_form: Option<poll::PollForm>,
    prompt: Option<prompt::Prompt>,
    plugins: plugins::PluginsView,
    /// Messages hidden by a plugin that the user chose to see.
    revealed: std::collections::HashSet<i64>,
    /// Open the add-member picker for this group at the next render.
    add_member_later: Option<String>,
    focus_prompt: bool,
    /// Which poll form field to focus at the next render: 0 question, 1 options.
    focus_poll: Option<u8>,
    picker: Picker,
    emoji_tabs: emoji::EmojiTabs,
    focus: gpui::FocusHandle,
    /// Where focus goes once the picker has done its job.
    focus_search: bool,
    focus_composer: bool,
    /// Give the window itself focus at the next render, for a screen with no
    /// field of its own, so Escape and shortcuts reach it.
    focus_window: bool,
    /// The chat we told we're typing in, and when.
    typing: Option<(String, std::time::Instant)>,
    typing_seq: u64,
    /// Text wasabi put in the message box itself: not typing.
    set_by_us: Option<String>,
}

/// The overlay for picking a chat or a command.
struct Picker {
    mode: Option<PickerMode>,
    filter: Entity<TextInput>,
    _subs: [Subscription; 2],
    query: String,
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
    /// The chats this plugin may see and send to.
    PluginScope(String),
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
    SelectMessages,
}

gpui::actions!(
    wasabi,
    [
        OpenPalette,
        Cancel,
        FocusSearch,
        NextChat,
        PreviousChat,
        ArchiveChat,
        MuteChat,
        MarkUnread,
        PinChat,
    ]
);

/// App-wide shortcuts, from the keymap file over the defaults. Call once
/// at startup.
/// Run a plugin's command from its shortcut.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = wasabi, no_json)]
pub struct RunPluginCommand {
    plugin: String,
    id: String,
}

/// Bind every shortcut again: text fields, the app's, and the running
/// plugins' commands. A plugin's suggested key never takes one already in
/// use; keymap.toml can give any command a key.
fn bind_all_keys(commands: &[crate::plugins::PluginCommand], cx: &mut gpui::App) {
    cx.clear_key_bindings();
    crate::input::bind_keys(cx);
    let taken = bind_keys(cx);
    let file = crate::keymap::read();
    let chosen = crate::keymap::plugin_keys(file.as_deref());
    let mut taken: std::collections::HashSet<String> = taken.into_iter().collect();
    let mut keys = Vec::new();
    for c in commands {
        let name = format!("plugin.{}.{}", c.plugin, c.id);
        let wanted = match chosen.get(&name) {
            Some(keys) => keys.clone(),
            None => c
                .shortcut
                .iter()
                .filter(|k| !taken.contains(k.trim()))
                .cloned()
                .collect(),
        };
        for key in wanted {
            let key = key.trim().to_owned();
            let action = RunPluginCommand {
                plugin: c.plugin.clone(),
                id: c.id.clone(),
            };
            match gpui::KeyBinding::load(&key, Box::new(action), None, false, None, cx) {
                Ok(binding) => {
                    taken.insert(key);
                    keys.push(binding);
                }
                Err(e) => log::warn!("keymap: bad key \"{key}\" for {name}: {e}"),
            }
        }
    }
    cx.bind_keys(keys);
}

/// Bind the app's own shortcuts; returns the keys used.
pub fn bind_keys(cx: &mut gpui::App) -> Vec<String> {
    let (bindings, problems) = crate::keymap::resolve(crate::keymap::read().as_deref());
    for problem in problems {
        log::warn!("keymap: {problem}");
    }
    let mut keys = Vec::new();
    let mut used = Vec::new();
    for (action, key) in bindings {
        let action: Box<dyn gpui::Action> = match action {
            "palette" => Box::new(OpenPalette),
            "cancel" => Box::new(Cancel),
            "search" => Box::new(FocusSearch),
            "next_chat" => Box::new(NextChat),
            "previous_chat" => Box::new(PreviousChat),
            "archive_chat" => Box::new(ArchiveChat),
            "mute_chat" => Box::new(MuteChat),
            "mark_unread" => Box::new(MarkUnread),
            "pin_chat" => Box::new(PinChat),
            other => {
                log::warn!("keymap: no action \"{other}\"");
                continue;
            }
        };
        match gpui::KeyBinding::load(&key, action, None, false, None, cx) {
            Ok(binding) => {
                keys.push(binding);
                used.push(key);
            }
            Err(e) => log::warn!("keymap: bad key \"{key}\": {e}"),
        }
    }
    cx.bind_keys(keys);
    used
}

/// The sidebar search: what's typed and what it found.
struct Search {
    input: Entity<TextInput>,
    _sub: Subscription,
    query: SharedString,
    hits: Rc<Vec<SearchHit>>,
    contacts: Vec<crate::store::Member>,
    /// Search only this chat: its jid and name.
    scope: Option<(String, SharedString)>,
    /// Bumped per query, so a slow, stale search can't replace newer results.
    seq: u64,
}

/// Linking by phone number instead of the QR code.
struct PhoneLink {
    /// Showing the phone-number form instead of the QR code.
    active: bool,
    input: Entity<TextInput>,
    _sub: Subscription,
    waiting: bool,
    /// Invalid number, the code to enter, or why there is none.
    result: Option<Result<String, String>>,
}

struct Thread {
    jid: String,
    name: SharedString,
    /// Shared with the list renderer; cloning the Rc is free.
    messages: Rc<Vec<Message>>,
    list: ListState,
    quote_jump: Option<gpui::Task<()>>,
    loading_older: bool,
    reached_start: bool,
    phone: Option<gpui::Task<()>>,
    asked: bool,
    /// The chat's version when its messages were last read; None reloads.
    version: Option<(i64, i64)>,
    /// The message pinned in this chat, shown in a bar under the header.
    pinned: Option<crate::store::PinnedMessage>,
}

impl Wasabi {
    pub fn new(
        paths: Paths,
        commands: UnboundedSender<Command>,
        mut updates: UnboundedReceiver<Update>,
        settings: Settings,
        has_tray: bool,
        opener: notify::Opener,
        cx: &mut Context<Self>,
    ) -> Self {
        // Apply updates from the WhatsApp thread on the UI thread, in order.
        cx.spawn(async move |this, cx| {
            while let Some(first) = updates.next().await {
                // Coalesce a burst (e.g. history sync) into one refresh.
                let mut batch = vec![first];
                while let Ok(more) = updates.try_recv() {
                    batch.push(more);
                }
                if this.update(cx, |this, cx| this.apply(batch, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        theme::apply(theme::load(settings.dark_mode));
        Self::watch_config(cx);
        let colors = input_colors();
        let composer = cx.new(|cx| TextInput::new("Type a message", colors, cx).multiline());
        let phone_input = cx.new(|cx| {
            TextInput::new("Phone number with country code", colors, cx).keep_text_on_submit()
        });
        let phone_sub = cx.subscribe(&phone_input, |this: &mut Self, _, Submitted(text), cx| {
            this.request_pair_code(text, cx);
        });
        let composer_sub = cx.subscribe(&composer, |this: &mut Self, _, Submitted(text), cx| {
            if !this.pick_on_enter(text, cx) {
                this.send(text.clone(), cx);
            }
        });
        let draft_sub = cx.subscribe(&composer, |this: &mut Self, _, Changed(text), cx| {
            this.composer_changed(text.to_string(), cx);
        });
        let paste_sub = cx.subscribe(&composer, |this: &mut Self, _, PastedImage(image), cx| {
            this.paste_image(image, cx);
        });
        let search_input = cx.new(|cx| TextInput::new("Search or start new chat", colors, cx));
        let picker_filter = cx.new(|cx| TextInput::new("Type to filter", colors, cx));
        let picker_subs = [
            cx.subscribe(&picker_filter, |this: &mut Self, _, Changed(text), cx| {
                this.picker.query = text.trim().to_lowercase();
                cx.notify();
            }),
            // Enter takes the first match.
            // The input may have cleared itself first; go by what was entered.
            cx.subscribe(&picker_filter, |this: &mut Self, _, Submitted(text), cx| {
                this.picker.query = text.trim().to_lowercase();
                if matches!(this.picker.mode, Some(PickerMode::Emoji(_))) {
                    if let Some(emoji) = this.first_emoji() {
                        this.choose_emoji(emoji, cx);
                    }
                    return;
                }
                if let Some(choice) = this.choices().into_iter().next() {
                    this.choose(choice, cx);
                }
            }),
        ];
        let search_sub = cx.subscribe(&search_input, |this: &mut Self, _, Changed(text), cx| {
            this.run_search(text.clone(), cx);
        });

        let portraits = cx.new(|_| portrait::Portraits::default());
        cx.observe(&portraits, |_, _, cx| cx.notify()).detach();
        let mut this = Wasabi {
            motion: Default::default(),
            portraits,
            own_jid: None,
            own_name: None,
            placement: frame::Placement::load(),
            resizing: None,
            pending_save: None,
            paths: Arc::new(paths),
            commands,
            link: Link::Starting,
            chats: Vec::new(),
            inbox: Rc::default(),
            inbox_view: Default::default(),
            show_archived: false,
            page: Default::default(),
            chat_filter: Default::default(),
            more_filters: false,
            selected: None,
            thread: None,
            viewer: None,
            channels: Vec::new(),
            updates: Default::default(),
            status: None,
            active: None,
            attachment: None,
            once: Default::default(),
            video: None,
            unlink_armed: false,
            font: ui_font(cx),
            emoji_fonts: emoji_fonts(cx),
            composer,
            _composer_sub: composer_sub,
            _draft_sub: draft_sub,
            _paste_sub: paste_sub,
            drafts: Default::default(),
            draft_seq: 0,
            settings,
            has_tray,
            phone: PhoneLink {
                active: false,
                input: phone_input,
                _sub: phone_sub,
                waiting: false,
                result: None,
            },
            opener,
            replying_to: None,
            editing: None,
            problem: None,
            search: Search {
                input: search_input,
                _sub: search_sub,
                query: SharedString::default(),
                hits: Rc::default(),
                contacts: Vec::new(),
                scope: None,
                seq: 0,
            },
            highlight: None,
            popup: None,
            selecting: None,
            starred: Rc::default(),
            mentions: Default::default(),
            info: Default::default(),
            poll_form: None,
            prompt: None,
            plugins: Default::default(),
            revealed: Default::default(),
            add_member_later: None,
            focus_prompt: false,
            focus_poll: None,
            picker: Picker {
                mode: None,
                filter: picker_filter,
                _subs: picker_subs,
                query: String::new(),
            },
            emoji_tabs: Default::default(),
            focus: cx.focus_handle(),
            focus_search: false,
            focus_composer: false,
            focus_window: false,
            typing: None,
            typing_seq: 0,
            set_by_us: None,
        };
        this.reload_chats(cx);
        this
    }

    fn apply(&mut self, batch: Vec<Update>, cx: &mut Context<Self>) {
        let mut data_changed = false;
        for update in batch {
            match update {
                Update::Link(link) => {
                    self.portraits
                        .update(cx, |p, cx| p.set_online(link == Link::Online, cx));
                    self.link = link;
                }
                Update::OnceAvailable(keys) => self.once = Rc::new(keys),
                Update::HistoryStored => {
                    if let Some(t) = self.thread.as_mut().filter(|t| t.reached_start) {
                        t.reached_start = false;
                        self.load_older(cx);
                    }
                }
                Update::DataChanged => data_changed = true,
                Update::Notify(notices) => self.notify(notices, cx),
                Update::Problem(problem) => self.problem = Some(problem.into()),
                Update::Invite(chat, link) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()));
                    self.show_invite(chat, link, cx);
                }
                Update::Open(chat) => self.open_chat(chat, cx),
                Update::PluginCommands(commands, panels) => {
                    bind_all_keys(&commands, cx);
                    self.plugins.commands = commands;
                    self.plugins.panels = panels;
                }
                Update::PluginPanel { plugin, panel } => self.show_plugin_panel(plugin, panel, cx),
                Update::PluginDraft(text) => {
                    if self.selected.is_some() && self.editing.is_none() {
                        self.set_by_us = Some(text.clone());
                        self.composer
                            .update(cx, |input, cx| input.replace(&text, cx));
                        self.focus_composer = true;
                    }
                }
                Update::PairCode(result) => {
                    self.phone.waiting = false;
                    self.phone.result = Some(result);
                }
                Update::Wiped => {
                    self.portraits.update(cx, |p, cx| p.clear(cx));
                    self.own_jid = None;
                    self.chats.clear();
                    self.info = Default::default();
                    self.motion.info = Default::default();
                    self.rebuild_inbox();
                    self.selected = None;
                    self.popup = None;
                    self.thread = None;
                    self.close_media();
                    self.unlink_armed = false;
                }
            }
        }
        if data_changed {
            if self.page == nav::Page::Starred {
                self.load_starred(cx);
            }
            self.reload_chats(cx);
            self.refresh_thread(cx);
            self.mentions_refresh(cx);
            self.load_info(cx);
        }
        cx.notify();
    }

    fn reload_chats(&mut self, cx: &mut Context<Self>) {
        let paths = self.paths.clone();
        cx.spawn(async move |this, cx| {
            let chats = cx
                .background_executor()
                .spawn(async move {
                    read(&paths, |s| {
                        Ok((
                            (
                                s.chats()?,
                                s.meta("own_pn")?.or(s.meta("own_lid")?),
                                s.meta("own_name")?,
                            ),
                            (s.channels()?, s.status_posters(updates::since())?),
                        ))
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                let ((chats, own, name), (channels, posters)) = chats.unwrap_or_default();
                (this.chats, this.own_jid, this.own_name) = (chats, own, name);
                this.channels = channels;
                this.updates.posters = posters;
                // The open chat may have been renamed, or named at last.
                if let Some(thread) = this.thread.as_mut()
                    && let Some(chat) = this
                        .chats
                        .iter()
                        .chain(&this.channels)
                        .find(|c| c.jid == thread.jid)
                    && thread.name != chat.name
                {
                    thread.name = chat.name.clone().into();
                }
                this.rebuild_inbox();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn rebuild_inbox(&mut self) {
        if self.page == nav::Page::Updates {
            self.inbox = Rc::new(self.channels.clone());
            return;
        }
        let archived = self.show_archived;
        let inbox: Vec<ChatSummary> = self
            .chats
            .iter()
            .filter(|c| c.archived == archived && self.chat_filter.matches(c))
            .cloned()
            .collect();
        let view = (self.page, archived, self.chat_filter);
        if view == self.inbox_view {
            self.motion.chats.reorder(&self.inbox, &inbox);
        } else {
            self.motion.chats = Default::default();
        }
        self.inbox_view = view;
        self.inbox = Rc::new(inbox);
    }

    fn toggle_archive(&mut self, cx: &mut Context<Self>) {
        self.navigate(nav::Page::Chats, !self.show_archived, cx);
    }

    pub fn open_chat(&mut self, jid: String, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(jid.as_str()) {
            return;
        }
        if updates::is_channel(&jid) {
            let _ = self
                .commands
                .send(Command::OpenChannel { chat: jid.clone() });
        }
        self.open_chat_at(jid, None, cx);
    }

    pub(super) fn close_chat(&mut self, cx: &mut Context<Self>) {
        // Keep what was typed in the chat we're leaving.
        if let Some(previous) = self.selected.clone()
            && self.editing.is_none()
        {
            let text = self.composer.read(cx).text();
            self.save_draft(&previous, &text);
        }
        self.selected = None;
        self.thread = None;
        self.selecting = None;
        self.motion.scrolling = None;
        self.motion.jump = Default::default();
        self.motion.messages = Default::default();
        self.popup = None;
        self.mentions = Default::default();
        self.info = Default::default();
        self.motion.info = Default::default();
        self.close_media();
        self.replying_to = None;
        self.editing = None;
        self.problem = None;
        self.highlight = None;
        self.draft_seq += 1;
        self.focus_window = true;
        cx.notify();
    }

    /// Open a chat at its newest message, or around `at` (row, time).
    fn open_chat_at(&mut self, jid: String, at: Option<(i64, i64)>, cx: &mut Context<Self>) {
        if self.selected.as_deref() != Some(jid.as_str()) {
            self.stop_typing();
        }
        if let Some((row, _)) = at
            && let Some(thread) = self.thread.as_mut().filter(|t| t.jid == jid)
            && let Some(ix) = media::visible_row(&thread.messages, row)
        {
            thread.quote_jump = None;
            self.highlight = Some(row);
            self.motion.scrolling = None;
            thread.list.scroll_to(gpui::ListOffset {
                item_ix: ix,
                offset_in_item: px(0.),
            });
            self.motion.messages.highlight(thread.messages[ix].row);
            cx.notify();
            return;
        }
        self.close_chat(cx);
        self.focus_window = false;
        self.highlight = at.map(|(row, _)| row);
        self.selected = Some(jid.clone());
        self.mentions_open(&jid, cx);
        self.restore_draft(&jid, cx);
        if self.chats.iter().any(|c| c.jid == jid && c.unread > 0) {
            let _ = self.commands.send(Command::MarkRead { chat: jid.clone() });
        }
        let paths = self.paths.clone();
        cx.spawn(async move |this, cx| {
            let chat = jid.clone();
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    read(&paths, |s| {
                        // Read before the messages, so a change in between
                        // only means one more reload.
                        let version = s.thread_version(&chat).ok();
                        let messages = match at {
                            None => s.messages(&chat, None, PAGE)?,
                            // Some context above the target, then on to the newest.
                            Some((row, ts)) => {
                                let mut m = s.messages(&chat, Some((ts, row)), 20)?;
                                m.extend(s.messages_from(&chat, (ts, row))?);
                                m
                            }
                        };
                        let pinned = s.pinned(&chat, chrono::Utc::now().timestamp())?;
                        Ok((s.chat_name(&chat)?, messages, version, pinned))
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                // The user may have moved on while this loaded.
                if this.selected.as_deref() != Some(jid.as_str()) {
                    return;
                }
                let (name, messages, version, pinned) = loaded.unwrap_or_default();
                let list = ListState::new(messages.len(), ListAlignment::Bottom, px(800.));
                list.set_follow_mode(FollowMode::Tail);
                if let Some((row, _)) = at
                    && let Some(ix) = media::visible_row(&messages, row)
                {
                    list.scroll_to(gpui::ListOffset {
                        item_ix: ix,
                        offset_in_item: px(0.),
                    });
                    this.motion.messages.highlight(messages[ix].row);
                }
                let weak = cx.entity().downgrade();
                list.set_scroll_handler(move |event, _window, cx| {
                    weak.update(cx, |this, cx| {
                        this.motion.scrolling = None;
                        if event.visible_range.start < 8 {
                            this.load_older(cx);
                        }
                        cx.notify();
                    })
                    .ok();
                });
                this.thread = Some(Thread {
                    reached_start: at.is_none() && messages.len() < PAGE,
                    jid,
                    name: name.into(),
                    messages: Rc::new(messages),
                    list,
                    quote_jump: None,
                    loading_older: false,
                    phone: None,
                    asked: false,
                    version,
                    pinned,
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn jump_to_quote(&mut self, reply: i64, cx: &mut Context<Self>) {
        let Some(thread) = &mut self.thread else {
            return;
        };
        let Some(first) = thread.messages.first() else {
            return;
        };
        let mut before = (first.ts, first.row);
        let jid = thread.jid.clone();
        let paths = self.paths.clone();
        // A new jump or a chat switch drops this task. Keep the current
        // thread, including unsent text, attachments and the info panel.
        thread.quote_jump = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    read(&paths, |s| {
                        let Some((row, ts)) = s.quoted_location(&jid, reply)? else {
                            return Ok(None);
                        };
                        let mut pages = Vec::new();
                        while (ts, row) < before {
                            let page = s.messages(&jid, Some(before), PAGE)?;
                            let Some(first) = page.first() else { break };
                            before = (first.ts, first.row);
                            pages.push(page);
                        }
                        Ok(Some((row, pages)))
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(thread) = &mut this.thread else {
                    return;
                };
                cx.notify();
                let Ok(Some((row, pages))) = result else {
                    this.problem = Some("Original message unavailable".into());
                    return;
                };
                if let Some(first) = thread.messages.first() {
                    // Scrolling may have loaded part of this range meanwhile.
                    let boundary = (first.ts, first.row);
                    let older: Vec<_> = pages
                        .into_iter()
                        .rev()
                        .flatten()
                        .take_while(|m| (m.ts, m.row) < boundary)
                        .collect();
                    if !older.is_empty() {
                        let count = older.len();
                        Rc::make_mut(&mut thread.messages).splice(0..0, older);
                        thread.list.splice(0..0, count);
                    }
                }
                if let Some(ix) = media::visible_row(&thread.messages, row) {
                    this.motion.scrolling = None;
                    thread.list.scroll_to(gpui::ListOffset {
                        item_ix: ix,
                        offset_in_item: px(0.),
                    });
                    this.motion.messages.highlight(thread.messages[ix].row);
                } else {
                    this.problem = Some("Original message unavailable".into());
                }
            })
            .ok();
        }));
    }

    /// Load the page before the oldest loaded message and insert it above,
    /// keeping the reader's position.
    fn load_older(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.thread.as_mut() else {
            return;
        };
        if thread.loading_older {
            return;
        }
        if thread.reached_start {
            if !thread.asked && self.link == Link::Online {
                self.ask_phone(cx);
            }
            return;
        }
        let Some(first) = thread.messages.first() else {
            return;
        };
        thread.loading_older = true;
        let before = (first.ts, first.row);
        let jid = thread.jid.clone();
        let paths = self.paths.clone();
        cx.spawn(async move |this, cx| {
            let chat = jid.clone();
            let older = cx
                .background_executor()
                .spawn(async move { read(&paths, |s| s.messages(&chat, Some(before), PAGE)) })
                .await
                .unwrap_or_default();
            this.update(cx, |this, cx| {
                let Some(thread) = this.thread.as_mut().filter(|t| t.jid == jid) else {
                    return;
                };
                thread.loading_older = false;
                if thread.messages.first().map(|m| (m.ts, m.row)) != Some(before) {
                    return;
                }
                if !older.is_empty() {
                    thread.phone = None;
                    thread.asked = false;
                }
                thread.reached_start = older.len() < PAGE;
                let n = older.len();
                log::debug!(
                    "loaded {n} older messages ({} in view)",
                    thread.messages.len() + n
                );
                Rc::make_mut(&mut thread.messages).splice(0..0, older);
                thread.list.splice(0..0, n);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A successful request only means the phone was asked. The page
    /// arrives later in a normal history sync. Never poll the phone.
    fn ask_phone(&mut self, cx: &mut Context<Self>) {
        let Some(t) = self.thread.as_mut() else {
            return;
        };
        if t.phone.is_some() || !t.reached_start || t.loading_older {
            return;
        }
        let Some(m) = t.messages.first() else { return };
        let (reply, ack) = tokio::sync::oneshot::channel();
        let _ = self.commands.send(Command::Older {
            chat: t.jid.clone(),
            id: m.msg_id.clone(),
            from_me: m.from_me,
            ts: m.ts,
            reply,
        });
        t.asked = true;
        t.phone = Some(cx.spawn(async move |this, cx| {
            let timer = cx
                .background_executor()
                .timer(std::time::Duration::from_secs(30));
            let sent = async {
                if ack.await == Ok(true) {
                    std::future::pending::<()>().await
                }
            };
            let _ = futures::future::select(Box::pin(sent), timer).await;
            this.update(cx, |this, cx| {
                if let Some(t) = &mut this.thread {
                    t.phone = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    /// Reload the open thread's loaded range plus anything newer, and tell
    /// the list only about rows that actually changed.
    fn refresh_thread(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.thread.as_ref() else {
            return;
        };
        let jid = thread.jid.clone();
        let from = thread.messages.first().map(|m| (m.ts, m.row));
        let known = thread.version;
        let paths = self.paths.clone();
        cx.spawn(async move |this, cx| {
            let chat = jid.clone();
            let fresh = cx
                .background_executor()
                .spawn(async move {
                    read(&paths, |s| {
                        // Most changes are to other chats: skip the reload.
                        let version = s.thread_version(&chat).ok();
                        if version.is_some() && version == known {
                            return Ok(None);
                        }
                        let messages = match from {
                            Some(from) => s.messages_from(&chat, from)?,
                            None => s.messages(&chat, None, PAGE)?,
                        };
                        let pinned = s.pinned(&chat, chrono::Utc::now().timestamp())?;
                        Ok(Some((messages, version, pinned)))
                    })
                })
                .await;
            let Ok(Some((fresh, version, pinned))) = fresh else {
                return;
            };
            this.update(cx, |this, cx| {
                let Some(thread) = this.thread.as_mut().filter(|t| t.jid == jid) else {
                    return;
                };
                if thread.messages.first().map(|m| (m.ts, m.row)) != from {
                    this.refresh_thread(cx);
                    return;
                }
                thread.version = version;
                if thread.pinned != pinned {
                    thread.pinned = pinned;
                    cx.notify();
                }
                let same = thread
                    .messages
                    .iter()
                    .zip(&fresh)
                    .take_while(|(a, b)| a == b)
                    .count();
                if same == thread.messages.len() && same == fresh.len() {
                    return;
                }
                if this.viewer.as_ref().is_some_and(|viewer| {
                    viewer.still_present(&thread.messages) && !viewer.still_present(&fresh)
                }) {
                    this.viewer = None;
                    this.focus_composer = true;
                }
                let removed = |key: &MediaKey| {
                    if !thread.messages.iter().any(|m| m.row == key.row) {
                        return false;
                    }
                    !fresh.iter().any(|m| {
                        m.row == key.row && m.kind != Kind::Deleted && m.media_key() == *key
                    })
                };
                if this.active.as_ref().is_some_and(|a| removed(&a.key)) {
                    this.active = None;
                }
                if this.video.as_ref().is_some_and(|(key, _)| removed(key)) {
                    this.video = None;
                }
                let old_len = thread.messages.len();
                // Only animate a genuinely new tail. Older pages, delivery
                // receipts and edits also refresh the message list.
                if thread.list.is_following_tail()
                    && let Some(last) = fresh.last()
                    && thread
                        .messages
                        .last()
                        .is_none_or(|m| (last.ts, last.row) > (m.ts, m.row))
                    && !thread.messages.iter().any(|m| m.row == last.row)
                    && fresh.len() <= old_len + 8
                {
                    this.motion.messages.arrive(last.row);
                }
                thread.messages = Rc::new(fresh);
                thread
                    .list
                    .splice(same..old_len, thread.messages.len() - same);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn send(&mut self, text: String, cx: &mut Context<Self>) {
        if let Some(chat) = self.selected.clone() {
            if matches!(self.attachment, Some(attach::Draft::Ready { .. })) {
                self.send_attachment(Some(text), cx);
                return;
            }
            self.attachment = None;
            // The message itself ends "typing" on the other side.
            self.typing = None;
            // Replying means the chat has been read.
            let _ = self.commands.send(Command::MarkRead { chat: chat.clone() });
            self.problem = None;
            let text = self.mentions_encode(text);
            if let Some(m) = self.editing.take() {
                if Some(text.as_str()) != m.body.as_deref() {
                    let _ = self.commands.send(Command::Edit { row: m.row, text });
                }
                self.restore_draft(&chat, cx);
                return;
            }
            self.save_draft(&chat, "");
            let reply_to = self.replying_to.take().map(|m| m.row);
            let _ = self.commands.send(Command::SendText {
                chat,
                text,
                reply_to,
            });
        }
    }

    fn start_reply(&mut self, message: Message, window: &mut Window, cx: &mut Context<Self>) {
        if self.attachment.is_some() {
            return;
        }
        self.leave_edit(cx);
        self.replying_to = Some(message);
        self.composer.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn run_search(&mut self, query: SharedString, cx: &mut Context<Self>) {
        self.search.seq += 1;
        let seq = self.search.seq;
        self.search.query = query.clone();
        self.search.contacts.clear();
        if query.trim().is_empty() {
            self.search.hits = Rc::default();
            cx.notify();
            return;
        }
        let paths = self.paths.clone();
        let scope = self.search.scope.as_ref().map(|(jid, _)| jid.clone());
        cx.spawn(async move |this, cx| {
            let hits = cx
                .background_executor()
                .spawn(async move {
                    read(&paths, |s| {
                        let contacts = if scope.is_none() {
                            s.new_contacts(&query, 20)?
                        } else {
                            Vec::new()
                        };
                        Ok((s.search(&query, scope.as_deref(), 100)?, contacts))
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                if this.search.seq != seq {
                    return;
                }
                match hits {
                    Ok((hits, contacts)) => {
                        this.search.hits = Rc::new(hits);
                        this.search.contacts = contacts;
                    }
                    Err(e) => log::warn!("search failed: {e:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.scope = None;
        self.search
            .input
            .update(cx, |input, cx| input.set_text("", window, cx));
        cx.notify();
    }

    /// Search only the open chat (or with `None`, every chat again).
    fn scope_search(&mut self, chat: Option<(String, SharedString)>, cx: &mut Context<Self>) {
        self.plugins.open = false;
        self.page = nav::Page::Chats;
        self.search.scope = chat;
        self.focus_search = true;
        let query = self.search.query.clone();
        self.run_search(query, cx);
    }

    fn search_open_chat(&mut self, cx: &mut Context<Self>) {
        let chat = self
            .selected_chat()
            .map(|c| (c.jid.clone(), SharedString::from(c.name.clone())));
        self.scope_search(chat, cx);
    }

    /// Save a chat's unsent text, if it changed.
    fn save_draft(&mut self, chat: &str, text: &str) {
        let text = text.trim_end();
        if self.draft_of(chat) == text {
            return;
        }
        self.drafts.insert(chat.to_owned(), text.to_owned());
        let _ = self.commands.send(Command::SaveDraft {
            chat: chat.to_owned(),
            text: text.to_owned(),
        });
    }

    fn draft_of(&self, chat: &str) -> &str {
        match self.drafts.get(chat) {
            Some(text) => text,
            None => self
                .chats
                .iter()
                .find(|c| c.jid == chat)
                .and_then(|c| c.draft.as_deref())
                .unwrap_or(""),
        }
    }

    /// Put a chat's draft (or nothing) in the message box.
    fn restore_draft(&mut self, chat: &str, cx: &mut Context<Self>) {
        let text = self.draft_of(chat).to_owned();
        self.set_by_us = Some(text.clone());
        self.composer.update(cx, |c, cx| c.replace(&text, cx));
    }

    /// Save the draft once typing pauses, so it survives closing wasabi.
    fn composer_changed(&mut self, text: String, cx: &mut Context<Self>) {
        cx.notify(); // Refresh the microphone/send button as the input changes.
        self.mentions_typed(&text, cx);
        let ours = self.set_by_us.take().is_some_and(|t| t == text);
        let Some(chat) = self.selected.clone() else {
            return;
        };
        if self.editing.is_some() {
            return;
        }
        if !ours {
            self.typed(&chat, !text.trim().is_empty(), cx);
        }
        self.draft_seq += 1;
        let seq = self.draft_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1500))
                .await;
            this.update(cx, |this, _| {
                if this.draft_seq == seq && this.selected.as_deref() == Some(chat.as_str()) {
                    this.save_draft(&chat, &text);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Tell the chat we're typing, and that we stopped once the keys go
    /// quiet or the box is emptied.
    fn typed(&mut self, chat: &str, has_text: bool, cx: &mut Context<Self>) {
        if !has_text {
            self.stop_typing();
            return;
        }
        if self.typing.as_ref().is_some_and(|(c, _)| c != chat) {
            self.stop_typing();
        }
        // WhatsApp forgets "typing" after a while; say it again now and then.
        let fresh = self
            .typing
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() < std::time::Duration::from_secs(10));
        if !fresh {
            let _ = self.commands.send(Command::Typing {
                chat: chat.to_owned(),
                on: true,
            });
            self.typing = Some((chat.to_owned(), std::time::Instant::now()));
        }
        self.typing_seq += 1;
        let seq = self.typing_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(3))
                .await;
            this.update(cx, |this, _| {
                if this.typing_seq == seq {
                    this.stop_typing();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn stop_typing(&mut self) {
        if let Some((chat, _)) = self.typing.take() {
            let _ = self.commands.send(Command::Typing { chat, on: false });
        }
    }

    fn start_edit(&mut self, message: Message, window: &mut Window, cx: &mut Context<Self>) {
        if self.attachment.is_some() {
            return;
        }
        // Whatever was being typed comes back after the edit.
        if self.editing.is_none()
            && let Some(chat) = self.selected.clone()
        {
            let text = self.composer.read(cx).text();
            self.save_draft(&chat, &text);
        }
        let text = message.body.clone().unwrap_or_default();
        self.composer
            .update(cx, |c, cx| c.set_text(&text, window, cx));
        self.replying_to = None;
        self.editing = Some(message);
        self.composer.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Leave replying or editing; after an edit the draft comes back.
    fn cancel_compose(&mut self, cx: &mut Context<Self>) {
        self.replying_to = None;
        self.leave_edit(cx);
        cx.notify();
    }

    fn leave_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing.take().is_some()
            && let Some(chat) = self.selected.clone()
        {
            self.restore_draft(&chat, cx);
        }
    }

    /// Show notifications for new messages, except in the chat being read.
    fn notify(&mut self, mut notices: Vec<crate::store::Notice>, cx: &mut Context<Self>) {
        if cx.active_window().is_some() {
            notices.retain(|n| self.selected.as_deref() != Some(n.chat_jid.as_str()));
        }
        let shown = notify::compose(&notices, self.settings.notification_preview);
        log::debug!(
            "{} new message(s) to notify about, {} notification(s)",
            notices.len(),
            shown.len()
        );
        for shown in shown {
            notify::show(shown, self.opener.clone());
        }
    }

    fn request_pair_code(&mut self, text: &str, cx: &mut Context<Self>) {
        match phone_digits(text) {
            Some(number) => {
                self.phone.waiting = true;
                self.phone.result = None;
                let _ = self.commands.send(Command::PairPhone { number });
            }
            None => {
                self.phone.result = Some(Err(
                    "That doesn't look like a phone number. Include the country code, \
                     like +91 98765 43210."
                        .to_owned(),
                ))
            }
        }
        cx.notify();
    }

    /// Whether closing the window leaves wasabi running in the tray.
    pub fn keeps_running_when_closed(&self) -> bool {
        self.has_tray && self.settings.close_to_tray
    }

    pub(super) fn toggle_close_to_tray(&mut self, cx: &mut Context<Self>) {
        self.settings.close_to_tray = !self.settings.close_to_tray;
        if let Err(e) = self.settings.save() {
            log::warn!("could not save settings: {e:#}");
        }
        cx.notify();
    }

    pub(super) fn unlink(&mut self, cx: &mut Context<Self>) {
        if !self.unlink_armed {
            self.unlink_armed = true;
        } else {
            self.unlink_armed = false;
            let _ = self.commands.send(Command::Logout);
        }
        cx.notify();
    }
}

/// The first installed font from a short list of good UI fonts. GPUI's own
/// default ("system UI") doesn't resolve on many Linux desktops.
fn ui_font(cx: &gpui::App) -> SharedString {
    const PREFERRED: &[&str] = &[
        "Inter Variable",
        "Inter",
        "Noto Sans",
        "Cantarell",
        "DejaVu Sans",
        "Liberation Sans",
        "Ubuntu",
    ];
    let installed = cx.text_system().all_font_names();
    PREFERRED
        .iter()
        .find(|f| installed.iter().any(|i| i == *f))
        .map(|f| SharedString::from(*f))
        .unwrap_or_else(|| "sans-serif".into())
}

/// Installed colour emoji fonts. Without them, emoji the UI font lacks go
/// to fontconfig's fallback, which can pick a monochrome font first (DejaVu
/// Sans has 😂 and 😢 as outlines).
fn emoji_fonts(cx: &gpui::App) -> Option<gpui::FontFallbacks> {
    const COLOUR: &[&str] = &[
        "Noto Color Emoji",
        "Twemoji",
        "Twitter Color Emoji",
        "JoyPixels",
        "EmojiOne Color",
        "Apple Color Emoji",
    ];
    let installed = cx.text_system().all_font_names();
    let found: Vec<String> = COLOUR
        .iter()
        .filter(|f| installed.iter().any(|i| i == *f))
        .map(|f| f.to_string())
        .collect();
    (!found.is_empty()).then(|| gpui::FontFallbacks::from_fonts(found))
}

/// Run a read against a fresh read-only connection. A missing database
/// (nothing linked yet) reads as empty.
/// The UI's one read-only connection, reused: opening one parses the whole
/// schema, and reads come with every change from WhatsApp. Kept with the
/// file it was opened on, so a database replaced after unlinking is reopened.
struct Reader {
    path: std::path::PathBuf,
    /// Device and inode of the file it was opened on.
    file: (u64, u64),
    store: Store,
}
static READER: std::sync::Mutex<Option<Reader>> = std::sync::Mutex::new(None);

fn read<T: Default>(
    paths: &Paths,
    f: impl FnOnce(&Store) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    use std::os::unix::fs::MetadataExt;
    let Ok(file) = std::fs::metadata(&paths.app_db) else {
        return Ok(T::default());
    };
    let id = (file.dev(), file.ino());
    let mut reader = READER.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(&*reader, Some(r) if r.path == paths.app_db && r.file == id) {
        *reader = Some(Reader {
            path: paths.app_db.clone(),
            file: id,
            store: Store::open_read(&paths.app_db)?,
        });
    }
    let Some(Reader { store, .. }) = reader.as_ref() else {
        return Ok(T::default());
    };
    // The WhatsApp thread creates the schema; until then there's nothing to read.
    if !store.is_ready()? {
        return Ok(T::default());
    }
    f(store).inspect_err(|e| log::error!("read failed: {e:#}"))
}

impl Render for Wasabi {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.advance_motion(window, cx);
        // Focus moves asked for where no window was at hand.
        if std::mem::take(&mut self.focus_search) {
            self.search.input.focus_handle(cx).focus(window, cx);
        } else if std::mem::take(&mut self.focus_composer) {
            self.focus_main(window, cx);
        }
        self.focus_poll_field(window, cx);
        self.focus_prompt_input(window, cx);
        if std::mem::take(&mut self.focus_window) {
            self.focus.focus(window, cx);
        }
        if let Some(chat) = self.add_member_later.take() {
            self.open_picker(PickerMode::AddMember(chat), window, cx);
        }
        let floating = !window.is_maximized() && !window.is_fullscreen();
        let body = match &self.link {
            Link::Pairing { qr } => self.render_link(qr.clone(), cx).into_any_element(),
            Link::Starting if self.chats.is_empty() => {
                centered(muted("Connecting to WhatsApp…")).into_any_element()
            }
            _ => self.render_main(window, cx).into_any_element(),
        };
        let overlay = match &self.picker.mode {
            Some(PickerMode::Emoji(_)) => Some(self.emoji_panel(window, cx)),
            Some(_) => Some(self.render_picker(cx).into_any_element()),
            None if self.motion.emoji.value > 0. => Some(self.emoji_panel(window, cx)),
            None => None,
        };
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .when(floating, |d| {
                d.rounded(px(24.))
                    .border_1()
                    .border_color(rgb(theme::border()))
            })
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| this.motion.release(cx)),
            )
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| this.motion.release(cx)),
            )
            .track_focus(&self.focus)
            .key_context("Wasabi")
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, w, cx| {
                if this.popup.as_ref().is_some_and(popup::Popup::active) {
                    this.popup_key(&event.keystroke.key, w, cx);
                } else if this.status.is_some() && this.picker.mode.is_none() {
                    let key = event.keystroke.key.as_str();
                    if matches!(key, "left" | "right") {
                        cx.stop_propagation();
                        this.step_status(key == "right", cx);
                    }
                } else if this.viewer.is_some() && this.picker.mode.is_none() {
                    let key = event.keystroke.key.as_str();
                    if matches!(key, "left" | "right") {
                        cx.stop_propagation();
                        this.step_photo(key == "right", cx);
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &OpenPalette, window, cx| {
                this.open_picker(PickerMode::Palette, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| this.cancel(window, cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.popup = None;
                this.plugins.open = false;
                this.page = nav::Page::Chats;
                this.search.input.focus_handle(cx).focus(window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NextChat, window, cx| this.step_chat(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousChat, window, cx| this.step_chat(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &ArchiveChat, _, cx| {
                this.act_on_open_chat(|c| ChatAction::Archive(!c.archived), cx)
            }))
            .on_action(cx.listener(|this, _: &MuteChat, _, cx| {
                this.act_on_open_chat(|c| ChatAction::Mute(if c.muted { 0 } else { -1 }), cx)
            }))
            .on_action(cx.listener(|this, _: &MarkUnread, _, cx| {
                this.act_on_open_chat(|_| ChatAction::MarkUnread, cx)
            }))
            .on_action(cx.listener(|this, a: &RunPluginCommand, _, _| {
                crate::plugins::request(crate::plugins::Request::Run {
                    plugin: a.plugin.clone(),
                    id: a.id.clone(),
                    chat: this.selected.clone(),
                });
            }))
            .on_action(cx.listener(|this, _: &PinChat, _, cx| {
                this.act_on_open_chat(|c| ChatAction::Pin(!c.pinned), cx)
            }))
            .font_family(self.font.clone())
            .map(|mut root| {
                root.text_style().font_fallbacks = self.emoji_fonts.clone();
                root
            })
            .bg(rgb(theme::bg()))
            .text_color(rgb(theme::text()))
            .text_sm()
            .child(body)
            .child(self.controls(window, cx))
            .children(self.popup_layer(window, cx))
            .children(self.viewer.as_ref().map(|viewer| {
                viewer.render(self.viewer_messages(viewer), &self.commands, window, cx)
            }))
            .children(self.render_status(window.viewport_size(), cx))
            .children(overlay)
            .children(self.poll_form_view(cx))
            .children(self.prompt_view(cx))
            .when(floating, |d| d.children(frame::edges()))
    }
}

impl Wasabi {
    fn start_forward(&mut self, message: Message, window: &mut Window, cx: &mut Context<Self>) {
        self.open_picker(PickerMode::Forward(vec![message.row]), window, cx);
    }

    fn open_picker(&mut self, mode: PickerMode, window: &mut Window, cx: &mut Context<Self>) {
        // Ctrl+K again closes the palette.
        if matches!(mode, PickerMode::Palette)
            && matches!(self.picker.mode, Some(PickerMode::Palette))
        {
            self.close_picker(window, cx);
            return;
        }
        self.viewer = None;
        self.popup = None;
        self.picker.mode = Some(mode);
        self.picker.query.clear();
        self.picker
            .filter
            .update(cx, |input, cx| input.set_text("", window, cx));
        self.picker.filter.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.mode = None;
        self.focus_main(window, cx);
        cx.notify();
    }

    /// Focus the composer, or with no chat open, the window itself, so
    /// shortcuts keep working.
    fn focus_main(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_some() {
            self.composer.focus_handle(cx).focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    /// Escape: close the innermost open thing.
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.is_some() {
            self.close_prompt(cx);
        } else if self.poll_form.is_some() {
            self.close_poll(cx);
        } else if self.picker.mode.is_some() {
            self.close_picker(window, cx);
        } else if self.status.take().is_some() || self.viewer.take().is_some() {
            self.focus_main(window, cx);
        } else if self.popup.as_ref().is_some_and(popup::Popup::active) {
            self.dismiss_popup(window, cx);
        } else if self.selecting.is_some() {
            self.stop_selecting(cx);
        } else if self.info.open {
            self.back_from_info(cx);
        } else if self.plugins.open {
            self.close_plugins(cx);
        } else if self.page != nav::Page::Chats {
            self.navigate(nav::Page::Chats, false, cx);
        } else if self.attachment.take().is_some() {
            self.focus_main(window, cx);
        } else if self.replying_to.is_some() || self.editing.is_some() {
            self.cancel_compose(cx);
        } else if !self.search.query.is_empty() || self.search.scope.is_some() {
            self.clear_search(window, cx);
        } else if self.more_filters {
            self.more_filters = false;
        } else if self.selected.is_some() {
            self.close_chat(cx);
        }
        cx.notify();
    }

    /// What the picker offers for the current filter.
    fn choices(&self) -> Vec<Choice> {
        if matches!(self.picker.mode, Some(PickerMode::Emoji(_))) {
            return Vec::new();
        }
        let mut fuzzy = fuzzy::Fuzzy::new(&self.picker.query);
        let mut out = Vec::new();
        if matches!(self.picker.mode, Some(PickerMode::Palette)) {
            use crate::wa::ChatAction;
            let mut commands = vec![
                ("Search messages".to_owned(), PaletteCommand::Search),
                ("Starred messages".to_owned(), PaletteCommand::Starred),
                ("New group".to_owned(), PaletteCommand::NewGroup),
                ("Plugins".to_owned(), PaletteCommand::Plugins),
                ("Join a group by link".to_owned(), PaletteCommand::JoinGroup),
                (
                    if self.show_archived {
                        "Back to chats"
                    } else {
                        "Show archived chats"
                    }
                    .to_owned(),
                    PaletteCommand::ToggleArchive,
                ),
                (
                    if self.settings.close_to_tray {
                        "Closing the window: quit wasabi instead"
                    } else {
                        "Closing the window: keep running in the tray"
                    }
                    .to_owned(),
                    PaletteCommand::ToggleCloseToTray,
                ),
            ];
            commands.extend(
                self.plugins
                    .commands
                    .iter()
                    .enumerate()
                    .map(|(ix, c)| (c.title.clone(), PaletteCommand::Plugin(ix))),
            );
            commands.extend(
                self.plugins
                    .panels
                    .iter()
                    .enumerate()
                    .map(|(ix, p)| (format!("Open {}", p.name), PaletteCommand::PluginPanel(ix))),
            );
            use crate::settings::Preview;
            commands.extend(
                [
                    (Preview::Full, "Notifications: show message text"),
                    (Preview::SenderOnly, "Notifications: show only who wrote"),
                    (Preview::Hidden, "Notifications: show only \"New message\""),
                ]
                .into_iter()
                .filter(|(p, _)| *p != self.settings.notification_preview)
                .map(|(p, label)| (label.to_owned(), PaletteCommand::Preview(p))),
            );
            if let Some(chat) = self.selected_chat() {
                if self.attachment.is_none() && self.editing.is_none() && self.replying_to.is_none()
                {
                    use crate::media::Pick;
                    commands.extend([
                        (
                            "Attach photos or video".into(),
                            PaletteCommand::Pick(Pick::Media),
                        ),
                        ("Attach file".into(), PaletteCommand::Pick(Pick::File)),
                        ("Attach sticker".into(), PaletteCommand::Pick(Pick::Sticker)),
                        ("Record voice note".into(), PaletteCommand::Record),
                    ]);
                }
                let name = &chat.name;
                let verb = |on: bool, yes: &str, no: &str| if on { no } else { yes }.to_owned();
                if chat.muted {
                    commands.push((
                        format!("Unmute {name}"),
                        PaletteCommand::Chat(ChatAction::Mute(0)),
                    ));
                } else {
                    commands.extend(mute_choices().into_iter().map(|(label, until)| {
                        (
                            format!("Mute {name}: {}", label.to_lowercase()),
                            PaletteCommand::Chat(ChatAction::Mute(until)),
                        )
                    }));
                }
                if chat.jid.ends_with("@g.us") {
                    commands.extend([
                        (format!("Group info: {name}"), PaletteCommand::GroupInfo),
                        (format!("Leave {name}"), PaletteCommand::LeaveGroup),
                    ]);
                    if self.admin_here() {
                        commands.extend([
                            (format!("Rename {name}"), PaletteCommand::Rename),
                            (
                                format!("Edit the description of {name}"),
                                PaletteCommand::Describe,
                            ),
                            (format!("Add someone to {name}"), PaletteCommand::AddMember),
                            (
                                format!("Invite link for {name}"),
                                PaletteCommand::InviteLink,
                            ),
                        ]);
                    }
                }
                commands.extend([
                    (format!("Search in {name}"), PaletteCommand::SearchChat),
                    (
                        format!("Select messages in {name}"),
                        PaletteCommand::SelectMessages,
                    ),
                    (
                        format!("Create a poll in {name}"),
                        PaletteCommand::CreatePoll,
                    ),
                    (
                        format!("{} {name}", verb(chat.pinned, "Pin", "Unpin")),
                        PaletteCommand::Chat(ChatAction::Pin(!chat.pinned)),
                    ),
                    (
                        format!("{} {name}", verb(chat.archived, "Archive", "Unarchive")),
                        PaletteCommand::Chat(ChatAction::Archive(!chat.archived)),
                    ),
                    (
                        format!("Mark {name} unread"),
                        PaletteCommand::Chat(ChatAction::MarkUnread),
                    ),
                ]);
            }
            out.extend(commands.into_iter().filter_map(|(label, command)| {
                Some((fuzzy.score(&label)?, Choice::Command(label, command)))
            }));
        }
        // Only people can be added to a group.
        let people_only = matches!(self.picker.mode, Some(PickerMode::AddMember(_)));
        let mut chats: Vec<_> = self
            .chats
            .iter()
            .filter(|c| !people_only || c.jid.ends_with("@s.whatsapp.net"))
            .filter_map(|c| Some((fuzzy.score(&c.name)?, c)))
            .collect();
        // The sort is stable: among equal matches the inbox order holds.
        chats.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        out.extend(chats.into_iter().take(50).map(|(score, c)| {
            (
                score,
                Choice::Chat {
                    jid: c.jid.clone(),
                    name: c.name.clone(),
                },
            )
        }));
        // Best matches first; commands stay ahead of chats among equals.
        out.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        out.into_iter().map(|(_, choice)| choice).collect()
    }

    /// Reapply the theme when its file changes, and restart plugins when
    /// one is added, changed or removed.
    fn watch_config(cx: &mut Context<Self>) {
        let (mut watcher, mut changes) = match crate::watch::watch(&crate::plugins::config_dir()) {
            Ok(w) => w,
            Err(e) => {
                log::warn!("config changes won't show until restart: {e}");
                return;
            }
        };
        let theme_file = theme::path();
        // A theme kept elsewhere and linked in: watch where it really is.
        let theme_real = theme_file.canonicalize().ok().filter(|r| *r != theme_file);
        if let Some(dir) = theme_real.as_deref().and_then(std::path::Path::parent) {
            use ::notify::Watcher as _;
            if let Err(e) = watcher.watch(dir, ::notify::RecursiveMode::NonRecursive) {
                log::warn!("watching the linked theme: {e}");
            }
        }
        let plugins = crate::plugins::plugins_dir();
        cx.spawn(async move |this, cx| {
            let _watcher = watcher;
            while let Some(first) = changes.next().await {
                // Saves and copies come in bursts: let them finish first.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(300))
                    .await;
                let mut paths = vec![first];
                while let Ok(path) = changes.try_recv() {
                    paths.push(path);
                }
                let theme_changed = paths
                    .iter()
                    .any(|p| *p == theme_file || theme_real.as_ref() == Some(p));
                let plugins_changed = paths.iter().any(|p| p.starts_with(&plugins));
                let updated = this.update(cx, |this, cx| {
                    if theme_changed {
                        this.set_theme(theme::load(this.settings.dark_mode), cx);
                    }
                    if plugins_changed {
                        crate::plugins::request(crate::plugins::Request::Reload);
                        this.refresh_plugins(cx);
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn set_theme(&mut self, palette: theme::Palette, cx: &mut Context<Self>) {
        if palette == theme::current() {
            return;
        }
        if palette.bg != theme::bg() {
            self.motion.background_changed(theme::bg());
        }
        theme::apply(palette);
        for input in [
            &self.composer,
            &self.phone.input,
            &self.search.input,
            &self.picker.filter,
        ] {
            input.update(cx, |input, cx| input.set_colors(input_colors(), cx));
        }
        cx.notify();
    }

    /// Open a chat ready to type, as from a notification's Reply.
    pub fn reply_to_chat(&mut self, chat: String, cx: &mut Context<Self>) {
        self.open_chat(chat, cx);
        self.focus_composer = true;
        cx.notify();
    }

    /// Open the chat `by` places down (or up) the list from the open one.
    fn step_chat(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let here = self
            .selected
            .as_deref()
            .and_then(|jid| self.inbox.iter().position(|c| c.jid == jid));
        let next = match here {
            Some(ix) => ix
                .checked_add_signed(by)
                .filter(|&ix| ix < self.inbox.len()),
            None => (!self.inbox.is_empty()).then_some(0),
        };
        if let Some(chat) = next.map(|ix| self.inbox[ix].jid.clone()) {
            self.open_chat(chat, cx);
            self.composer.focus_handle(cx).focus(window, cx);
        }
    }

    /// Pin, mute, archive or mark unread the open chat.
    fn act_on_open_chat(
        &mut self,
        action: impl FnOnce(&ChatSummary) -> crate::wa::ChatAction,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = self.selected_chat() {
            let command = Command::ChatAction {
                chat: chat.jid.clone(),
                action: action(chat),
            };
            let _ = self.commands.send(command);
            cx.notify();
        }
    }

    fn selected_chat(&self) -> Option<&ChatSummary> {
        let jid = self.selected.as_deref()?;
        self.chats.iter().find(|c| c.jid == jid)
    }

    fn choose(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let mode = self.picker.mode.take();
        self.focus_composer = true;
        match (mode, choice) {
            (Some(PickerMode::Forward(rows)), Choice::Chat { jid, .. }) => {
                for row in rows {
                    let chat = jid.clone();
                    let _ = self.commands.send(Command::Forward { row, chat });
                }
            }
            (Some(PickerMode::PluginScope(plugin)), Choice::Chat { jid, .. }) => {
                // Stays open, so several chats can be picked in a row.
                self.focus_composer = false;
                self.toggle_plugin_chat(&plugin, &jid);
                self.picker.mode = Some(PickerMode::PluginScope(plugin));
                // Enter emptied the box; show every chat again to match.
                self.picker.query.clear();
            }
            (Some(PickerMode::AddMember(chat)), Choice::Chat { jid, .. }) => {
                let _ = self.commands.send(Command::Group {
                    chat,
                    act: crate::wa::GroupAct::Add(jid),
                });
            }
            (_, Choice::Chat { jid, .. }) => {
                if let Some(chat) = self.chats.iter().find(|c| c.jid == jid)
                    && chat.archived != self.show_archived
                {
                    self.toggle_archive(cx);
                }
                self.open_chat(jid, cx);
            }
            (_, Choice::Command(_, command)) => match command {
                PaletteCommand::Pick(pick) => self.pick(pick, cx),
                PaletteCommand::Record => self.record(cx),
                PaletteCommand::Search => {
                    self.focus_composer = false;
                    self.scope_search(None, cx);
                }
                PaletteCommand::CreatePoll => {
                    self.focus_composer = false;
                    self.start_poll(cx);
                }
                PaletteCommand::SearchChat => {
                    self.focus_composer = false;
                    self.search_open_chat(cx);
                }
                PaletteCommand::NewGroup => self.ask(prompt::Ask::NewGroup, "", cx),
                PaletteCommand::Plugins => {
                    self.focus_composer = false;
                    self.open_plugins(cx);
                }
                PaletteCommand::Plugin(ix) => self.run_plugin_command(ix),
                PaletteCommand::PluginPanel(ix) => {
                    self.focus_composer = false;
                    self.open_plugin_panel(ix, cx);
                }
                PaletteCommand::JoinGroup => self.ask(prompt::Ask::Join, "", cx),
                PaletteCommand::GroupInfo => self.open_info(cx),
                PaletteCommand::Rename => {
                    if let Some(chat) = self.selected_chat() {
                        let (jid, name) = (chat.jid.clone(), chat.name.clone());
                        self.ask(prompt::Ask::Rename(jid), &name, cx);
                    }
                }
                PaletteCommand::Describe => {
                    if let Some(jid) = self.selected.clone() {
                        let now = self.group_description().unwrap_or_default();
                        self.ask(prompt::Ask::Describe(jid), &now, cx);
                    }
                }
                PaletteCommand::AddMember => {
                    if let Some(jid) = self.selected.clone() {
                        self.add_member_later = Some(jid);
                    }
                }
                PaletteCommand::InviteLink => {
                    if let Some(chat) = self.selected.clone() {
                        let _ = self.commands.send(Command::Group {
                            chat,
                            act: crate::wa::GroupAct::Invite(false),
                        });
                    }
                }
                PaletteCommand::LeaveGroup => {
                    self.open_info(cx);
                    self.arm_leave(cx);
                }
                PaletteCommand::ToggleArchive => self.toggle_archive(cx),
                PaletteCommand::Starred => self.navigate(nav::Page::Starred, false, cx),
                PaletteCommand::SelectMessages => self.start_selecting(cx),
                PaletteCommand::ToggleCloseToTray => self.toggle_close_to_tray(cx),
                PaletteCommand::Preview(preview) => {
                    self.settings.notification_preview = preview;
                    if let Err(e) = self.settings.save() {
                        log::warn!("could not save settings: {e:#}");
                    }
                }
                PaletteCommand::Chat(action) => {
                    if let Some(chat) = self.selected.clone() {
                        let _ = self.commands.send(Command::ChatAction { chat, action });
                    }
                }
            },
        }
        cx.notify();
    }

    /// The picker overlay, over everything else.
    fn render_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match &self.picker.mode {
            Some(PickerMode::Forward(rows)) if rows.len() > 1 => "Forward messages",
            Some(PickerMode::Forward(_)) => "Forward message",
            Some(PickerMode::AddMember(_)) => "Add to the group",
            Some(PickerMode::Emoji(_)) => "Choose an emoji",
            Some(PickerMode::PluginScope(_)) => "Chats the plugin may use",
            _ => "Go to a chat or command",
        };
        use gpui::AnimationExt;
        let rows: Vec<_> = self
            .choices()
            .into_iter()
            .enumerate()
            .map(|(ix, choice)| {
                let row = div()
                    .id(("choice", ix))
                    .px_4()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_3()
                    .cursor_pointer()
                    // The first choice is what Enter picks.
                    .when(ix == 0, |d| d.bg(rgb(theme::raised())))
                    .hover(|s| s.bg(rgb(theme::raised())));
                let row = match &choice {
                    Choice::Chat { name, jid } => row
                        .child(avatar(name))
                        .child(div().flex_1().truncate().child(name.clone()))
                        .when(self.plugin_scope_has(jid), |d| {
                            d.child(div().text_color(rgb(theme::accent())).child("✓"))
                        }),
                    Choice::Command(label, _) => row
                        .child(
                            div()
                                .w(px(40.))
                                .flex()
                                .justify_center()
                                .text_color(rgb(theme::accent()))
                                .child("›"),
                        )
                        .child(div().truncate().child(label.clone())),
                };
                let choice = std::cell::Cell::new(Some(choice));
                row.on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(choice) = choice.take() {
                        this.choose(choice, cx);
                    }
                }))
            })
            .collect();
        div()
            .id("picker-overlay")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x00000099))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|this, _, window, cx| this.close_picker(window, cx)))
            .child(
                div()
                    .id("picker-panel")
                    .w(px(460.))
                    .h(px(520.))
                    .rounded_lg()
                    .bg(rgb(theme::panel()))
                    .border_1()
                    .border_color(rgb(theme::border()))
                    .flex()
                    .flex_col()
                    // Clicks inside the panel don't close it.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .px_4()
                            .py_3()
                            .flex()
                            .justify_between()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(title)
                            .child(
                                div()
                                    .id("close-picker")
                                    .cursor_pointer()
                                    .text_color(rgb(theme::muted()))
                                    .hover(|s| s.text_color(rgb(theme::text())))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_picker(window, cx)
                                    }))
                                    .child("✕"),
                            ),
                    )
                    .child(
                        div().px_3().pb_2().child(
                            div()
                                .px_3()
                                .py_1p5()
                                .rounded_lg()
                                .bg(rgb(theme::raised()))
                                .child(self.picker.filter.clone()),
                        ),
                    )
                    .child(
                        div()
                            .id("picker-choices")
                            .flex_1()
                            .overflow_y_scroll()
                            .children(rows),
                    )
                    .with_animation("picker-appear", motion::BUTTON.animation(), motion::rise),
            )
    }

    fn render_link(&self, qr: Option<String>, cx: &mut Context<Self>) -> impl IntoElement {
        let code: gpui::AnyElement = match qr {
            Some(qr) => qr_code(&qr).into_any_element(),
            None => div()
                .size(px(264.))
                .flex()
                .items_center()
                .justify_center()
                .child(muted("Waiting for a code…"))
                .into_any_element(),
        };
        centered(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_5()
                .max_w(px(440.))
                .child(
                    div()
                        .text_2xl()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Link wasabi"),
                )
                .child(
                    div()
                        .p_3()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(theme::warn()))
                        .text_color(rgb(theme::warn()))
                        .child(
                            "wasabi is an unofficial WhatsApp client. It isn't made or approved by \
                             WhatsApp or Meta, and using it could get your account restricted.",
                        ),
                )
                .when(!self.phone.active, |d| {
                    d.child(div().p_3().rounded_lg().bg(gpui::white()).child(code))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .text_color(rgb(theme::muted()))
                                .child("1. Open WhatsApp on your phone")
                                .child("2. Settings → Linked devices → Link a device")
                                .child("3. Point your phone at this code"),
                        )
                })
                .when(self.phone.active, |d| d.child(self.render_phone_link()))
                .child(
                    div()
                        .id("link-mode")
                        .text_color(rgb(theme::accent()))
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.phone.active = !this.phone.active;
                            if this.phone.active {
                                this.phone.input.focus_handle(cx).focus(window, cx);
                            }
                            cx.notify();
                        }))
                        .child(if self.phone.active {
                            "Use a QR code instead"
                        } else {
                            "Link with phone number instead"
                        }),
                ),
        )
    }

    fn render_phone_link(&self) -> impl IntoElement {
        let status: gpui::AnyElement = match (&self.phone.result, self.phone.waiting) {
            (_, true) => muted("Asking WhatsApp for a code…").into_any_element(),
            (Some(Ok(code)), _) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .text_3xl()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(theme::accent()))
                        .child(format_pair_code(code)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_color(rgb(theme::muted()))
                        .child("1. WhatsApp on your phone should show a notification: tap it")
                        .child("   (or Settings → Linked devices → Link a device →")
                        .child("   Link with phone number instead)")
                        .child("2. Enter this code"),
                )
                .into_any_element(),
            (Some(Err(e)), _) => div()
                .text_color(rgb(theme::danger()))
                .child(e.clone())
                .into_any_element(),
            (None, false) => muted("Press Enter to get a code").into_any_element(),
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap_4()
            .child(
                div()
                    .w_full()
                    .px_4()
                    .py_2()
                    .rounded_lg()
                    .bg(rgb(theme::raised()))
                    .child(self.phone.input.clone()),
            )
            .child(status)
    }

    fn render_main(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(window.viewport_size().width);
        let l = layout::Layout::new(width, self.placement.inbox, self.placement.info);
        let panel = self.panel_layer(&l, window, cx);
        let open = panel.is_some();
        let space = width
            - 80.
            - l.inbox
            - if open && !l.overlay {
                l.info * self.motion.info.value
            } else {
                0.
            };

        div()
            .size_full()
            .flex()
            .child(self.rail(cx))
            .child(self.render_sidebar(l.inbox, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .drag_over::<gpui::ExternalPaths>(|s, _, _, _| s.bg(rgba(0xffffff08)))
                    .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| {
                        this.drop_files(paths.paths().to_vec(), cx);
                    }))
                    .relative()
                    .overflow_hidden()
                    .when(self.thread.is_some(), |d| {
                        d.child(
                            self.motion
                                .wallpaper(space, f32::from(window.viewport_size().height)),
                        )
                    })
                    .child(self.render_thread(space, cx)),
            )
            .child(self.divider(layout::Divider::Inbox, 80. + l.inbox, cx))
            .children(panel)
            .when(open && self.motion.info.value == 1., |d| {
                d.child(self.divider(layout::Divider::Info, l.info, cx))
            })
            .when_some(self.resizing, |d, s| d.child(self.resizing_layer(s, cx)))
    }

    /// While searching: chats whose names match, then matching messages.
    fn render_search_results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui::AnimationExt;
        let needle = self.search.query.trim().to_lowercase();
        let chats: Vec<&ChatSummary> = self
            .chats
            .iter()
            .filter(|c| self.search.scope.is_none() && c.name.to_lowercase().contains(&needle))
            .take(20)
            .collect();
        let hits = self.search.hits.clone();
        let nothing = chats.is_empty() && hits.is_empty() && self.search.contacts.is_empty();
        let section = |title: &'static str| {
            div()
                .px_4()
                .pt_3()
                .pb_1()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(theme::accent()))
                .child(title)
        };
        div()
            .id("search-results")
            .flex_1()
            .overflow_y_scroll()
            .when(!chats.is_empty(), |d| {
                let rows: Vec<_> = chats
                    .into_iter()
                    .map(|c| {
                        let selected = self.selected.as_deref() == Some(c.jid.as_str());
                        chat_row(c, selected, self, cx)
                    })
                    .collect();
                d.child(section("Chats")).children(rows)
            })
            .when(!self.search.contacts.is_empty(), |d| {
                d.child(section("Start new chat"))
                    .children(self.search.contacts.iter().map(|c| {
                        let jid = c.jid.clone();
                        div()
                            .id(SharedString::from(jid.clone()))
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_4()
                            .py_2()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(theme::raised())))
                            .child(self.portrait(&jid, &c.name, 44., cx))
                            .child(div().min_w_0().truncate().child(c.name.clone()))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.clear_search(w, cx);
                                this.open_chat(jid.clone(), cx);
                                this.composer.focus_handle(cx).focus(w, cx);
                            }))
                    }))
            })
            .when(!hits.is_empty(), |d| {
                let rows: Vec<_> = hits
                    .iter()
                    .map(|h| hit_row(h, self.highlight == Some(h.row), cx))
                    .collect();
                d.child(section("Messages")).children(rows)
            })
            .when(nothing, |d| {
                d.child(
                    div()
                        .px_4()
                        .py_6()
                        .text_sm()
                        .text_color(rgb(theme::muted()))
                        .child("Nothing found"),
                )
            })
            .with_animation("results-in", motion::QUICK.animation(), motion::rise)
    }

    fn render_sidebar(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let inbox = self.inbox.clone();
        let count = inbox.len();
        let selected = self.selected.clone();
        let panel = div()
            .w(px(width))
            .flex_none()
            .h_full()
            .bg(rgb(theme::panel()))
            .flex()
            .flex_col()
            .border_x_1()
            .border_color(rgb(theme::border()));
        use gpui::AnimationExt;
        let enter = |d: gpui::Div, t: f32| d.relative().left(px(-14. * (1. - t))).opacity(t);
        if let Some(plugins) = self.plugins_view(cx) {
            return panel
                .overflow_hidden()
                .child(div().size_full().child(plugins).with_animation(
                    "plugins-in",
                    motion::BUTTON.animation(),
                    enter,
                ));
        }
        let list = move |cx: &mut Context<Self>| {
            uniform_list(
                "chats",
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                    range
                        .map(|ix| {
                            let chat = &inbox[ix];
                            let is_selected = selected.as_deref() == Some(chat.jid.as_str());
                            chat_row(chat, is_selected, this, cx).into_any_element()
                        })
                        .collect()
                }),
            )
            .flex_1()
        };
        if self.page == nav::Page::Starred {
            return panel.overflow_hidden().child(self.starred_page(cx));
        }
        if self.page == nav::Page::Updates {
            return panel
                .overflow_hidden()
                .child(
                    frame::drag()
                        .px_5()
                        .pt_4()
                        .pb_3()
                        .text_lg()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Updates"),
                )
                .child(self.status_strip(cx))
                .child(self.channels_heading(cx))
                .when(count == 0, |d| {
                    d.child(centered(muted(
                        "Channels you follow on your phone show here",
                    )))
                })
                .child(list(cx));
        }
        if self.page != nav::Page::Chats {
            return panel.overflow_hidden().child(
                div()
                    .size_full()
                    .child(self.preferences(cx))
                    .with_animation(
                        ("preferences-in", self.page as usize),
                        motion::BUTTON.animation(),
                        enter,
                    ),
            );
        }
        panel
            .child(
                div()
                    .flex_none()
                    .pl_5()
                    .pr_3()
                    .pt_4()
                    .pb_3()
                    .flex()
                    .items_center()
                    // The title moves the window; the button beside it can't.
                    .child(
                        frame::drag()
                            .flex_1()
                            .text_lg()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(if self.show_archived {
                                "Archived"
                            } else {
                                "Chats"
                            }),
                    )
                    .child(
                        motion::button("main-menu", cx)
                            .size(px(34.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(theme::raised())))
                            .child(self.motion.icon("main-menu", Icon::EllipsisVertical, 20.))
                            .on_click(cx.listener(|this, e: &gpui::ClickEvent, w, cx| {
                                this.show_popup(popup::Target::Main, e.position(), w, cx)
                            })),
                    ),
            )
            .child(
                div().px_4().pb_4().child(
                    div()
                        .px_4()
                        .h(px(40.))
                        .rounded(px(13.))
                        .bg(rgb(theme::raised()))
                        .flex()
                        .items_center()
                        .gap_3()
                        .text_sm()
                        .child(icon(Icon::Search, 18.).text_color(rgb(theme::muted())))
                        .children(self.search.scope.as_ref().map(|(_, name)| {
                            div()
                                .id("search-scope")
                                .flex_none()
                                .max_w(px(120.))
                                .px_2()
                                .rounded_md()
                                .bg(rgb(theme::bg()))
                                .text_xs()
                                .text_color(rgb(theme::accent()))
                                .cursor_pointer()
                                .truncate()
                                .on_click(cx.listener(|this, _, _, cx| this.scope_search(None, cx)))
                                .child(format!("in {name} ✕"))
                        }))
                        .child(div().flex_1().min_w_0().child(self.search.input.clone()))
                        .when(
                            self.search.query.is_empty() && self.search.scope.is_none(),
                            |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::muted()))
                                        .child("Ctrl+F"),
                                )
                            },
                        )
                        .when(
                            !self.search.query.is_empty() || self.search.scope.is_some(),
                            |d| {
                                d.child(
                                    div()
                                        .id("clear-search")
                                        .cursor_pointer()
                                        .text_color(rgb(theme::muted()))
                                        .hover(|s| s.text_color(rgb(theme::text())))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.clear_search(window, cx)
                                        }))
                                        .child("✕"),
                                )
                            },
                        ),
                ),
            )
            .when(!self.search.query.trim().is_empty(), |d| {
                d.child(self.render_search_results(cx))
            })
            .when(self.search.query.trim().is_empty(), |d| {
                d.child(self.filters(cx))
                    .children(self.archived_row(cx))
                    .when(count == 0, |d| d.child(centered(muted("No chats here"))))
                    .child(list(cx))
            })
    }

    /// Like the phone: archived chats sit behind one row at the top of the
    /// list, counting those with something unread.
    fn archived_row(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.show_archived || self.chat_filter != nav::Filter::All {
            return None;
        }
        let mut archived = self.chats.iter().filter(|c| c.archived).peekable();
        archived.peek()?;
        let unread = archived.filter(|c| c.unread > 0).count();
        Some(
            div().w_full().px(px(5.)).pt(px(5.)).child(
                div()
                    .id("archived-row")
                    .h(px(52.))
                    .rounded(px(11.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_4()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(theme::raised())))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_archive(cx)))
                    .child(
                        div()
                            .w(px(56.))
                            .flex()
                            .justify_center()
                            .child(icon(Icon::Archive, 20.).text_color(rgb(theme::accent()))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_size(px(14.5))
                            .child("Archived"),
                    )
                    .when(unread > 0, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::accent()))
                                .child(unread.to_string()),
                        )
                    }),
            ),
        )
    }

    fn render_thread(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(thread) = &self.thread else {
            return div()
                .flex_1()
                .h_full()
                .bg(rgb(theme::raised()))
                .relative()
                .child(
                    frame::drag()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h(px(64.)),
                )
                .child(centered(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .child(icon(Icon::MessageCircleMore, 48.).text_color(rgb(theme::accent())))
                        .child(
                            div()
                                .text_xl()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("wasabi"),
                        )
                        .child(muted(if self.selected.is_some() {
                            "Loading…"
                        } else {
                            "Select a chat to start messaging"
                        })),
                ))
                .into_any_element();
        };
        let messages = thread.messages.clone();
        let is_group = thread.jid.ends_with("@g.us");
        let commands = self.commands.clone();
        let view = cx.entity().downgrade();
        let effects = self.motion.messages;
        let portraits = self.portraits.clone();
        let revealed = self.revealed.clone();
        let once = self.once.clone();
        let active = self.active.as_ref().map(|a| a.key.row);
        let player = self.active.as_ref().and_then(|a| a.player.clone());
        let own_jid = self.own_jid.clone();
        let selection = self.selection_rows();
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(self.thread_header(thread, width < 400. + self.header_padding(), cx))
            .children(
                thread
                    .pinned
                    .as_ref()
                    .map(|p| pinned_bar(&thread.jid, p, cx)),
            )
            .child(div().flex().justify_center().when(
                thread.reached_start
                    && !thread.messages.is_empty()
                    && self.link == Link::Online
                    && !updates::is_channel(&thread.jid),
                |d| {
                    let action = div().id("older").text_xs().text_color(rgb(theme::accent()));
                    if thread.phone.is_some() {
                        d.child(action.child("Waiting for phone…"))
                    } else {
                        d.child(
                            action
                                .cursor_pointer()
                                .child(if thread.asked {
                                    "Try older messages again"
                                } else {
                                    "Load older messages"
                                })
                                .on_click(cx.listener(|this, _, _, cx| this.ask_phone(cx))),
                        )
                    }
                },
            ))
            .child(
                list(thread.list.clone(), move |ix, window, cx| {
                    let Some(album) = media::album_run(&messages, ix) else {
                        return div().h(px(0.01)).into_any_element();
                    };
                    let prev = ix.checked_sub(1).and_then(|p| {
                        if messages[p].kind == Kind::Album
                            && messages[ix].details.album.as_ref() == Some(&messages[p].msg_id)
                        {
                            p.checked_sub(1).map(|n| &messages[n])
                        } else {
                            Some(&messages[p])
                        }
                    });
                    let row = Row {
                        portraits: &portraits,
                        album,
                        width,
                        is_group,
                        once: messages[ix].kind == Kind::ViewOnce
                            && once.contains(&messages[ix].media_key()),
                        busy: active == Some(messages[ix].row),
                        player: player.as_ref().filter(|_| active == Some(messages[ix].row)),
                        own_jid: own_jid.as_deref(),
                        emphasis: effects.emphasis(messages[ix].row, cx.reduce_motion()),
                        entrance: effects.entrance(messages[ix].row),
                        revealed: revealed.contains(&messages[ix].row),
                        commands: &commands,
                        view: &view,
                    };
                    let shown = message_row(&messages[ix], prev, row, window, cx);
                    match &selection {
                        Some(rows) => {
                            let at = messages[ix].row;
                            select::selectable(shown, at, rows.contains(&at), &view)
                        }
                        None => shown,
                    }
                })
                .flex_1()
                .px_5()
                .py_2(),
            )
            .child(
                div()
                    .mx(px(14.))
                    .mb(px(12.))
                    .mt_2()
                    .p(px(10.))
                    .rounded(px(17.))
                    .relative()
                    .bg(rgb(theme::panel()))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(self.problem.clone().map(|p| problem_bar(p, cx)))
                    .children(self.replying_to.as_ref().map(|m| compose_bar(m, false, cx)))
                    .children(self.editing.as_ref().map(|m| compose_bar(m, true, cx)))
                    .children(self.mention_list(cx))
                    .when(updates::is_channel(&thread.jid), |d| {
                        d.child(updates::read_only())
                    })
                    .when(self.selecting.is_some(), |d| {
                        d.child(self.selection_bar(cx))
                    })
                    .when(
                        self.selecting.is_none() && !updates::is_channel(&thread.jid),
                        |d| d.child(self.composer_bar(cx)),
                    )
                    .when(self.motion.jump.value > 0., |d| {
                        d.child(self.latest_button(cx))
                    }),
            )
            .into_any_element()
    }
}

/// The pinned message under the chat header. It slides down into place;
/// clicking it goes to the message.
fn pinned_bar(
    chat: &str,
    pinned: &crate::store::PinnedMessage,
    cx: &mut Context<Wasabi>,
) -> impl IntoElement {
    use gpui::AnimationExt;
    let (jid, row, ts) = (chat.to_owned(), pinned.row, pinned.ts);
    div()
        .id(("pinned", row as u64))
        .flex_none()
        .h(px(46.))
        .px_4()
        .flex()
        .items_center()
        .gap_3()
        .bg(rgb(theme::panel()))
        .border_b_1()
        .border_color(rgb(theme::border()))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(theme::raised())))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.open_chat_at(jid.clone(), Some((row, ts)), cx);
        }))
        .child(icon(Icon::Pin, 16.))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .text_sm()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::accent()))
                        .child(pinned.author.clone()),
                )
                .child(div().truncate().child(pinned.preview.clone())),
        )
        .with_animation(
            ("pinned-in", row as u64),
            motion::SLIDE.animation(),
            |d, t| d.relative().top(px(-46. * (1. - t))).opacity(t),
        )
}

/// Text field colours, from the theme.
fn input_colors() -> input::Colors {
    input::Colors {
        text: rgb(theme::text()),
        placeholder: rgb(theme::muted()),
        cursor: rgb(theme::accent()),
        selection: rgba((theme::accent() << 8) | 0x44),
    }
}

impl Wasabi {
    fn load_starred(&mut self, cx: &mut Context<Self>) {
        let paths = self.paths.clone();
        cx.spawn(async move |this, cx| {
            let starred = cx
                .background_executor()
                .spawn(async move { read(&paths, |s| s.starred(500)) })
                .await;
            this.update(cx, |this, cx| {
                match starred {
                    Ok(starred) => this.starred = Rc::new(starred),
                    Err(e) => log::warn!("could not read starred messages: {e:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Starred messages from every chat, newest first. Clicking one opens
    /// its chat at that message.
    fn starred_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let starred = self.starred.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                frame::drag()
                    .flex_none()
                    .px_4()
                    .pt_4()
                    .pb_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("starred-back")
                            .size(px(32.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(theme::raised())))
                            .child(icon(Icon::ArrowLeft, 18.).text_color(rgb(theme::text())))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.navigate(nav::Page::Chats, false, cx)
                            })),
                    )
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Starred messages"),
                    ),
            )
            .when(starred.is_empty(), |d| {
                d.child(centered(muted("No starred messages")))
            })
            .child(
                div()
                    .id("starred-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .children(
                        starred
                            .iter()
                            .map(|h| hit_row(h, self.highlight == Some(h.row), cx)),
                    ),
            )
    }
}

/// A message found by search: its chat and time, then who said what.
fn hit_row(hit: &SearchHit, selected: bool, cx: &mut Context<Wasabi>) -> gpui::Stateful<gpui::Div> {
    let (jid, row, ts) = (hit.chat_jid.clone(), hit.row, hit.ts);
    div()
        .id(("hit", row as u64))
        .w_full()
        .px_4()
        .py_2()
        .flex()
        .flex_col()
        .gap_0p5()
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(theme::selected())))
        .when(!selected, |d| d.hover(|s| s.bg(rgb(theme::raised()))))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.open_chat_at(jid.clone(), Some((row, ts)), cx);
        }))
        .child(
            div()
                .flex()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .truncate()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(hit.chat_name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(rgb(theme::muted()))
                        .child(short_time(hit.ts)),
                ),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(theme::muted()))
                .truncate()
                .child(format!("{}: {}", hit.author, hit.snippet)),
        )
}

/// How long a chat can be muted for, as on the phone: the label and the
/// end time (unix ms, -1 for always).
fn mute_choices() -> [(&'static str, i64); 3] {
    const HOUR_MS: i64 = 60 * 60 * 1000;
    let now = chrono::Utc::now().timestamp_millis();
    [
        ("8 hours", now + 8 * HOUR_MS),
        ("1 week", now + 7 * 24 * HOUR_MS),
        ("Always", -1),
    ]
}

fn chat_row(
    chat: &ChatSummary,
    selected: bool,
    view: &Wasabi,
    cx: &mut Context<Wasabi>,
) -> gpui::Stateful<gpui::Div> {
    let jid = chat.jid.clone();
    let preview = chat.last_preview.clone().unwrap_or_default();
    let last_tick = chat.last_from_me.then(|| tick(chat.last_status)).flatten();
    let draft = chat.draft.clone().filter(|_| !selected);
    div()
        .id(SharedString::from(chat.jid.clone()))
        .w_full()
        .h(px(CHAT_ROW))
        .p(px(5.))
        .relative()
        .top(px(view.motion.chats.offset(&chat.jid)))
        .child(
            div()
                .id("chat-row")
                .group("inbox-row")
                .size_full()
                .rounded(px(11.))
                .px_4()
                .flex()
                .items_center()
                .gap_4()
                .cursor_pointer()
                .when(selected, |d| d.bg(rgb(theme::selected())))
                .when(!selected, |d| d.hover(|s| s.bg(rgb(theme::raised()))))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_chat(jid.clone(), cx);
                    this.composer.focus_handle(cx).focus(window, cx);
                }))
                // Pin, archive, mute and the rest are for chats, not channels.
                .on_mouse_down(gpui::MouseButton::Right, {
                    let jid = chat.jid.clone();
                    cx.listener(move |this, e: &gpui::MouseDownEvent, window, cx| {
                        if !updates::is_channel(&jid) {
                            this.show_popup(
                                popup::Target::Chat(jid.clone()),
                                e.position,
                                window,
                                cx,
                            );
                        }
                    })
                })
                .child(view.portrait(&chat.jid, &chat.name, 56., cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .truncate()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_size(px(14.5))
                                        .child(chat.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .text_color(rgb(if chat.unread > 0 {
                                            theme::accent()
                                        } else {
                                            theme::muted()
                                        }))
                                        // A followed channel may have no posts yet.
                                        .when(chat.last_ts > 0, |d| {
                                            d.child(short_time(chat.last_ts))
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex()
                                        .gap_1()
                                        .text_color(rgb(theme::muted()))
                                        .map(|d| match draft {
                                            // Unsent text matters more than the last message.
                                            Some(draft) => d
                                                .child(
                                                    div()
                                                        .flex_none()
                                                        .text_color(rgb(theme::accent()))
                                                        .child("Draft:"),
                                                )
                                                .child(div().truncate().child(draft)),
                                            None => d
                                                .children(last_tick)
                                                .child(div().truncate().child(preview)),
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .text_xs()
                                        .text_color(rgb(theme::muted()))
                                        .child({
                                            let jid = chat.jid.clone();
                                            div()
                                                .id("chat-options")
                                                .opacity(0.)
                                                .group_hover("inbox-row", |s| s.opacity(1.))
                                                .child(icon(Icon::ChevronDown, 16.))
                                                .on_click(cx.listener(
                                                    move |this, e: &gpui::ClickEvent, w, cx| {
                                                        cx.stop_propagation();
                                                        this.show_popup(
                                                            popup::Target::Chat(jid.clone()),
                                                            e.position(),
                                                            w,
                                                            cx,
                                                        );
                                                    },
                                                ))
                                        })
                                        .when(chat.muted, |d| d.child(icon(Icon::BellOff, 15.)))
                                        .when(chat.pinned, |d| d.child(icon(Icon::Pin, 15.)))
                                        .when(chat.unread > 0, |d| {
                                            d.child(
                                                div()
                                                    .px_1p5()
                                                    .rounded_full()
                                                    // Muted chats count quietly, as on the phone.
                                                    .bg(rgb(if chat.muted {
                                                        theme::muted()
                                                    } else {
                                                        theme::accent()
                                                    }))
                                                    .text_color(rgb(theme::bg()))
                                                    .child(chat.unread.to_string()),
                                            )
                                        }),
                                ),
                        ),
                ),
        )
}

/// The quoted message shown at the top of a reply.
/// A poll's options under its question: each with a bar and its count,
/// ours ticked.
fn poll_block(
    row: i64,
    poll: &crate::model::Poll,
    commands: &UnboundedSender<Command>,
) -> impl IntoElement {
    let most = poll
        .options
        .iter()
        .map(|o| o.votes)
        .max()
        .unwrap_or(0)
        .max(1);
    let mine: Vec<usize> = (0..poll.options.len())
        .filter(|&ix| poll.options[ix].mine)
        .collect();
    div()
        .min_w(px(240.))
        .flex()
        .flex_col()
        .gap_2()
        .pt_1()
        .children(poll.options.iter().enumerate().map(|(ix, o)| {
            let share = o.votes as f32 / most as f32;
            // Clicking chooses this option, or takes it back if chosen.
            let choices: Vec<usize> = if o.mine {
                mine.iter().copied().filter(|&c| c != ix).collect()
            } else if poll.multiple {
                mine.iter().copied().chain([ix]).collect()
            } else {
                vec![ix]
            };
            let commands = commands.clone();
            div()
                .id(SharedString::from(format!("poll-{row}-{ix}")))
                .cursor_pointer()
                .rounded_md()
                .hover(|s| s.bg(rgba(0xffffff0a)))
                .on_click(move |_, _, _| {
                    let _ = commands.send(Command::Vote {
                        row,
                        choices: choices.clone(),
                    });
                })
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            div()
                                .w(px(14.))
                                .text_color(rgb(theme::accent()))
                                .child(if o.mine { "✓" } else { "" }),
                        )
                        .child(div().flex_1().child(o.name.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::muted()))
                                .child(o.votes.to_string()),
                        ),
                )
                .child(
                    div()
                        .ml(px(22.))
                        .h(px(4.))
                        .rounded_full()
                        .bg(rgb(theme::border()))
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(rgb(theme::accent()))
                                .w(gpui::relative(share)),
                        ),
                )
        }))
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::muted()))
                .child(match poll.voters {
                    0 => "No votes yet".to_owned(),
                    1 => "1 person voted".to_owned(),
                    n => format!("{n} people voted"),
                }),
        )
}

fn quote_block(q: &crate::model::Quote) -> impl IntoElement {
    div()
        .my_0p5()
        .pl_2()
        .pr_3()
        .py_1()
        .rounded_md()
        .border_l_2()
        .border_color(rgb(theme::accent()))
        .bg(rgb(theme::bg()))
        .text_xs()
        .flex()
        .flex_col()
        .children(q.author.clone().map(|a| {
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(theme::accent()))
                .child(a)
        }))
        .child(
            div()
                .text_color(rgb(theme::muted()))
                .truncate()
                .child(q.preview.clone()),
        )
}

/// Above the message box: what went wrong, and ✕.
fn problem_bar(problem: SharedString, cx: &mut Context<Wasabi>) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_3()
        .text_sm()
        .text_color(rgb(theme::danger()))
        .child(div().flex_1().child(problem))
        .child(
            div()
                .id("dismiss-problem")
                .px_2()
                .cursor_pointer()
                .text_color(rgb(theme::muted()))
                .hover(|s| s.text_color(rgb(theme::text())))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.problem = None;
                    cx.notify();
                }))
                .child("✕"),
        )
}

/// Above the message box while replying or editing: the message, and ✕.
fn compose_bar(m: &Message, editing: bool, cx: &mut Context<Wasabi>) -> impl IntoElement {
    use gpui::AnimationExt;
    let author = if m.from_me {
        "You".to_owned()
    } else {
        m.sender_name
            .clone()
            .unwrap_or_else(|| crate::store::display_jid(&m.sender_jid))
    };
    let preview = crate::store::preview(m.kind, m.body.as_deref());
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(quote_block(&crate::model::Quote {
                    msg_id: m.msg_id.clone(),
                    author: Some(if editing {
                        "Editing message".to_owned()
                    } else {
                        format!("Replying to {author}")
                    }),
                    preview,
                })),
        )
        .child(
            div()
                .id("cancel-compose")
                .px_2()
                .cursor_pointer()
                .text_color(rgb(theme::muted()))
                .hover(|s| s.text_color(rgb(theme::text())))
                .on_click(cx.listener(|this, _, _, cx| this.cancel_compose(cx)))
                .child("✕"),
        )
        .with_animation(
            ("quote-appear", m.row as u64),
            motion::BUTTON.animation(),
            motion::rise,
        )
}

/// Height of a row in the chat list.
const CHAT_ROW: f32 = 86.;

/// The quick reactions offered by the picker.
const QUICK_REACTIONS: [&str; 6] = ["👍", "❤️", "😂", "😮", "😢", "🙏"];

/// What a message row needs besides the message.
struct Row<'a> {
    portraits: &'a Entity<portrait::Portraits>,
    album: &'a [Message],
    width: f32,
    busy: bool,
    /// The voice note player, on the row that is playing.
    player: Option<&'a crate::playback::Player>,
    own_jid: Option<&'a str>,
    once: bool,
    is_group: bool,
    /// Jumped to from search.
    emphasis: f32,
    entrance: f32,
    /// Hidden by a plugin, but the user asked to see it.
    revealed: bool,
    commands: &'a UnboundedSender<Command>,
    view: &'a WeakEntity<Wasabi>,
}

/// A message a plugin hid: one line saying so, which shows it on click.
fn hidden_line(m: &Message, by: &str, view: &WeakEntity<Wasabi>) -> impl IntoElement {
    let (row, view) = (m.row, view.clone());
    div().py_1().flex().justify_center().child(
        div()
            .id(("hidden", row as u64))
            .px_3()
            .py_0p5()
            .rounded_md()
            .cursor_pointer()
            .text_xs()
            .text_color(rgb(theme::muted()))
            .hover(|s| s.bg(rgb(theme::raised())))
            .on_click(move |_, _, cx| {
                view.update(cx, |this, cx| {
                    this.revealed.insert(row);
                    cx.notify();
                })
                .ok();
            })
            .child(format!("1 message hidden by {by} · Show")),
    )
}

/// React with `emoji`, or take it back if it's already our reaction.
fn toggle_reaction(m: &Message, emoji: &str, commands: &UnboundedSender<Command>) {
    let mine = m.reactions.iter().any(|r| r.mine && r.emoji == emoji);
    let _ = commands.send(Command::React {
        row: m.row,
        emoji: if mine {
            String::new()
        } else {
            emoji.to_owned()
        },
    });
}

// Some Linux font stacks supply a monochrome heart even with the
// emoji presentation selector. Keep the red heart distinct from black.
fn reaction_glyph(emoji: &str) -> gpui::Div {
    div()
        .text_base()
        .when(matches!(emoji, "❤️" | "❤"), |d| {
            d.text_color(rgb(0xe3404b))
        })
        .child(emoji.to_owned())
}

/// The reactions under a bubble: one pill per emoji, ours outlined.
fn reaction_pills(m: &Message, commands: &UnboundedSender<Command>) -> Option<impl IntoElement> {
    if m.reactions.is_empty() {
        return None;
    }
    Some(
        div()
            .flex()
            .gap_1()
            .flex_wrap()
            .mt(px(-2.))
            .px_2()
            .children(m.reactions.iter().enumerate().map(|(i, r)| {
                let commands = commands.clone();
                let message = m.clone();
                let emoji = r.emoji.clone();
                div()
                    .id(("reaction", (m.row as u64) << 8 | i as u64))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .h(px(28.))
                    .shadow_sm()
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(if r.mine {
                        theme::accent()
                    } else {
                        theme::border()
                    }))
                    .bg(rgb(theme::raised()))
                    .text_xs()
                    .cursor_pointer()
                    .on_click(move |_, _, _| toggle_reaction(&message, &emoji, &commands))
                    .child(reaction_glyph(&r.emoji))
                    .when(r.count > 1, |d| {
                        d.child(
                            div()
                                .text_color(rgb(theme::muted()))
                                .child(r.count.to_string()),
                        )
                    })
            })),
    )
}

/// How long WhatsApp lets a message be edited, and deleted for everyone.
const EDIT_WINDOW_SECS: i64 = 15 * 60;
const REVOKE_WINDOW_SECS: i64 = 48 * 3600;

fn message_row(
    m: &Message,
    prev: Option<&Message>,
    row: Row<'_>,
    window: &mut Window,
    cx: &mut gpui::App,
) -> gpui::AnyElement {
    let Row {
        is_group,
        commands,
        view,
        ..
    } = row;
    let plugin = m.plugin.clone().unwrap_or_default();
    if let Some(by) = plugin.hidden_by.clone().filter(|_| !row.revealed) {
        return hidden_line(m, &by, view).into_any_element();
    }
    let retryable =
        m.from_me && m.kind == Kind::Text && matches!(m.status, Status::Failed | Status::Unknown);
    let new_day = prev.is_none_or(|p| day(p.ts) != day(m.ts));
    let same_sender = !new_day
        && prev.is_some_and(|p| {
            p.kind != Kind::Album && p.from_me == m.from_me && p.sender_jid == m.sender_jid
        });
    let inline = m.has_original && matches!(m.kind, Kind::Image | Kind::Sticker);
    // No text of its own: show the type label as a muted placeholder.
    let placeholder = m.kind != Kind::Text && m.body.is_none();
    let text: String = match (&m.body, m.kind) {
        _ if plugin.replaced.is_some() => plugin.replaced.clone().unwrap_or_default().0,
        (Some(b), _) if inline => b.clone(),
        (Some(b), Kind::Text | Kind::Document) => b.clone(),
        (Some(b), k) => format!("{} · {b}", k.label()),
        (None, k) => k.label().to_owned(),
    };
    let mut meta = short_clock(m.ts);
    if m.edited {
        meta = format!("Edited · {meta}");
    }
    if let Some((_, by)) = &plugin.replaced {
        meta = format!("Changed by {by} · {meta}");
    }

    let grouped = !row.album.is_empty();
    let compact = (m.kind == Kind::Text || (grouped && m.body.is_some()))
        && m.details.link.is_none()
        && !m.forwarded
        && m.quote.is_none()
        && plugin.notes.is_empty()
        && !retryable;
    let author = m
        .sender_name
        .clone()
        .unwrap_or_else(|| crate::store::display_jid(&m.sender_jid));
    let hue = m
        .sender_jid
        .bytes()
        .fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32))
        % 360;
    let colors = if theme::current().text > 0x888888 {
        [0xa998ff, 0x79c9ff, 0x64d5bb, 0xff9e99, 0xffbb74, 0xfca7df]
    } else {
        [0x7738c2, 0x0068a0, 0x007768, 0xc44231, 0x955800, 0xaf316c]
    };
    let name_color = rgb(colors[hue as usize % colors.len()]);
    let bubble = div()
        .max_w_full()
        .min_w_0()
        .px_3()
        .py(px(10.))
        .rounded(px(13.))
        .shadow_sm()
        .bg(rgb(if m.from_me {
            theme::bubble_out()
        } else {
            theme::bubble_in()
        }))
        .flex()
        .flex_col()
        .gap_0p5()
        .when(is_group && !m.from_me && !same_sender, |d| {
            d.child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(name_color)
                    .child(author.clone()),
            )
        })
        .when(m.forwarded, |d| {
            d.child(
                div()
                    .text_xs()
                    .italic()
                    .text_color(rgb(theme::muted()))
                    .child("↪ Forwarded"),
            )
        })
        .children(m.quote.as_ref().map(|quote| {
            let view = view.clone();
            let reply = m.row;
            div()
                .id(("jump-to-quote", reply as u64))
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    view.update(cx, |this, cx| this.jump_to_quote(reply, cx))
                        .ok();
                })
                .child(quote_block(quote))
        }))
        .children(
            m.details
                .link
                .as_ref()
                .map(|link| media::link_card(m.row, link, window, cx)),
        )
        .when(inline && !grouped, |d| {
            d.child(media::tile(m, None, commands, view, window, cx))
        })
        .when(m.kind == Kind::Document, |d| {
            d.child(files::document(m, row.busy, view))
        })
        .when(compact, |d| {
            d.child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .gap_3()
                    .child(div().min_w_0().child(rich_text(m.row, &text)))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .gap_1()
                            .items_center()
                            .text_size(px(11.))
                            .text_color(rgb(theme::muted()))
                            .when(m.starred, |d| d.child(star_mark()))
                            .child(meta.clone())
                            .when(m.from_me, |d| d.children(tick(Some(m.status)))),
                    ),
            )
        })
        .when(
            !compact
                && (!inline || m.body.is_some())
                && !(matches!(m.kind, Kind::Voice | Kind::Document) && m.body.is_none())
                && !(row.once || (row.busy && m.kind == Kind::ViewOnce)),
            |d| {
                d.child(
                    div()
                        .when(placeholder, |d| d.italic().text_color(rgb(theme::muted())))
                        .child(if placeholder {
                            text.into_any_element()
                        } else {
                            rich_text(m.row, &text)
                        }),
                )
            },
        )
        .children(m.poll.as_ref().map(|p| poll_block(m.row, p, commands)))
        .children(plugin.notes.iter().map(|(note, by)| {
            div()
                .mt_1()
                .pl_2()
                .border_l_2()
                .border_color(rgb(theme::border()))
                .text_xs()
                .text_color(rgb(theme::muted()))
                .child(format!("{note} — {by}"))
        }))
        .when(m.kind == Kind::Voice, |d| {
            let (jid, name) = match (m.from_me, row.own_jid) {
                (true, Some(own)) => (own, "You"),
                _ => (m.sender_jid.as_str(), author.as_str()),
            };
            let photo = portrait::portrait(row.portraits, commands, jid, name, 46., cx);
            d.child(files::voice(m, row.player, photo, view))
        })
        .when(
            (!grouped
                && m.has_original
                && matches!(
                    m.kind,
                    Kind::Image | Kind::Sticker | Kind::Video | Kind::Audio
                ))
                || (row.once || (row.busy && m.kind == Kind::ViewOnce)),
            |d| d.child(files::actions(m, view, row.busy)),
        )
        .when(!compact, |d| {
            d.child(
                div()
                    .flex()
                    .justify_end()
                    .gap_1()
                    .text_size(px(11.))
                    .text_color(rgb(theme::muted()))
                    // A voice note's clock sits under its waveform.
                    .when(m.kind == Kind::Voice, |d| {
                        d.child(
                            div()
                                .flex_1()
                                .pl(px(if m.from_me { 102. } else { 44. }))
                                .child(files::voice_clock(m, row.player, row.busy)),
                        )
                    })
                    .when(m.starred, |d| d.child(star_mark()))
                    .child(meta)
                    .when(
                        m.from_me
                            && m.has_original
                            && m.kind != Kind::Text
                            && matches!(m.status, Status::Failed | Status::Unknown),
                        |d| {
                            let commands = commands.clone();
                            let row = m.row;
                            d.child(
                                div()
                                    .id(("retry-media", row as u64))
                                    .cursor_pointer()
                                    .text_color(rgb(theme::accent()))
                                    .child("Send again")
                                    .on_click(move |_, _, _| {
                                        let _ = commands.send(Command::Retry { row });
                                    }),
                            )
                        },
                    )
                    .when(m.from_me, |d| d.children(tick(Some(m.status))))
                    .when(retryable, |d| {
                        d.child(
                            div()
                                .text_color(rgb(theme::accent()))
                                .child("· Tap to retry"),
                        )
                    }),
            )
        })
        .when(grouped, |d| {
            d.child(div().mx(px(-8.)).mb(px(-4.)).mt_1().child(media::collage(
                row.album,
                (row.width - 130.).clamp(160., 384.),
                &row,
                window,
                cx,
            )))
        });
    // Floating menus must not disturb the scroll anchor or bubble width.
    let actions = {
        let deleted = m.kind == Kind::Deleted;
        let button = |id: &'static str, label: Icon| {
            div()
                .id((id, m.row as u64))
                .px_1()
                .cursor_pointer()
                .text_color(rgb(theme::muted()))
                .hover(|s| s.text_color(rgb(theme::accent())))
                .child(icon(label, 15.))
        };
        let (reply_view, react_view, menu_view) = (view.clone(), view.clone(), view.clone());
        let (message, row_id) = (m.clone(), m.row);
        div()
            .flex()
            .gap_1()
            .when(row.width < 530. || grouped, |d| d.flex_col())
            .flex_none()
            .opacity(0.)
            .group_hover("message", |s| s.opacity(1.))
            .when(!deleted, |d| {
                d.child(
                    button("react", Icon::FaceSlightlySmiling).on_click(move |event, w, cx| {
                        react_view
                            .update(cx, |this, cx| {
                                this.show_popup(
                                    popup::Target::Reactions(row_id),
                                    event.position(),
                                    w,
                                    cx,
                                )
                            })
                            .ok();
                    }),
                )
                .child(button("reply", Icon::Reply).on_click(move |_, window, cx| {
                    let message = message.clone();
                    reply_view
                        .update(cx, |this, cx| this.start_reply(message, window, cx))
                        .ok();
                }))
            })
            .child(
                button("menu", Icon::ChevronDown).on_click(move |event, w, cx| {
                    menu_view
                        .update(cx, |this, cx| {
                            this.show_popup(popup::Target::Message(row_id), event.position(), w, cx)
                        })
                        .ok();
                }),
            )
    };
    let bubble = if retryable {
        let row = m.row;
        let commands = commands.clone();
        bubble
            .id(("msg", row as u64))
            .cursor_pointer()
            .on_click(move |_, _, _| {
                let _ = commands.send(Command::Retry { row });
            })
            .into_any_element()
    } else {
        bubble.into_any_element()
    };
    // The bubble with its reactions hanging off the bottom edge.
    let menu_view = view.clone();
    let id = m.row;
    let bubble = div()
        .on_mouse_down(gpui::MouseButton::Right, move |event, w, cx| {
            menu_view
                .update(cx, |this, cx| {
                    this.show_popup(popup::Target::Message(id), event.position, w, cx)
                })
                .ok();
        })
        .min_w_0()
        .max_w(gpui::relative(if grouped { 0.91 } else { 0.76 }))
        .when(row.entrance < 1., |d| {
            d.relative()
                .top(px(9. * (1. - row.entrance)))
                .opacity(0.4 + 0.6 * row.entrance)
        })
        .flex()
        .flex_col()
        .when(m.from_me, |d| d.items_end())
        .when(!m.from_me, |d| d.items_start())
        .child(bubble)
        .children(reaction_pills(m, commands));

    div()
        .w_full()
        .flex()
        .flex_col()
        .pt(if same_sender { px(3.) } else { px(14.) })
        .when(new_day, |d| {
            d.child(
                div().w_full().flex().justify_center().py_2().child(
                    div()
                        .px_3()
                        .py_0p5()
                        .rounded_full()
                        .shadow_sm()
                        .bg(rgb(theme::panel()))
                        .text_xs()
                        .py_1()
                        .child(day_label(m.ts)),
                ),
            )
        })
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .group("message")
                .when(row.emphasis > 0., |d| {
                    d.rounded_lg()
                        .bg(rgba((theme::accent() << 8) | (50. * row.emphasis) as u32))
                })
                .when(is_group && !m.from_me, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .size(px(32.))
                            .self_start()
                            .when(!same_sender, |d| {
                                d.child(portrait::portrait(
                                    row.portraits,
                                    commands,
                                    &m.sender_jid,
                                    &author,
                                    32.,
                                    cx,
                                ))
                            }),
                    )
                })
                .when(m.from_me, |d| d.justify_end())
                // The actions sit on the inner side of the bubble.
                .map(|d| {
                    if m.from_me {
                        d.child(actions).child(bubble)
                    } else {
                        d.child(bubble).child(actions)
                    }
                }),
        )
        .into_any_element()
}

/// Message text with WhatsApp formatting applied and links clickable.
fn rich_text(row: i64, text: &str) -> gpui::AnyElement {
    let f = crate::format::parse(text);
    if f.runs.is_empty() {
        return f.text.into_any_element();
    }
    let highlights: Vec<_> = f
        .runs
        .iter()
        .map(|(range, m)| {
            let mut style = gpui::HighlightStyle::default();
            if m.bold {
                style.font_weight = Some(gpui::FontWeight::BOLD);
            }
            if m.italic {
                style.font_style = Some(gpui::FontStyle::Italic);
            }
            if m.strike {
                style.strikethrough = Some(gpui::StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                });
            }
            if m.mono {
                style.background_color = Some(rgba(0xffffff14).into());
            }
            if m.link {
                style.color = Some(rgb(theme::link()).into());
                style.underline = Some(gpui::UnderlineStyle {
                    thickness: px(1.),
                    color: None,
                    wavy: false,
                });
            }
            (range.clone(), style)
        })
        .collect();
    let styled = gpui::StyledText::new(f.text).with_highlights(highlights);
    if f.links.is_empty() {
        return styled.into_any_element();
    }
    let (ranges, urls): (Vec<_>, Vec<_>) = f.links.into_iter().unzip();
    gpui::InteractiveText::new(("text", row as u64), styled)
        .on_click(ranges, move |ix, _, cx| cx.open_url(&urls[ix]))
        .into_any_element()
}

/// The delivery mark for an outgoing message, coloured by state.
/// Starred messages show a small star before their time, as on the phone.
fn star_mark() -> gpui::Svg {
    icon(Icon::Star, 11.).mt(px(1.))
}

fn tick(status: Option<Status>) -> Option<gpui::Div> {
    let (mark, color) = match status? {
        Status::Queued => ("🕓", theme::muted()),
        Status::Sent => ("✓", theme::muted()),
        Status::Delivered => ("✓✓", theme::muted()),
        Status::Read | Status::Played => ("✓✓", theme::read()),
        Status::Failed => ("⚠ Not sent", theme::danger()),
        Status::Unknown => ("? Status unknown", theme::warn()),
    };
    Some(
        div()
            .flex_none()
            .flex()
            .items_center()
            .text_color(rgb(color))
            .map(|d| match mark {
                "✓" => d.child(icon(Icon::Check, 14.).text_color(rgb(color))),
                "✓✓" => d.child(icon(Icon::CheckCheck, 15.).text_color(rgb(color))),
                "🕓" => d.child(icon(Icon::Clock, 13.)),
                _ => d.child(mark),
            }),
    )
}

fn avatar(name: &str) -> impl IntoElement {
    avatar_size(name, 40.)
}
fn avatar_size(name: &str, diameter: f32) -> impl IntoElement {
    let initial: String = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "#".into());
    let hue = name
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32))
        % 360;
    div()
        .flex_none()
        .size(px(diameter))
        .text_color(rgb(0xffffff))
        .text_size(px(diameter * 0.38))
        .rounded_full()
        .bg(Hsla {
            h: hue as f32 / 360.,
            s: 0.35,
            l: 0.32,
            a: 1.,
        })
        .flex()
        .items_center()
        .justify_center()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(initial)
}

/// Draw a QR code as black squares on white.
fn qr_code(data: &str) -> impl IntoElement {
    let side = px(240.);
    let code = qrcode::QrCode::new(data.as_bytes()).ok();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let Some(code) = &code else { return };
            let width = code.width();
            let cell = bounds.size.width / width as f32;
            for (i, color) in code.to_colors().iter().enumerate() {
                if *color == qrcode::Color::Dark {
                    let (x, y) = ((i % width) as f32, (i / width) as f32);
                    let origin = point(bounds.origin.x + cell * x, bounds.origin.y + cell * y);
                    window.paint_quad(fill(
                        gpui::Bounds::new(origin, size(cell, cell)),
                        gpui::black(),
                    ));
                }
            }
        },
    )
    .size(side)
}

fn centered(child: impl IntoElement) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(child)
}

fn muted(text: &'static str) -> impl IntoElement {
    div().text_color(rgb(theme::muted())).child(text)
}

fn local(ts: i64) -> chrono::DateTime<chrono::Local> {
    chrono::DateTime::from_timestamp(ts, 0)
        .unwrap_or_default()
        .with_timezone(&chrono::Local)
}

fn day(ts: i64) -> chrono::NaiveDate {
    local(ts).date_naive()
}

fn short_clock(ts: i64) -> String {
    local(ts).format("%H:%M").to_string()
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
