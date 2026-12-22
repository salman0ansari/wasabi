//! Keep deleted messages: when someone deletes a message for everyone, its
//! text stays as a note under the placeholder.
//!
//! wasabi only tells it about messages it had received, so there is nothing
//! to keep for one deleted before it arrived. Photos, voice notes and files
//! are not kept, only text and captions.
//!
//! Build: `cargo build --release --target wasm32-wasip2`, then copy
//! `target/wasm32-wasip2/release/wasabi_keep_deleted.wasm` to
//! `~/.config/wasabi/plugins/keep-deleted/plugin.wasm` beside `plugin.toml`.

wit_bindgen::generate!({ path: "../../wit/wasabi.wit", world: "plugin" });

struct KeepDeleted;

impl Guest for KeepDeleted {
    fn on_message(message: Message) -> Display {
        if message.kind != "deleted" {
            return Display::Keep;
        }
        Display::Note(match message.text {
            Some(text) => format!("Deleted: {text}"),
            None => "A message without text was deleted; it can't be kept".into(),
        })
    }

    fn commands() -> Vec<Command> {
        Vec::new()
    }

    fn run_command(_id: String, _chat: Option<String>) {}

    fn panel(_chat: Option<String>) -> Option<Panel> {
        None
    }

    fn on_panel_event(_event: PanelEvent, _chat: Option<String>) -> Option<Panel> {
        None
    }

    fn filter_signal(_signal: Signal) -> bool {
        true
    }
}

export!(KeepDeleted);
