//! Adds Template, List and Buttons to the + menu.
//!
//! The entries are declared in `plugin.toml` (`compose`): wasabi draws the
//! forms and sends the message when the user presses Send, so this component
//! does nothing of its own and calls nothing in wasabi.
//!
//! Build: `cargo build --release --target wasm32-wasip2`, then copy
//! `target/wasm32-wasip2/release/wasabi_compose.wasm` to
//! `~/.config/wasabi/plugins/compose/plugin.wasm` beside `plugin.toml`.

wit_bindgen::generate!({ path: "../../wit/wasabi.wit", world: "plugin" });

struct Compose;

impl Guest for Compose {
    fn commands() -> Vec<Command> {
        Vec::new()
    }

    fn run_command(_id: String, _chat: Option<String>) {}

    fn on_message(_message: Message) -> Display {
        Display::Keep
    }

    fn filter_signal(_signal: Signal) -> bool {
        true
    }

    fn panel(_chat: Option<String>) -> Option<Panel> {
        None
    }

    fn on_panel_event(_event: PanelEvent, _chat: Option<String>) -> Option<Panel> {
        None
    }
}

export!(Compose);
