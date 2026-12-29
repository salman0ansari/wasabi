//! Plugins: WASM components that see messages, add palette commands and
//! act through wasabi, each in its own sandbox on the plugin thread.
//!
//! A plugin lives in `~/.config/wasabi/plugins/<folder>/` as `plugin.toml`
//! (its id, name and the permissions it asks for) and `plugin.wasm`. It
//! runs only once the user enables it, which grants what it asks for; what
//! it was granted is kept in `~/.config/wasabi/plugins.toml`. Every call
//! into a plugin has a time and memory limit: one that overruns, traps or
//! fails to load is turned off and the user is told.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use futures::channel::mpsc::UnboundedSender as UiSender;

mod data;

use crate::model::ComposeKind;
use crate::wa::{Command, Update};

mod bindings {
    wasmtime::component::bindgen!({ path: "wit/wasabi.wit", world: "plugin" });
}

use bindings::Plugin;
use bindings::wasabi::plugin::{host as wit_host, types as wit_types};
use wit_types::{Display, Message as PluginMessage, Signal as WitSignal};

/// What a plugin may ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    /// See new messages and change how they're shown.
    Messages,
    /// Send messages on its own.
    Send,
    /// Add palette commands and fill the message box.
    Ui,
    /// Stop read receipts, typing or online status from going out.
    Signals,
    /// Read chats and contacts; pin, mute, archive or mark chats unread.
    Chats,
    /// Read photos and files; attach files to what it sends.
    Media,
    /// Reach the web, only at the domains its manifest lists.
    Network,
}

impl Permission {
    pub fn describe(self) -> &'static str {
        match self {
            Permission::Messages => "Read new messages and change how they're shown",
            Permission::Send => "Send messages on your behalf",
            Permission::Ui => "Add commands and fill in the message box",
            Permission::Signals => "Stop read receipts, typing or online status from being sent",
            Permission::Chats => "See your chats and contacts, and pin, mute or archive chats",
            Permission::Media => "Open photos and files, and attach files to what it sends",
            Permission::Network => "Reach these websites:",
        }
    }
}

/// `plugin.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    /// The name of its panel, if it has one: the palette offers "Open" it.
    #[serde(default)]
    pub panel: Option<String>,
    /// The only hosts it may reach, such as `api.example.com`, or
    /// `*.example.com` for its subdomains.
    #[serde(default)]
    pub network: Vec<String>,
    /// Business messages it adds to the + menu. wasabi draws the form and
    /// sends only when the user presses Send.
    #[serde(default)]
    pub compose: Vec<ComposeKind>,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest> {
        let mut m: Manifest = toml::from_str(text)?;
        m.compose.sort();
        m.compose.dedup();
        if !m.compose.is_empty()
            && !(m.permissions.contains(&Permission::Ui)
                && m.permissions.contains(&Permission::Send))
        {
            bail!("compose entries need the ui and send permissions");
        }
        if m.id.is_empty()
            || !m
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            bail!("a plugin id is lowercase letters, digits and dashes");
        }
        for domain in &m.network {
            let name = domain.strip_prefix("*.").unwrap_or(domain);
            if name.split('.').count() < 2
                || !name.split('.').all(|part| {
                    !part.is_empty()
                        && part
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                })
            {
                bail!("{domain:?} isn't a domain like api.example.com or *.example.com");
            }
        }
        if m.network.is_empty() == m.permissions.contains(&Permission::Network) {
            bail!("the network permission and the network list go together");
        }
        Ok(m)
    }
}

/// What the user allowed one plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grant {
    pub enabled: bool,
    pub permissions: Vec<Permission>,
    /// The chats it may see and send to; empty for all.
    pub chats: Vec<String>,
    /// The domains it may reach, as approved.
    pub domains: Vec<String>,
}

/// `~/.config/wasabi/plugins.toml`: each plugin's grant, by id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Grants(pub BTreeMap<String, Grant>);

impl Grants {
    fn path() -> PathBuf {
        config_dir().join("plugins.toml")
    }

    pub fn load() -> Grants {
        match std::fs::read_to_string(Self::path()) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                log::warn!("ignoring unreadable plugins.toml: {e}");
                Grants::default()
            }),
            Err(_) => Grants::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("wasabi")
}

/// A plugin found on disk.
#[derive(Clone, Debug)]
pub struct Found {
    pub manifest: Manifest,
    pub wasm: PathBuf,
}

/// Every plugin folder with a readable manifest and a component, by id.
/// Broken folders are logged and skipped.
pub fn discover(root: &Path) -> Vec<Found> {
    let Ok(dirs) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found: Vec<Found> = dirs
        .flatten()
        .filter_map(|d| {
            let dir = d.path();
            let manifest = std::fs::read_to_string(dir.join("plugin.toml"))
                .context("no plugin.toml")
                .and_then(|t| Manifest::parse(&t));
            let wasm = dir.join("plugin.wasm");
            match manifest {
                Ok(manifest) if wasm.is_file() => Some(Found { manifest, wasm }),
                Ok(_) => {
                    log::warn!("plugin in {} has no plugin.wasm", dir.display());
                    None
                }
                Err(e) => {
                    log::warn!("skipping plugin folder {}: {e:#}", dir.display());
                    None
                }
            }
        })
        .collect();
    found.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    found.dedup_by(|a, b| a.manifest.id == b.manifest.id);
    found
}

pub fn plugins_dir() -> PathBuf {
    config_dir().join("plugins")
}

/// A palette entry offered by a plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCommand {
    pub plugin: String,
    pub id: String,
    pub title: String,
    pub shortcut: Option<String>,
}

/// A plugin's panel, ready to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Panel {
    pub title: String,
    pub items: Vec<PanelItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelItem {
    Heading(String),
    Text(String),
    Muted(String),
    Button {
        id: String,
        label: String,
    },
    Field {
        id: String,
        placeholder: String,
        value: String,
    },
    Divider,
    Row(Vec<PanelPiece>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelPiece {
    Text(String),
    Muted(String),
    Button { id: String, label: String },
}

#[derive(Clone, Debug)]
pub enum PanelEvent {
    Click(String),
    Submit(String, String),
}

/// A panel a running plugin offers: plugin id and name.
#[derive(Clone, Debug)]
pub struct PanelEntry {
    pub plugin: String,
    pub name: String,
}

/// A business message a running plugin adds to the + menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposeEntry {
    pub kind: ComposeKind,
    /// The chats the plugin is limited to; None for all.
    pub chats: Option<HashSet<String>>,
}

impl ComposeEntry {
    pub fn offered_in(&self, chat: &str) -> bool {
        self.chats.as_ref().is_none_or(|c| c.contains(chat))
    }
}

/// What a plugin's `compose` list amounts to, given what it was granted: its
/// entries need both `ui` and `send`.
fn compose_entries(
    listed: &[ComposeKind],
    granted: &HashSet<Permission>,
    chats: &Option<HashSet<String>>,
) -> Vec<ComposeEntry> {
    if !granted.contains(&Permission::Ui) || !granted.contains(&Permission::Send) {
        return Vec::new();
    }
    listed
        .iter()
        .map(|&kind| ComposeEntry {
            kind,
            chats: chats.clone(),
        })
        .collect()
}

/// The longest note under a message: room for a long one kept after its
/// deletion.
const NOTE_TEXT: usize = 4000;

/// The most a panel may hold.
const PANEL_ITEMS: usize = 200;
const PANEL_TEXT: usize = 2000;

fn clip(s: String) -> String {
    if s.len() <= PANEL_TEXT {
        s
    } else {
        s.chars().take(PANEL_TEXT).collect()
    }
}

impl From<wit_types::Panel> for Panel {
    fn from(p: wit_types::Panel) -> Panel {
        use wit_types::{Item, Piece};
        let piece = |p: Piece| match p {
            Piece::Text(t) => PanelPiece::Text(clip(t)),
            Piece::Muted(t) => PanelPiece::Muted(clip(t)),
            Piece::Button(b) => PanelPiece::Button {
                id: clip(b.id),
                label: clip(b.label),
            },
        };
        Panel {
            title: p.title.chars().take(80).collect(),
            items: p
                .items
                .into_iter()
                .take(PANEL_ITEMS)
                .map(|item| match item {
                    Item::Heading(t) => PanelItem::Heading(clip(t)),
                    Item::Text(t) => PanelItem::Text(clip(t)),
                    Item::Muted(t) => PanelItem::Muted(clip(t)),
                    Item::Button(b) => PanelItem::Button {
                        id: clip(b.id),
                        label: clip(b.label),
                    },
                    Item::Field(f) => PanelItem::Field {
                        id: clip(f.id),
                        placeholder: clip(f.placeholder),
                        value: clip(f.value),
                    },
                    Item::Divider => PanelItem::Divider,
                    Item::Row(pieces) => {
                        PanelItem::Row(pieces.into_iter().take(12).map(piece).collect())
                    }
                })
                .collect(),
        }
    }
}

/// How a plugin asked for a message to be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    Hide,
    Replace(String),
    Note(String),
}

/// A new message, for plugins that may see its chat.
#[derive(Clone, Debug)]
pub struct NewMessage {
    pub chat: String,
    pub chat_name: String,
    pub sender: String,
    pub sender_name: String,
    pub from_me: bool,
    pub id: String,
    pub ts: i64,
    pub kind: String,
    pub text: Option<String>,
}

/// Something wasabi is about to tell others, which plugins may hold back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    Read(String),
    Typing(String),
    Online,
}

impl Signal {
    fn chat(&self) -> Option<&str> {
        match self {
            Signal::Read(chat) | Signal::Typing(chat) => Some(chat),
            Signal::Online => None,
        }
    }
}

/// Whether the plugins let this signal go out. Yes when none objects, none
/// is running, or they take too long to answer.
pub async fn allows(signal: Signal) -> bool {
    let (reply, answer) = tokio::sync::oneshot::channel();
    request(Request::Signal { signal, reply });
    tokio::time::timeout(Duration::from_secs(1), answer)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(true)
}

pub enum Request {
    /// Read the plugin folder and grants again, and start what's enabled.
    Reload,
    /// The user removed this plugin: stop it and drop what it saved.
    Forget(String),
    Message(NewMessage),
    Run {
        plugin: String,
        id: String,
        chat: Option<String>,
    },
    Signal {
        signal: Signal,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    /// Open a plugin's panel, or tell it what the user did in it.
    Panel {
        plugin: String,
        chat: Option<String>,
        event: Option<PanelEvent>,
    },
}

/// How long one call into a plugin may run.
const CALL_LIMIT: Duration = Duration::from_millis(500);
/// Past this, reading or writing saved data is the disk's doing.
const SLOW_DISK: Duration = Duration::from_millis(50);
/// How often the clock that enforces it ticks.
const TICK: Duration = Duration::from_millis(10);
/// The most memory one plugin may hold.
const MEMORY_LIMIT: usize = 64 << 20;
/// Sends one plugin may make in a minute.
const SENDS_PER_MINUTE: usize = 5;
/// The largest file a plugin may read.
const MEDIA_LIMIT: usize = 16 << 20;
/// How long a plugin waits for a download.
const DOWNLOAD_WAIT: Duration = Duration::from_secs(60);
/// Web requests one plugin may make in a minute.
const FETCHES_PER_MINUTE: usize = 60;
const FETCH_UP: usize = 4 << 20;
const FETCH_DOWN: u64 = 8 << 20;
/// Chat actions (pin, mute, ...) one plugin may take in a minute.
const ACTIONS_PER_MINUTE: usize = 20;

/// The plugin thread's requests, once it's started.
static REQUESTS: std::sync::OnceLock<std::sync::Mutex<mpsc::Sender<Request>>> =
    std::sync::OnceLock::new();

/// Hand a request to the plugin thread, if it's running.
pub fn request(r: Request) {
    if let Some(tx) = REQUESTS.get()
        && let Ok(tx) = tx.lock()
    {
        let _ = tx.send(r);
    }
}

/// Start the plugin thread; it runs for the rest of the process.
pub fn start(ui: UiSender<Update>, wa: tokio::sync::mpsc::UnboundedSender<Command>, db: PathBuf) {
    let (tx, rx) = mpsc::channel();
    if REQUESTS.set(std::sync::Mutex::new(tx)).is_err() {
        return;
    }
    std::thread::Builder::new()
        .name("wasabi-plugins".into())
        .spawn(move || {
            let mut host = Host {
                engine: None,
                ui,
                wa,
                db,
                running: Vec::new(),
                composing: Vec::new(),
            };
            host.reload();
            for request in rx {
                match request {
                    Request::Reload => host.reload(),
                    Request::Forget(plugin) => host.forget(&plugin),
                    Request::Message(m) => host.message(&m),
                    Request::Run { plugin, id, chat } => host.run(&plugin, &id, chat.as_deref()),
                    Request::Signal { signal, reply } => {
                        let _ = reply.send(host.signal(&signal));
                    }
                    Request::Panel {
                        plugin,
                        chat,
                        event,
                    } => host.panel(&plugin, chat.as_deref(), event),
                }
            }
        })
        .expect("spawn plugin thread");
}

fn engine() -> Result<Engine> {
    let mut config = Config::new();
    config.epoch_interruption(true);
    config.wasm_component_model(true);
    Engine::new(&config).map_err(why)
}

/// What went wrong in a plugin, said plainly.
fn why(e: wasmtime::Error) -> anyhow::Error {
    match e.downcast_ref::<wasmtime::Trap>() {
        Some(wasmtime::Trap::Interrupt) => anyhow::anyhow!("it took too long"),
        Some(trap) => anyhow::anyhow!("it crashed ({trap})"),
        None => anyhow::anyhow!("{e:#}"),
    }
}

/// What a running plugin's sandbox holds.
struct State {
    id: String,
    granted: HashSet<Permission>,
    /// The chats it may see and send to; None for all.
    chats: Option<HashSet<String>>,
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    sent: VecDeque<Instant>,
    acted: VecDeque<Instant>,
    fetched: VecDeque<Instant>,
    /// Time spent waiting in wasabi (downloads, web requests) since the
    /// time limit was last checked: it doesn't count against the plugin.
    waited: Duration,
    domains: Vec<String>,
    agent: Option<ureq::Agent>,
    /// wasabi's database, opened read-only when first needed.
    db: PathBuf,
    store: Option<crate::store::Store>,
    ui: UiSender<Update>,
    wa: tokio::sync::mpsc::UnboundedSender<Command>,
}

impl State {
    fn may_see(&self, chat: &str) -> bool {
        self.chats.as_ref().is_none_or(|c| c.contains(chat))
    }

    fn may(&self, p: Permission) -> Result<(), String> {
        if self.granted.contains(&p) {
            Ok(())
        } else {
            Err(format!(
                "this plugin may not: {}",
                p.describe().to_lowercase()
            ))
        }
    }

    /// A slow disk doesn't count against the plugin. Quick calls do, so one
    /// that saves in a loop is still stopped.
    fn forgive(&mut self, started: Instant) {
        let took = started.elapsed();
        if took > SLOW_DISK {
            self.waited += took;
        }
    }

    fn store(&mut self) -> Result<&crate::store::Store, String> {
        if self.store.is_none() {
            let store = crate::store::Store::open_read(&self.db)
                .map_err(|e| format!("chats aren't available: {e}"))?;
            self.store = Some(store);
        }
        Ok(self.store.as_ref().expect("just opened"))
    }
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl wit_types::Host for State {}

impl wit_host::Host for State {
    fn log(&mut self, text: String) {
        let text: String = text.chars().take(500).collect();
        log::info!("plugin {}: {text}", self.id);
    }

    fn send_text(&mut self, chat: String, text: String) -> Result<(), String> {
        if !self.granted.contains(&Permission::Send) {
            return Err("this plugin may not send messages".into());
        }
        if !self.may_see(&chat) {
            return Err("that chat is outside this plugin's chats".into());
        }
        if text.trim().is_empty() {
            return Err("nothing to send".into());
        }
        if !rate_ok(&mut self.sent, Instant::now(), SENDS_PER_MINUTE) {
            return Err(format!("at most {SENDS_PER_MINUTE} messages a minute"));
        }
        self.wa
            .send(Command::SendText {
                chat,
                text,
                reply_to: None,
            })
            .map_err(|_| "wasabi is shutting down".to_owned())
    }

    fn list_chats(&mut self) -> Result<Vec<wit_types::Chat>, String> {
        self.may(Permission::Chats)?;
        let chats = self.store()?.chats().map_err(|e| e.to_string())?;
        Ok(chats
            .into_iter()
            .filter(|c| self.may_see(&c.jid))
            .map(|c| wit_types::Chat {
                id: c.jid,
                name: c.name,
                is_group: c.is_group,
                unread: c.unread,
                pinned: c.pinned,
                archived: c.archived,
                muted: c.muted,
                last_activity: c.last_ts,
            })
            .collect())
    }

    fn list_contacts(&mut self) -> Result<Vec<wit_types::Contact>, String> {
        self.may(Permission::Chats)?;
        let contacts = self
            .store()?
            .saved_contacts(5000)
            .map_err(|e| e.to_string())?;
        Ok(contacts
            .into_iter()
            .map(|m| wit_types::Contact {
                id: m.jid,
                name: m.name,
            })
            .collect())
    }

    fn act_on_chat(&mut self, chat: String, action: wit_types::ChatAction) -> Result<(), String> {
        use crate::wa::ChatAction;
        use wit_types::ChatAction as Act;
        self.may(Permission::Chats)?;
        if !self.may_see(&chat) {
            return Err("that chat is outside this plugin's chats".into());
        }
        if !rate_ok(&mut self.acted, Instant::now(), ACTIONS_PER_MINUTE) {
            return Err(format!(
                "at most {ACTIONS_PER_MINUTE} chat actions a minute"
            ));
        }
        let action = match action {
            Act::Pin => ChatAction::Pin(true),
            Act::Unpin => ChatAction::Pin(false),
            Act::Archive => ChatAction::Archive(true),
            Act::Unarchive => ChatAction::Archive(false),
            Act::Mute => ChatAction::Mute(-1),
            Act::Unmute => ChatAction::Mute(0),
            Act::MarkUnread => ChatAction::MarkUnread,
        };
        self.wa
            .send(Command::ChatAction { chat, action })
            .map_err(|_| "wasabi is shutting down".to_owned())
    }

    fn read_media(&mut self, chat: String, id: String) -> Result<wit_types::Media, String> {
        use crate::model::Kind;
        self.may(Permission::Media)?;
        if !self.may_see(&chat) {
            return Err("that chat is outside this plugin's chats".into());
        }
        let (key, kind) = self
            .store()?
            .media_key_of(&chat, &id)
            .map_err(|e| e.to_string())?
            .ok_or("no such message")?;
        match kind {
            Kind::ViewOnce => return Err("view-once media stays private".into()),
            Kind::Image
            | Kind::Video
            | Kind::Voice
            | Kind::Audio
            | Kind::Sticker
            | Kind::Document => {}
            _ => return Err("that message has no media".into()),
        }
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        self.wa
            .send(Command::GetFile { key, kind, reply })
            .map_err(|_| "wasabi is shutting down".to_owned())?;
        // The plugin waits; nothing else runs in it meanwhile.
        let started = Instant::now();
        let file = loop {
            match answer.try_recv() {
                Ok(result) => break result,
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                    if started.elapsed() < DOWNLOAD_WAIT =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => {
                    self.waited += started.elapsed();
                    return Err("the download didn't finish".into());
                }
            }
        };
        self.waited += started.elapsed();
        let file = file.map_err(|e| match e {
            crate::media::LoadError::Unavailable => "that media is no longer available",
            crate::media::LoadError::Retry => "busy downloading; try again",
        })?;
        if file.bytes.len() > MEDIA_LIMIT {
            return Err(format!("larger than {} MiB", MEDIA_LIMIT >> 20));
        }
        Ok(wit_types::Media {
            kind: file.kind.as_str().to_owned(),
            bytes: file.bytes,
        })
    }

    fn send_file(
        &mut self,
        chat: String,
        name: String,
        bytes: Vec<u8>,
        kind: wit_types::AttachKind,
        caption: Option<String>,
    ) -> Result<(), String> {
        use crate::media::Pick;
        self.may(Permission::Media)?;
        self.may(Permission::Send)?;
        if !self.may_see(&chat) {
            return Err("that chat is outside this plugin's chats".into());
        }
        if bytes.is_empty() {
            return Err("the file is empty".into());
        }
        let name = crate::playback::filename(&name);
        let pick = match kind {
            wit_types::AttachKind::Photo => Pick::Media,
            wit_types::AttachKind::File => Pick::File,
            wit_types::AttachKind::Sticker => Pick::Sticker,
        };
        let mp4 = name.to_lowercase().ends_with(".mp4");
        let started = Instant::now();
        let file = crate::media::prepare_bytes(name, mp4, bytes, pick);
        self.waited += started.elapsed();
        let file = file.map_err(|e| e.to_string())?;
        if !rate_ok(&mut self.sent, Instant::now(), SENDS_PER_MINUTE) {
            return Err(format!("at most {SENDS_PER_MINUTE} messages a minute"));
        }
        self.wa
            .send(Command::SendFiles {
                chat,
                files: vec![file],
                caption: caption.filter(|c| !c.trim().is_empty()),
            })
            .map_err(|_| "wasabi is shutting down".to_owned())
    }

    fn fetch(
        &mut self,
        request: wit_types::HttpRequest,
    ) -> Result<wit_types::HttpResponse, String> {
        self.may(Permission::Network)?;
        let url = url::Url::parse(&request.url).map_err(|e| format!("bad url: {e}"))?;
        if url.scheme() != "https" {
            return Err("only https".into());
        }
        let host = url.host_str().unwrap_or_default().to_lowercase();
        if !self.domains.iter().any(|d| domain_matches(d, &host)) {
            return Err(format!("{host} isn't one of this plugin's approved sites"));
        }
        let method = request.method.to_uppercase();
        if !["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"].contains(&method.as_str()) {
            return Err(format!("method {method} isn't allowed"));
        }
        let body = request.body.unwrap_or_default();
        if body.len() > FETCH_UP {
            return Err(format!("requests are at most {} MiB", FETCH_UP >> 20));
        }
        if !rate_ok(&mut self.fetched, Instant::now(), FETCHES_PER_MINUTE) {
            return Err(format!("at most {FETCHES_PER_MINUTE} requests a minute"));
        }
        let mut builder = ureq::http::Request::builder()
            .method(method.as_str())
            .uri(url.as_str());
        for (name, value) in request.headers {
            if !name.eq_ignore_ascii_case("host") {
                builder = builder.header(name, value);
            }
        }
        let http = builder
            .body(body)
            .map_err(|e| format!("bad request: {e}"))?;
        let agent = self.agent.get_or_insert_with(|| {
            ureq::Agent::new_with_config(
                ureq::Agent::config_builder()
                    .https_only(true)
                    // A redirect could lead anywhere; the plugin decides.
                    .max_redirects(0)
                    .http_status_as_error(false)
                    .timeout_global(Some(Duration::from_secs(20)))
                    .user_agent("wasabi-plugin")
                    .build(),
            )
        });
        let started = Instant::now();
        let response = agent.run(http);
        let mut response = match response {
            Ok(r) => r,
            Err(e) => {
                self.waited += started.elapsed();
                return Err(e.to_string());
            }
        };
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let body = response
            .body_mut()
            .with_config()
            .limit(FETCH_DOWN)
            .read_to_vec();
        self.waited += started.elapsed();
        let body = body.map_err(|e| e.to_string())?;
        log::debug!("plugin {}: {method} {host} -> {status}", self.id);
        Ok(wit_types::HttpResponse {
            status,
            headers,
            body,
        })
    }

    fn saved(&mut self, key: String) -> Result<Option<String>, String> {
        let started = Instant::now();
        let value = data::get(&data::path(&self.db), &self.id, &key);
        self.forgive(started);
        value
    }

    fn save(&mut self, key: String, value: Option<String>) -> Result<(), String> {
        let started = Instant::now();
        let done = data::set(&data::path(&self.db), &self.id, &key, value.as_deref());
        self.forgive(started);
        done
    }

    fn set_draft(&mut self, text: String) -> Result<(), String> {
        if !self.granted.contains(&Permission::Ui) {
            return Err("this plugin may not use the message box".into());
        }
        let _ = self.ui.unbounded_send(Update::PluginDraft(text));
        Ok(())
    }
}

/// Whether `host` is the approved `domain`, or under it for `*.domain`.
fn domain_matches(domain: &str, host: &str) -> bool {
    match domain.strip_prefix("*.") {
        Some(base) => host
            .strip_suffix(base)
            .is_some_and(|sub| sub.ends_with('.')),
        None => host == domain,
    }
}

/// Count an action in the last minute's window; false once it holds `max`.
fn rate_ok(sent: &mut VecDeque<Instant>, now: Instant, max: usize) -> bool {
    while sent
        .front()
        .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
    {
        sent.pop_front();
    }
    if sent.len() >= max {
        return false;
    }
    sent.push_back(now);
    true
}

struct Running {
    id: String,
    name: String,
    panel: Option<String>,
    compose: Vec<ComposeKind>,
    store: Store<State>,
    plugin: Plugin,
}

struct Host {
    engine: Option<Engine>,
    ui: UiSender<Update>,
    wa: tokio::sync::mpsc::UnboundedSender<Command>,
    db: PathBuf,
    running: Vec<Running>,
    /// The + menu entries last told to the UI.
    composing: Vec<ComposeEntry>,
}

impl Host {
    fn reload(&mut self) {
        self.reload_grants(Grants::load());
    }

    fn reload_grants(&mut self, grants: Grants) {
        self.running.clear();
        if !grants.0.values().any(|g| g.enabled) {
            // The UI already starts with the built-in commands. After a
            // plugin has run, disabling it must also remove its menus.
            if self.engine.is_some() {
                self.publish_commands();
                self.publish_compose();
            }
            return;
        }
        for found in discover(&plugins_dir()) {
            let Some(grant) = grants.0.get(&found.manifest.id).filter(|g| g.enabled) else {
                continue;
            };
            match self.load(&found, grant) {
                Ok(running) => {
                    log::info!("plugin {} started", running.id);
                    self.running.push(running);
                }
                Err(e) => self.problem(&found.manifest.name, &e),
            }
        }
        self.publish_commands();
        self.publish_compose();
    }

    /// Stop a removed plugin first, so it can't save again, then drop its
    /// data. Turning off, updating and reinstalling don't come here.
    fn forget(&mut self, plugin: &str) {
        self.running.retain(|r| r.id != plugin);
        self.publish_compose();
        if let Err(e) = data::forget(&data::path(&self.db), plugin) {
            log::warn!("plugin {plugin}: {e}");
            let _ = self.ui.unbounded_send(Update::Problem(format!(
                "Couldn't delete what {plugin} saved: {e}"
            )));
        }
    }

    /// Tell the UI what the running plugins add to the + menu, if that
    /// changed.
    fn publish_compose(&mut self) {
        let now: Vec<ComposeEntry> = self
            .running
            .iter()
            .flat_map(|r| {
                let state = r.store.data();
                compose_entries(&r.compose, &state.granted, &state.chats)
            })
            .collect();
        if now != self.composing {
            self.composing = now.clone();
            let _ = self.ui.unbounded_send(Update::PluginCompose(now));
        }
    }

    fn load(&mut self, found: &Found, grant: &Grant) -> Result<Running> {
        // Pay for Wasmtime and its deadline thread only when an enabled
        // plugin is actually installed. Subsequent reloads reuse the engine.
        let runtime: &Engine = match &mut self.engine {
            Some(runtime) => runtime,
            slot => {
                let runtime = engine()?;
                start_clock(&runtime);
                slot.insert(runtime)
            }
        };
        let component = Component::from_file(runtime, &found.wasm)
            .map_err(|e| anyhow::anyhow!("not a WASM component: {e}"))?;
        let mut linker = Linker::new(runtime);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(why)?;
        Plugin::add_to_linker::<State, HasSelf<State>>(&mut linker, |s| s).map_err(why)?;
        // Only what it both asked for and was given.
        let granted = found
            .manifest
            .permissions
            .iter()
            .copied()
            .filter(|p| grant.permissions.contains(p))
            .collect();
        let state = State {
            id: found.manifest.id.clone(),
            granted,
            chats: (!grant.chats.is_empty()).then(|| grant.chats.iter().cloned().collect()),
            // No files, network, environment or standard streams.
            wasi: WasiCtx::builder().build(),
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new()
                .memory_size(MEMORY_LIMIT)
                .instances(16)
                .build(),
            sent: VecDeque::new(),
            acted: VecDeque::new(),
            fetched: VecDeque::new(),
            waited: Duration::ZERO,
            // Only what it both lists now and was approved for.
            domains: found
                .manifest
                .network
                .iter()
                .filter(|d| grant.domains.contains(d))
                .cloned()
                .collect(),
            agent: None,
            db: self.db.clone(),
            store: None,
            ui: self.ui.clone(),
            wa: self.wa.clone(),
        };
        let mut store = Store::new(runtime, state);
        store.limiter(|s| &mut s.limits);
        // Past the time limit: carry on only by as much as was spent
        // waiting on wasabi; the plugin's own code gets the full limit.
        store.epoch_deadline_callback(|mut s| {
            let waited = std::mem::take(&mut s.data_mut().waited);
            Ok(if waited.is_zero() {
                wasmtime::UpdateDeadline::Interrupt
            } else {
                wasmtime::UpdateDeadline::Continue(ticks(waited) + 1)
            })
        });
        let _clock = deadline(&mut store);
        let plugin = Plugin::instantiate(&mut store, &component, &linker).map_err(why)?;
        Ok(Running {
            id: found.manifest.id.clone(),
            name: found.manifest.name.clone(),
            panel: found.manifest.panel.clone(),
            compose: found.manifest.compose.clone(),
            store,
            plugin,
        })
    }

    /// Ask every running plugin with the `ui` permission for its commands.
    fn publish_commands(&mut self) {
        let mut all = Vec::new();
        let mut failed = Vec::new();
        for (ix, r) in self.running.iter_mut().enumerate() {
            if !r.store.data().granted.contains(&Permission::Ui) {
                continue;
            }
            let _clock = deadline(&mut r.store);
            match r.plugin.call_commands(&mut r.store) {
                Ok(commands) => all.extend(commands.into_iter().take(20).map(|c| PluginCommand {
                    plugin: r.id.clone(),
                    id: c.id,
                    title: c.title.chars().take(80).collect(),
                    shortcut: c.shortcut.filter(|k| !k.trim().is_empty() && k.len() < 40),
                })),
                Err(e) => failed.push((ix, e)),
            }
        }
        self.turn_off(failed);
        let panels = self
            .running
            .iter()
            .filter(|r| r.store.data().granted.contains(&Permission::Ui))
            .filter_map(|r| {
                Some(PanelEntry {
                    plugin: r.id.clone(),
                    name: r.panel.clone()?.chars().take(60).collect(),
                })
            })
            .collect();
        let _ = self.ui.unbounded_send(Update::PluginCommands(all, panels));
    }

    fn message(&mut self, m: &NewMessage) {
        let message = PluginMessage {
            chat: m.chat.clone(),
            chat_name: m.chat_name.clone(),
            sender: m.sender.clone(),
            sender_name: m.sender_name.clone(),
            from_me: m.from_me,
            id: m.id.clone(),
            timestamp: m.ts,
            kind: m.kind.clone(),
            text: m.text.clone(),
        };
        let mut failed = Vec::new();
        for (ix, r) in self.running.iter_mut().enumerate() {
            let state = r.store.data();
            if !state.granted.contains(&Permission::Messages) || !state.may_see(&m.chat) {
                continue;
            }
            let _clock = deadline(&mut r.store);
            let shown = match r.plugin.call_on_message(&mut r.store, &message) {
                Ok(Display::Keep) => None,
                Ok(Display::Hide) => Some(Shown::Hide),
                Ok(Display::Replace(text)) => Some(Shown::Replace(text)),
                Ok(Display::Note(text)) => {
                    Some(Shown::Note(text.chars().take(NOTE_TEXT).collect()))
                }
                Err(e) => {
                    failed.push((ix, e));
                    continue;
                }
            };
            if let Some(shown) = shown {
                let _ = self.wa.send(Command::PluginShown {
                    chat: m.chat.clone(),
                    sender: m.sender.clone(),
                    msg_id: m.id.clone(),
                    plugin: r.name.clone(),
                    shown,
                    deleted: m.kind == "deleted",
                });
            }
        }
        self.turn_off(failed);
    }

    /// Ask the plugins that filter signals; any one can hold it back.
    fn signal(&mut self, signal: &Signal) -> bool {
        let wit = match signal {
            Signal::Read(chat) => WitSignal::Read(chat.clone()),
            Signal::Typing(chat) => WitSignal::Typing(chat.clone()),
            Signal::Online => WitSignal::Online,
        };
        let mut allowed = true;
        let mut failed = Vec::new();
        for (ix, r) in self.running.iter_mut().enumerate() {
            let state = r.store.data();
            if !state.granted.contains(&Permission::Signals)
                || signal.chat().is_some_and(|c| !state.may_see(c))
            {
                continue;
            }
            let _clock = deadline(&mut r.store);
            match r.plugin.call_filter_signal(&mut r.store, &wit) {
                Ok(true) => {}
                Ok(false) => {
                    log::debug!("plugin {} held back {signal:?}", r.id);
                    allowed = false;
                    break;
                }
                Err(e) => failed.push((ix, e)),
            }
        }
        self.turn_off(failed);
        allowed
    }

    /// Ask a plugin for its panel, after an event or to open it.
    fn panel(&mut self, plugin: &str, chat: Option<&str>, event: Option<PanelEvent>) {
        let Some(ix) = self.running.iter().position(|r| r.id == plugin) else {
            return;
        };
        let r = &mut self.running[ix];
        if r.panel.is_none() || !r.store.data().granted.contains(&Permission::Ui) {
            return;
        }
        let chat = chat.filter(|c| r.store.data().may_see(c));
        let _clock = deadline(&mut r.store);
        let result = match event {
            None => r.plugin.call_panel(&mut r.store, chat),
            Some(event) => {
                let event = match event {
                    PanelEvent::Click(id) => wit_types::PanelEvent::Click(id),
                    PanelEvent::Submit(id, text) => wit_types::PanelEvent::Submit((id, text)),
                };
                r.plugin.call_on_panel_event(&mut r.store, &event, chat)
            }
        };
        match result {
            Ok(panel) => {
                let _ = self.ui.unbounded_send(Update::PluginPanel {
                    plugin: plugin.to_owned(),
                    panel: panel.map(Panel::from),
                });
            }
            Err(e) => {
                self.turn_off(vec![(ix, e)]);
                let _ = self.ui.unbounded_send(Update::PluginPanel {
                    plugin: plugin.to_owned(),
                    panel: None,
                });
            }
        }
    }

    fn run(&mut self, plugin: &str, id: &str, chat: Option<&str>) {
        let Some(ix) = self.running.iter().position(|r| r.id == plugin) else {
            return;
        };
        let r = &mut self.running[ix];
        // The open chat is only passed on if the plugin may see it.
        let chat = chat.filter(|c| r.store.data().may_see(c));
        let _clock = deadline(&mut r.store);
        if let Err(e) = r.plugin.call_run_command(&mut r.store, id, chat) {
            self.turn_off(vec![(ix, e)]);
        }
    }

    /// Stop the plugins that failed, and say why.
    fn turn_off(&mut self, mut failed: Vec<(usize, wasmtime::Error)>) {
        failed.sort_by_key(|(ix, _)| std::cmp::Reverse(*ix));
        for (ix, e) in failed {
            let r = self.running.remove(ix);
            self.problem(&r.name, &why(e));
        }
        self.publish_compose();
    }

    fn problem(&self, name: &str, e: &anyhow::Error) {
        log::warn!("plugin {name} stopped: {e:#}");
        let _ = self.ui.unbounded_send(Update::Problem(format!(
            "Plugin {name} was turned off: {e}"
        )));
    }
}

/// Calls into plugins under way; the clock only ticks while there are any.
static CALLS: AtomicUsize = AtomicUsize::new(0);
static CLOCK: std::sync::OnceLock<std::thread::Thread> = std::sync::OnceLock::new();
static CLOCKED: std::sync::Mutex<Vec<wasmtime::EngineWeak>> = std::sync::Mutex::new(Vec::new());

/// The clock calls run against: it passes their deadline. One thread for
/// the whole process, asleep while no call runs.
fn start_clock(engine: &Engine) {
    CLOCKED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(engine.weak());
    CLOCK.get_or_init(|| {
        std::thread::Builder::new()
            .name("wasabi-plugin-clock".into())
            .spawn(|| {
                loop {
                    if CALLS.load(Ordering::Acquire) == 0 {
                        std::thread::park();
                        continue;
                    }
                    CLOCKED
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .retain(|weak| match weak.upgrade() {
                            Some(engine) => {
                                engine.increment_epoch();
                                true
                            }
                            None => false,
                        });
                    std::thread::sleep(TICK);
                }
            })
            .expect("spawn the plugin clock")
            .thread()
            .clone()
    });
}

/// Keeps the clock ticking while a call runs.
struct Ticking;

impl Drop for Ticking {
    fn drop(&mut self) {
        CALLS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Give the next call its time limit, and keep the clock ticking until the
/// returned guard is dropped.
#[must_use]
fn deadline(store: &mut Store<State>) -> Ticking {
    store.data_mut().waited = Duration::ZERO;
    store.set_epoch_deadline(ticks(CALL_LIMIT));
    CALLS.fetch_add(1, Ordering::AcqRel);
    if let Some(clock) = CLOCK.get() {
        clock.unpark();
    }
    Ticking
}

/// Clock ticks in this long.
fn ticks(d: Duration) -> u64 {
    (d.as_millis() / TICK.as_millis()) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifests_need_a_plain_id() {
        let m =
            Manifest::parse("id = \"echo\"\nname = \"Echo\"\npermissions = [\"messages\", \"ui\"]")
                .unwrap();
        assert_eq!(m.permissions, [Permission::Messages, Permission::Ui]);
        assert!(Manifest::parse("id = \"Bad Id\"\nname = \"x\"").is_err());
        assert!(Manifest::parse("id = \"x\"\nname = \"x\"\npermissions = [\"root\"]").is_err());
    }

    #[test]
    fn domains_must_be_declared_and_match_exactly() {
        let parse = |extra: &str| Manifest::parse(&format!("id = \"x\"\nname = \"x\"\n{extra}"));
        assert!(parse("permissions = [\"network\"]\nnetwork = [\"api.example.com\"]").is_ok());
        assert!(parse("permissions = [\"network\"]").is_err());
        assert!(parse("network = [\"api.example.com\"]").is_err());
        assert!(parse("permissions = [\"network\"]\nnetwork = [\"localhost\"]").is_err());
        assert!(parse("permissions = [\"network\"]\nnetwork = [\"*\"]").is_err());
        assert!(domain_matches("api.example.com", "api.example.com"));
        assert!(!domain_matches("api.example.com", "evil.api.example.com"));
        assert!(domain_matches("*.example.com", "a.b.example.com"));
        assert!(!domain_matches("*.example.com", "example.com"));
        assert!(!domain_matches("*.example.com", "badexample.com"));
    }

    #[test]
    fn grants_round_trip() {
        let mut g = Grants::default();
        g.0.insert(
            "echo".into(),
            Grant {
                enabled: true,
                permissions: vec![Permission::Ui],
                chats: vec![],
                domains: vec![],
            },
        );
        let text = toml::to_string_pretty(&g).unwrap();
        assert_eq!(toml::from_str::<Grants>(&text).unwrap(), g);
    }

    #[test]
    fn sends_are_limited_per_minute() {
        let mut sent = VecDeque::new();
        let t = Instant::now();
        for _ in 0..SENDS_PER_MINUTE {
            assert!(rate_ok(&mut sent, t, SENDS_PER_MINUTE));
        }
        assert!(!rate_ok(
            &mut sent,
            t + Duration::from_secs(30),
            SENDS_PER_MINUTE
        ));
        assert!(rate_ok(
            &mut sent,
            t + Duration::from_secs(61),
            SENDS_PER_MINUTE
        ));
    }

    /// Load the example plugin, when it has been built, and run it the way
    /// wasabi does. Build it with
    /// `cargo build --release --target wasm32-wasip2` in plugins/echo.
    #[test]
    fn the_echo_plugin_runs_in_its_sandbox() {
        let wasm = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/plugins/wasm32-wasip2/release/wasabi_echo.wasm");
        if !wasm.is_file() {
            eprintln!("skipped: example plugin not built");
            return;
        }
        let manifest = Manifest::parse(
            &std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/echo/plugin.toml"),
            )
            .unwrap(),
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        crate::store::Store::open(&dir.path().join("wasabi.db")).unwrap();
        let (ui, mut ui_rx) = futures::channel::mpsc::unbounded();
        let (wa, mut wa_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut engine_config = Config::new();
        engine_config.wasm_component_model(true);
        // No clock in this test, so no deadline either.
        let host_engine = Engine::new(&engine_config).unwrap();
        let mut host = Host {
            engine: Some(host_engine),
            ui,
            wa,
            db: dir.path().join("wasabi.db"),
            running: Vec::new(),
            composing: Vec::new(),
        };
        let grant = Grant {
            enabled: true,
            permissions: vec![
                Permission::Messages,
                Permission::Ui,
                Permission::Signals,
                Permission::Chats,
            ],
            chats: vec![],
            domains: vec![],
        };
        let running = host.load(&Found { manifest, wasm }, &grant).unwrap();
        host.running.push(running);

        host.publish_commands();
        let Ok(Some(Update::PluginCommands(commands, _))) = ui_rx.try_recv().map(Some) else {
            panic!("no commands published");
        };
        assert_eq!(commands[0].title, "Echo: say hello");

        let message = |text: &str| NewMessage {
            chat: "1@s.whatsapp.net".into(),
            chat_name: "A".into(),
            sender: "1@s.whatsapp.net".into(),
            sender_name: "A".into(),
            from_me: false,
            id: "M".into(),
            ts: 1,
            kind: "text".into(),
            text: Some(text.into()),
        };
        let shown =
            |wa_rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| match wa_rx.try_recv() {
                Ok(Command::PluginShown { shown, .. }) => Some(shown),
                _ => None,
            };
        host.message(&message("hello"));
        assert_eq!(shown(&mut wa_rx), None);
        host.message(&message("please plugin hide this"));
        assert_eq!(shown(&mut wa_rx), Some(Shown::Hide));
        host.message(&message("plugin shout"));
        assert_eq!(
            shown(&mut wa_rx),
            Some(Shown::Replace("PLUGIN SHOUT".into()))
        );
        host.message(&message("a plugin note"));
        assert_eq!(
            shown(&mut wa_rx),
            Some(Shown::Note("seen by echo, from A".into()))
        );

        // Ghost mode holds back every signal until it's lifted.
        assert!(host.signal(&Signal::Online));
        host.message(&message("plugin ghost"));
        shown(&mut wa_rx);
        assert!(!host.signal(&Signal::Online));
        assert!(!host.signal(&Signal::Read("C".into())));
        host.message(&message("plugin unghost"));
        shown(&mut wa_rx);
        assert!(host.signal(&Signal::Typing("C".into())));

        // A panel opens, takes a note from its field, and clears it.
        let mut panel = |event| {
            host.panel("echo", None, event);
            match ui_rx.try_recv() {
                Ok(Update::PluginPanel { panel: Some(p), .. }) => p,
                _ => panic!("no panel"),
            }
        };
        assert_eq!(panel(None).title, "Echo notes (0)");
        let p = panel(Some(PanelEvent::Submit("new".into(), " milk ".into())));
        assert_eq!(p.title, "Echo notes (1)");
        assert!(p.items.iter().any(|i| matches!(i,
            PanelItem::Row(pieces) if pieces.first() == Some(&PanelPiece::Text("milk".into())))));
        assert_eq!(
            panel(Some(PanelEvent::Click("clear".into()))).title,
            "Echo notes (0)"
        );

        // Chats come from wasabi's database, limited to the plugin's scope.
        host.run("echo", "count", None);
        let Ok(Some(Update::PluginDraft(text))) = ui_rx.try_recv().map(Some) else {
            panic!("no count");
        };
        assert_eq!(text, "echo sees 0 chats (0 unread) and 0 contacts");

        host.run("echo", "hello", None);
        let Ok(Some(Update::PluginDraft(text))) = ui_rx.try_recv().map(Some) else {
            panic!("no draft");
        };
        assert_eq!(text, "hello from the echo plugin");
        assert_eq!(host.running.len(), 1, "the plugin is still running");
    }

    /// A plugin that never returns is stopped at its deadline and turned
    /// off, and the user is told.
    #[test]
    fn a_stalled_plugin_is_turned_off() {
        let wasm = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/plugins/wasm32-wasip2/release/wasabi_echo.wasm");
        if !wasm.is_file() {
            eprintln!("skipped: example plugin not built");
            return;
        }
        let manifest =
            Manifest::parse("id = \"echo\"\nname = \"Echo\"\npermissions = [\"messages\"]")
                .unwrap();
        let dir = tempfile::tempdir().unwrap();
        crate::store::Store::open(&dir.path().join("wasabi.db")).unwrap();
        let (ui, mut ui_rx) = futures::channel::mpsc::unbounded();
        let (wa, _wa_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut host = Host {
            engine: None,
            ui,
            wa,
            db: dir.path().join("wasabi.db"),
            running: Vec::new(),
            composing: Vec::new(),
        };
        let grant = Grant {
            enabled: true,
            permissions: vec![Permission::Messages],
            chats: vec![],
            domains: vec![],
        };
        let running = host.load(&Found { manifest, wasm }, &grant).unwrap();
        host.running.push(running);
        let started = Instant::now();
        host.message(&NewMessage {
            chat: "1@s.whatsapp.net".into(),
            chat_name: "A".into(),
            sender: "1@s.whatsapp.net".into(),
            sender_name: "A".into(),
            from_me: false,
            id: "M".into(),
            ts: 1,
            kind: "text".into(),
            text: Some("plugin stall".into()),
        });
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the call was not cut off"
        );
        assert!(host.running.is_empty(), "the plugin should be off");
        let Ok(Some(Update::Problem(problem))) = ui_rx.try_recv().map(Some) else {
            panic!("the user was not told");
        };
        assert_eq!(problem, "Plugin Echo was turned off: it took too long");
    }

    #[test]
    fn discovery_skips_broken_folders() {
        let root = tempfile::tempdir().unwrap();
        let good = root.path().join("good");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("plugin.toml"), "id = \"good\"\nname = \"Good\"").unwrap();
        std::fs::write(good.join("plugin.wasm"), b"\0asm").unwrap();
        let no_wasm = root.path().join("nowasm");
        std::fs::create_dir_all(&no_wasm).unwrap();
        std::fs::write(no_wasm.join("plugin.toml"), "id = \"nowasm\"\nname = \"N\"").unwrap();
        let found = discover(root.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].manifest.id, "good");
    }

    #[test]
    fn compose_entries_need_ui_and_send() {
        let parse = |extra: &str| Manifest::parse(&format!("id = \"x\"\nname = \"x\"\n{extra}"));
        let m = parse(
            "permissions = [\"ui\", \"send\"]\ncompose = [\"buttons\", \"template\", \"buttons\"]",
        )
        .unwrap();
        assert_eq!(m.compose, [ComposeKind::Template, ComposeKind::Buttons]);
        assert!(parse("permissions = [\"ui\"]\ncompose = [\"list\"]").is_err());
        assert!(parse("permissions = [\"send\"]\ncompose = [\"list\"]").is_err());
        assert!(parse("permissions = [\"ui\", \"send\"]\ncompose = [\"poll\"]").is_err());

        // What was granted counts, not only what was asked for.
        let granted = |p: &[Permission]| p.iter().copied().collect::<HashSet<_>>();
        let kinds = [ComposeKind::List];
        for partial in [&[][..], &[Permission::Ui], &[Permission::Send]] {
            assert!(compose_entries(&kinds, &granted(partial), &None).is_empty());
        }
        let both = granted(&[Permission::Ui, Permission::Send]);
        let chats = Some(["1@s.whatsapp.net".to_owned()].into_iter().collect());
        let entries = compose_entries(&kinds, &both, &chats);
        assert!(entries[0].offered_in("1@s.whatsapp.net"));
        assert!(!entries[0].offered_in("2@s.whatsapp.net"));
    }

    /// The real keep-deleted plugin, when built, notes what was deleted and
    /// leaves everything else alone.
    #[test]
    fn the_keep_deleted_plugin_notes_what_was_deleted() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let wasm = root.join("target/plugins/wasm32-wasip2/release/wasabi_keep_deleted.wasm");
        if !wasm.is_file() {
            eprintln!("skipped: keep-deleted plugin not built");
            return;
        }
        let manifest = Manifest::parse(
            &std::fs::read_to_string(root.join("plugins/keep-deleted/plugin.toml")).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.permissions, [Permission::Messages]);
        let (ui, mut ui_rx) = futures::channel::mpsc::unbounded();
        let (wa, mut wa_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut host = Host {
            engine: None,
            ui,
            wa,
            db: PathBuf::new(),
            running: Vec::new(),
            composing: Vec::new(),
        };
        let grant = Grant {
            enabled: true,
            permissions: manifest.permissions.clone(),
            chats: vec![],
            domains: vec![],
        };
        let running = host.load(&Found { manifest, wasm }, &grant).unwrap();
        host.running.push(running);
        let mut ask = |kind: &str, text: Option<String>| {
            host.message(&NewMessage {
                chat: "1@s.whatsapp.net".into(),
                chat_name: "A".into(),
                sender: "1@s.whatsapp.net".into(),
                sender_name: "A".into(),
                from_me: false,
                id: "M".into(),
                ts: 1,
                kind: kind.into(),
                text,
            });
            match wa_rx.try_recv() {
                Ok(Command::PluginShown { shown, deleted, .. }) => {
                    assert!(deleted);
                    Some(shown)
                }
                _ => None,
            }
        };
        assert_eq!(ask("text", Some("hello".into())), None);
        assert_eq!(
            ask("deleted", Some("hello".into())),
            Some(Shown::Note("Deleted: hello".into()))
        );
        assert_eq!(
            ask("deleted", None),
            Some(Shown::Note(
                "A message without text was deleted; it can't be kept".into()
            ))
        );
        // A long message survives, up to the note limit.
        let Some(Shown::Note(note)) = ask("deleted", Some("é".repeat(5000))) else {
            panic!("no note");
        };
        assert_eq!(note.chars().count(), NOTE_TEXT);
        assert!(ui_rx.try_recv().is_err(), "no problems");
    }

    /// Removing a plugin stops it and drops what it saved, and only that.
    #[test]
    fn removing_a_plugin_forgets_its_data() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("wasabi.db");
        let file = data::path(&db);
        data::set(&file, "gone", "k", Some("1")).unwrap();
        data::set(&file, "kept", "k", Some("2")).unwrap();
        let (ui, _ui_rx) = futures::channel::mpsc::unbounded();
        let (wa, _wa_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut host = Host {
            engine: None,
            ui,
            wa,
            db,
            running: Vec::new(),
            composing: Vec::new(),
        };
        host.reload_grants(Grants::default());
        assert!(host.engine.is_none());
        host.forget("gone");
        assert_eq!(data::get(&file, "gone", "k"), Ok(None));
        assert_eq!(data::get(&file, "kept", "k"), Ok(Some("2".into())));
    }

    /// The compose plugin, when built, adds its entries and takes them away
    /// again when it stops.
    #[test]
    fn the_compose_plugin_adds_menu_entries() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let wasm = root.join("target/plugins/wasm32-wasip2/release/wasabi_compose.wasm");
        if !wasm.is_file() {
            eprintln!("skipped: compose plugin not built");
            return;
        }
        let manifest = Manifest::parse(
            &std::fs::read_to_string(root.join("plugins/compose/plugin.toml")).unwrap(),
        )
        .unwrap();
        let (ui, mut ui_rx) = futures::channel::mpsc::unbounded();
        let (wa, mut wa_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut host = Host {
            engine: None,
            ui,
            wa,
            db: PathBuf::new(),
            running: Vec::new(),
            composing: Vec::new(),
        };
        let grant = Grant {
            enabled: true,
            permissions: manifest.permissions.clone(),
            chats: vec![],
            domains: vec![],
        };
        let running = host.load(&Found { manifest, wasm }, &grant).unwrap();
        host.running.push(running);
        host.publish_compose();
        let Ok(Update::PluginCompose(entries)) = ui_rx.try_recv() else {
            panic!("no entries");
        };
        assert_eq!(
            entries.iter().map(|e| e.kind).collect::<Vec<_>>(),
            [
                ComposeKind::Template,
                ComposeKind::List,
                ComposeKind::Buttons
            ]
        );
        host.running.clear();
        host.publish_compose();
        assert!(matches!(ui_rx.try_recv(), Ok(Update::PluginCompose(e)) if e.is_empty()));
        assert!(wa_rx.try_recv().is_err(), "it sends nothing by itself");
    }

    /// A built plugin running on data in `dir`, or None if it isn't built.
    fn built(
        dir: &Path,
        id: &str,
    ) -> Option<(
        Host,
        tokio::sync::mpsc::UnboundedReceiver<Command>,
        futures::channel::mpsc::UnboundedReceiver<Update>,
    )> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let wasm = root.join(format!(
            "target/plugins/wasm32-wasip2/release/wasabi_{}.wasm",
            id.replace('-', "_")
        ));
        if !wasm.is_file() {
            eprintln!("skipped: {id} plugin not built");
            return None;
        }
        let manifest = Manifest::parse(
            &std::fs::read_to_string(root.join(format!("plugins/{id}/plugin.toml"))).unwrap(),
        )
        .unwrap();
        crate::store::Store::open(&dir.join("wasabi.db")).unwrap();
        let (ui, ui_rx) = futures::channel::mpsc::unbounded();
        let (wa, wa_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut host = Host {
            engine: None,
            ui,
            wa,
            db: dir.join("wasabi.db"),
            running: Vec::new(),
            composing: Vec::new(),
        };
        let grant = Grant {
            enabled: true,
            permissions: manifest.permissions.clone(),
            chats: vec![],
            domains: vec![],
        };
        let running = host.load(&Found { manifest, wasm }, &grant).unwrap();
        host.running.push(running);
        Some((host, wa_rx, ui_rx))
    }

    fn said(from_me: bool, text: &str) -> NewMessage {
        NewMessage {
            chat: "1@s.whatsapp.net".into(),
            chat_name: "A".into(),
            sender: "1@s.whatsapp.net".into(),
            sender_name: "A".into(),
            from_me,
            id: "M".into(),
            ts: 1,
            kind: "text".into(),
            text: Some(text.into()),
        }
    }

    fn answer(
        host: &mut Host,
        wa: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
        message: NewMessage,
    ) -> Option<Shown> {
        host.message(&message);
        assert_eq!(host.running.len(), 1, "the plugin stopped");
        match wa.try_recv() {
            Ok(Command::PluginShown { shown, .. }) => Some(shown),
            _ => None,
        }
    }

    #[test]
    fn the_ghost_mode_plugin_holds_back_what_is_switched_on() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut host, _wa, mut ui)) = built(dir.path(), "ghost-mode") else {
            return;
        };
        let signals = |host: &mut Host| {
            [
                Signal::Read("status@broadcast".into()),
                Signal::Typing("1@s.whatsapp.net".into()),
                Signal::Online,
            ]
            .map(|s| host.signal(&s))
        };
        assert_eq!(signals(&mut host), [false, false, false]);
        host.panel(
            "ghost-mode",
            None,
            Some(PanelEvent::Click("send-typing".into())),
        );
        assert!(matches!(ui.try_recv(), Ok(Update::PluginPanel { .. })));
        assert_eq!(signals(&mut host), [false, true, false]);

        let (mut host, _wa, _ui) = built(dir.path(), "ghost-mode").unwrap();
        assert_eq!(signals(&mut host), [false, true, false]);
        host.run("ghost-mode", "all", None);
        assert_eq!(signals(&mut host), [false, false, false]);
        host.run("ghost-mode", "all", None);
        assert_eq!(signals(&mut host), [true, true, true]);
        let (mut host, _wa, _ui) = built(dir.path(), "ghost-mode").unwrap();
        assert_eq!(signals(&mut host), [true, true, true]);
    }

    #[test]
    fn the_clean_links_plugin_strips_trackers() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut host, mut wa, _ui)) = built(dir.path(), "clean-links") else {
            return;
        };
        let text = "see https://youtu.be/a?si=x&t=3, ok?";
        assert_eq!(
            answer(&mut host, &mut wa, said(false, text)),
            Some(Shown::Replace("see https://youtu.be/a?t=3, ok?".into()))
        );
        assert_eq!(
            answer(&mut host, &mut wa, said(false, "https://a.com/?q=1")),
            None
        );
        let deleted = NewMessage {
            kind: "deleted".into(),
            ..said(false, text)
        };
        assert_eq!(answer(&mut host, &mut wa, deleted), None);
    }

    #[test]
    fn the_word_filter_plugin_hides_and_remembers() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut host, mut wa, mut ui)) = built(dir.path(), "word-filter") else {
            return;
        };
        assert_eq!(answer(&mut host, &mut wa, said(false, "spam")), None);
        host.panel(
            "word-filter",
            None,
            Some(PanelEvent::Submit("new".into(), " Spam ".into())),
        );
        assert!(matches!(ui.try_recv(), Ok(Update::PluginPanel { .. })));

        let (mut host, mut wa, _ui) = built(dir.path(), "word-filter").unwrap();
        assert_eq!(
            answer(&mut host, &mut wa, said(false, "SPAM!")),
            Some(Shown::Hide)
        );
        assert_eq!(answer(&mut host, &mut wa, said(false, "spammer")), None);
        assert_eq!(answer(&mut host, &mut wa, said(true, "spam")), None);
        host.panel("word-filter", None, Some(PanelEvent::Click("clear".into())));
        let (mut host, mut wa, _ui) = built(dir.path(), "word-filter").unwrap();
        assert_eq!(answer(&mut host, &mut wa, said(false, "spam")), None);
    }
}
