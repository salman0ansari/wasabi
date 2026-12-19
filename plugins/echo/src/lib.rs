//! An example wasabi plugin.
//!
//! - A message containing "plugin note" gets a note under it.
//! - A message containing "plugin hide" is hidden.
//! - A message containing "plugin shout" is shown in capitals.
//! - "Echo: say hello" in the palette fills the message box.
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

/// Whether signals are held back. A plugin keeps its state while it runs.
static GHOST: AtomicBool = AtomicBool::new(false);

struct Echo;

impl Guest for Echo {
    fn commands() -> Vec<Command> {
        vec![Command {
            id: "hello".into(),
            title: "Echo: say hello".into(),
        }]
    }

    fn run_command(id: String, chat: Option<String>) {
        if id == "hello" {
            host::log(&format!("hello asked for, chat open: {}", chat.is_some()));
            let _ = host::set_draft("hello from the echo plugin");
        }
    }

    fn on_message(message: Message) -> Display {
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

    fn filter_signal(_signal: Signal) -> bool {
        !GHOST.load(Ordering::Relaxed)
    }
}

export!(Echo);
