//! Ghost mode: holds back read receipts, typing and online status.
//!
//! - Its panel shows each of the three, with a button to switch it. All
//!   three are held back to begin with, and the choices are saved.
//! - "Ghost mode: turn everything on or off" in the palette switches them
//!   together.
//!
//! Build: `cargo build --release --target wasm32-wasip2`, then copy
//! `target/wasm32-wasip2/release/wasabi_ghost_mode.wasm` to
//! `~/.config/wasabi/plugins/ghost-mode/plugin.wasm` beside `plugin.toml`.

wit_bindgen::generate!({ path: "../../wit/wasabi.wit", world: "plugin" });

use std::sync::Mutex;

use wasabi::plugin::host;
use wasabi::plugin::types::{Button, Item, Piece};

/// What is held back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Held {
    read: bool,
    typing: bool,
    online: bool,
}

impl Held {
    const ALL: Held = Held {
        read: true,
        typing: true,
        online: true,
    };
    const NONE: Held = Held {
        read: false,
        typing: false,
        online: false,
    };

    /// From what was saved: the names of what is held back.
    fn parse(saved: Option<&str>) -> Held {
        let Some(saved) = saved else {
            return Held::ALL;
        };
        let has = |name| saved.split_whitespace().any(|w| w == name);
        Held {
            read: has("read"),
            typing: has("typing"),
            online: has("online"),
        }
    }

    fn encode(self) -> String {
        [
            (self.read, "read"),
            (self.typing, "typing"),
            (self.online, "online"),
        ]
        .iter()
        .filter_map(|&(on, name)| on.then_some(name))
        .collect::<Vec<_>>()
        .join(" ")
    }

    /// A button: `hold-read`, `send-typing` and so on. It says what to do
    /// rather than "switch", so an out of date panel can't do the opposite.
    fn click(mut self, id: &str) -> Held {
        let Some((what, name)) = id.split_once('-') else {
            return self;
        };
        let on = match what {
            "hold" => true,
            "send" => false,
            _ => return self,
        };
        match name {
            "read" => self.read = on,
            "typing" => self.typing = on,
            "online" => self.online = on,
            _ => {}
        }
        self
    }

    /// Everything held back, or nothing if it already all is.
    fn toggle_all(self) -> Held {
        if self == Held::ALL {
            Held::NONE
        } else {
            Held::ALL
        }
    }
}

fn panel_of(held: Held) -> Panel {
    let row = |label: &str, name: &str, on: bool| {
        let (state, what, button) = if on {
            ("held back", "send", "Let through")
        } else {
            ("sent", "hold", "Hold back")
        };
        Item::Row(vec![
            Piece::Text(format!("{label}: {state}")),
            Piece::Button(Button {
                id: format!("{what}-{name}"),
                label: button.into(),
            }),
        ])
    };
    Panel {
        title: "Ghost mode".into(),
        items: vec![
            row("Read receipts", "read", held.read),
            row("Typing", "typing", held.typing),
            row("Online status", "online", held.online),
            Item::Divider,
            Item::Muted(
                "Chats you read are still marked read on your phone. Senders still see \
                 delivered ticks, and when you play their voice messages."
                    .into(),
            ),
            Item::Muted(
                "Read receipts include Status views. If you already show as online, that \
                 lasts until you leave wasabi's window. Your phone is not affected."
                    .into(),
            ),
        ],
    }
}

/// What is held back, once loaded.
static HELD: Mutex<Option<Held>> = Mutex::new(None);

fn held() -> Held {
    *HELD
        .lock()
        .unwrap()
        .get_or_insert_with(|| match host::saved("held") {
            Ok(saved) => Held::parse(saved.as_deref()),
            Err(e) => {
                host::log(&format!("couldn't load the choices: {e}"));
                Held::ALL
            }
        })
}

fn keep(held: Held) {
    *HELD.lock().unwrap() = Some(held);
    if let Err(e) = host::save("held", Some(&held.encode())) {
        host::log(&format!("couldn't save the choices: {e}"));
    }
}

struct Ghost;

impl Guest for Ghost {
    fn commands() -> Vec<Command> {
        vec![Command {
            id: "all".into(),
            title: "Ghost mode: turn everything on or off".into(),
            shortcut: None,
        }]
    }

    fn run_command(id: String, _chat: Option<String>) {
        if id == "all" {
            keep(held().toggle_all());
        }
    }

    fn on_message(_message: Message) -> Display {
        Display::Keep
    }

    fn filter_signal(signal: Signal) -> bool {
        let held = held();
        !match signal {
            Signal::Read(_) => held.read,
            Signal::Typing(_) => held.typing,
            Signal::Online => held.online,
        }
    }

    fn panel(_chat: Option<String>) -> Option<Panel> {
        Some(panel_of(held()))
    }

    fn on_panel_event(event: PanelEvent, _chat: Option<String>) -> Option<Panel> {
        if let PanelEvent::Click(id) = event {
            keep(held().click(&id));
        }
        Some(panel_of(held()))
    }
}

export!(Ghost);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_held_back_to_begin_with() {
        assert_eq!(Held::parse(None), Held::ALL);
    }

    #[test]
    fn choices_round_trip() {
        for bits in 0..8 {
            let held = Held {
                read: bits & 1 != 0,
                typing: bits & 2 != 0,
                online: bits & 4 != 0,
            };
            assert_eq!(Held::parse(Some(&held.encode())), held);
        }
        assert_eq!(Held::parse(Some("")), Held::NONE);
    }

    #[test]
    fn buttons_say_what_to_do() {
        let held = Held::ALL.click("send-typing");
        assert!(held.read && !held.typing && held.online);
        assert_eq!(held.click("send-typing"), held);
        assert_eq!(held.click("hold-typing"), Held::ALL);
        for junk in ["", "read", "send-", "flip-read"] {
            assert_eq!(held.click(junk), held);
        }
    }

    #[test]
    fn the_command_holds_all_unless_all_are_held() {
        assert_eq!(Held::ALL.toggle_all(), Held::NONE);
        assert_eq!(Held::NONE.toggle_all(), Held::ALL);
        assert_eq!(Held::ALL.click("send-read").toggle_all(), Held::ALL);
    }

    #[test]
    fn the_panel_shows_each_state_with_its_button() {
        let panel = panel_of(Held::ALL.click("send-online"));
        let rows: Vec<(&str, &str)> = panel
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Row(p) => match p.as_slice() {
                    [Piece::Text(t), Piece::Button(b)] => Some((t.as_str(), b.id.as_str())),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("Read receipts: held back", "send-read"),
                ("Typing: held back", "send-typing"),
                ("Online status: sent", "hold-online"),
            ]
        );
    }
}
