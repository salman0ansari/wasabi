//! An example wasabi plugin.
//!
//! - A message containing "plugin note" gets a note under it.
//! - A message containing "plugin hide" is hidden.
//! - A message containing "plugin shout" is shown in capitals.
//! - "Echo: say hello" in the palette (or Ctrl+Alt+H) fills the message box.
//! - "Echo: count chats" fills it with how many chats and contacts it sees.
//! - "Echo: pin or unpin this chat" does that to the open chat.
//! - "Echo: size of the last media" opens the newest photo, voice note or
//!   file it has seen and says how big it is.
//! - "Echo: send a test file" sends a small text file to the open chat.
//! - "Echo: check the network" fetches example.com (its one approved site)
//!   and tries example.org (not approved).
//! - "Open Echo notes" shows a panel: type a note and press Enter; notes
//!   can be removed one by one or cleared.
//! - A message containing "plugin stall" never returns, to show that
//!   wasabi turns off a plugin that runs too long.
//! - "plugin ghost" holds back read receipts, typing and online status
//!   until "plugin unghost".
//!
//! Build: `cargo build --release --target wasm32-wasip2`, then copy
//! `target/wasm32-wasip2/release/wasabi_echo.wasm` to
//! `~/.config/wasabi/plugins/echo/plugin.wasm` beside `plugin.toml`.

wit_bindgen::generate!({ path: "../../wit/wasabi.wit", world: "plugin" });

use std::sync::atomic::{AtomicBool, Ordering};

use wasabi::plugin::host;
use wasabi::plugin::types::{AttachKind, Button, ChatAction, Field, HttpRequest, Item, Piece};

/// Whether signals are held back. A plugin keeps its state while it runs.
static GHOST: AtomicBool = AtomicBool::new(false);

/// The notes in its panel.
static NOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn notes_panel(chat: Option<String>) -> Panel {
    let notes = NOTES.lock().unwrap();
    let mut items = vec![Item::Muted(match chat {
        Some(chat) => format!("Open chat: {chat}"),
        None => "No chat open".into(),
    })];
    items.push(Item::Field(Field {
        id: "new".into(),
        placeholder: "Add a note and press Enter".into(),
        value: String::new(),
    }));
    if notes.is_empty() {
        items.push(Item::Muted("No notes yet.".into()));
    }
    for (ix, note) in notes.iter().enumerate() {
        items.push(Item::Row(vec![
            Piece::Text(note.clone()),
            Piece::Button(Button {
                id: format!("remove-{ix}"),
                label: "Remove".into(),
            }),
        ]));
    }
    if !notes.is_empty() {
        items.push(Item::Divider);
        items.push(Item::Button(Button {
            id: "clear".into(),
            label: "Clear all".into(),
        }));
    }
    Panel {
        title: format!("Echo notes ({})", notes.len()),
        items,
    }
}

/// The newest message with media it has seen: chat and id.
static LAST_MEDIA: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

struct Echo;

impl Guest for Echo {
    fn commands() -> Vec<Command> {
        vec![
            Command {
                id: "hello".into(),
                title: "Echo: say hello".into(),
                shortcut: Some("ctrl-alt-h".into()),
            },
            Command {
                id: "count".into(),
                title: "Echo: count chats".into(),
                shortcut: None,
            },
            Command {
                id: "pin".into(),
                title: "Echo: pin or unpin this chat".into(),
                shortcut: None,
            },
            Command {
                id: "media".into(),
                title: "Echo: size of the last media".into(),
                shortcut: None,
            },
            Command {
                id: "file".into(),
                title: "Echo: send a test file".into(),
                shortcut: None,
            },
            Command {
                id: "net".into(),
                title: "Echo: check the network".into(),
                shortcut: None,
            },
        ]
    }

    fn run_command(id: String, chat: Option<String>) {
        match id.as_str() {
            "hello" => {
                host::log(&format!("hello asked for, chat open: {}", chat.is_some()));
                let _ = host::set_draft("hello from the echo plugin");
            }
            "count" => {
                let text = match (host::list_chats(), host::list_contacts()) {
                    (Ok(chats), Ok(contacts)) => format!(
                        "echo sees {} chats ({} unread) and {} contacts",
                        chats.len(),
                        chats.iter().filter(|c| c.unread > 0).count(),
                        contacts.len()
                    ),
                    (Err(e), _) | (_, Err(e)) => format!("echo can't look: {e}"),
                };
                let _ = host::set_draft(&text);
            }
            "media" => {
                let last = LAST_MEDIA.lock().unwrap().clone();
                let text = match last {
                    None => "echo hasn't seen any media yet".to_owned(),
                    Some((chat, id)) => match host::read_media(&chat, &id) {
                        Ok(m) => format!("echo opened a {} of {} bytes", m.kind, m.bytes.len()),
                        Err(e) => format!("echo couldn't open it: {e}"),
                    },
                };
                let _ = host::set_draft(&text);
            }
            "file" => {
                let Some(chat) = chat else { return };
                if let Err(e) = host::send_file(
                    &chat,
                    "echo.txt",
                    b"A test file from the echo plugin.\n",
                    AttachKind::File,
                    Some("echo test file"),
                ) {
                    host::log(&format!("couldn't send: {e}"));
                }
            }
            "net" => {
                let get = |url: &str| {
                    host::fetch(&HttpRequest {
                        method: "GET".into(),
                        url: url.into(),
                        headers: Vec::new(),
                        body: None,
                    })
                };
                let allowed = match get("https://example.com/") {
                    Ok(r) => format!("example.com {} ({} bytes)", r.status, r.body.len()),
                    Err(e) => format!("example.com failed: {e}"),
                };
                let blocked = match get("https://example.org/") {
                    Ok(r) => format!("example.org got through ({})", r.status),
                    Err(e) => format!("example.org refused: {e}"),
                };
                let _ = host::set_draft(&format!("{allowed}; {blocked}"));
            }
            "pin" => {
                let Some(chat) = chat else { return };
                let pinned = host::list_chats()
                    .unwrap_or_default()
                    .iter()
                    .any(|c| c.id == chat && c.pinned);
                let action = if pinned {
                    ChatAction::Unpin
                } else {
                    ChatAction::Pin
                };
                if let Err(e) = host::act_on_chat(&chat, action) {
                    host::log(&format!("couldn't pin: {e}"));
                }
            }
            _ => {}
        }
    }

    fn on_message(message: Message) -> Display {
        if matches!(
            message.kind.as_str(),
            "image" | "video" | "voice" | "audio" | "sticker" | "document"
        ) {
            *LAST_MEDIA.lock().unwrap() = Some((message.chat.clone(), message.id.clone()));
        }
        let text = message.text.unwrap_or_default();
        let lower = text.to_lowercase();
        if lower.contains("plugin stall") {
            #[allow(clippy::empty_loop)]
            loop {}
        }
        if lower.contains("plugin unghost") {
            GHOST.store(false, Ordering::Relaxed);
            return Display::Note("echo: signals go out again".into());
        }
        if lower.contains("plugin ghost") {
            GHOST.store(true, Ordering::Relaxed);
            return Display::Note("echo: holding back receipts, typing and online".into());
        }
        if lower.contains("plugin hide") {
            Display::Hide
        } else if lower.contains("plugin shout") {
            Display::Replace(text.to_uppercase())
        } else if lower.contains("plugin note") {
            Display::Note(format!("seen by echo, from {}", message.sender_name))
        } else {
            Display::Keep
        }
    }

    fn panel(chat: Option<String>) -> Option<Panel> {
        Some(notes_panel(chat))
    }

    fn on_panel_event(event: PanelEvent, chat: Option<String>) -> Option<Panel> {
        {
            let mut notes = NOTES.lock().unwrap();
            match event {
                PanelEvent::Submit((id, text)) if id == "new" && !text.trim().is_empty() => {
                    notes.push(text.trim().to_owned());
                }
                PanelEvent::Click(id) if id == "clear" => notes.clear(),
                PanelEvent::Click(id) => {
                    if let Some(ix) = id.strip_prefix("remove-").and_then(|n| n.parse().ok())
                        && ix < notes.len()
                    {
                        notes.remove(ix);
                    }
                }
                _ => {}
            }
        }
        Some(notes_panel(chat))
    }

    fn filter_signal(_signal: Signal) -> bool {
        !GHOST.load(Ordering::Relaxed)
    }
}

export!(Echo);
