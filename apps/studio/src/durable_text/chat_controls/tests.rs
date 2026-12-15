use super::*;
use crate::shell::Studio;
use eframe::egui::{
    Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, pos2, vec2,
};
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};
use wasabi_backend::Store;

struct Window {
    app: Studio,
    width: f32,
    ctx: Context,
    out: FullOutput,
}

impl Window {
    fn new(path: &Path, width: f32) -> Self {
        let mut window = Self {
            app: Studio::open_durable(path).unwrap(),
            width,
            ctx: Context::default(),
            out: FullOutput::default(),
        };
        window.frame(vec![]);
        window
    }

    fn frame(&mut self, events: Vec<Event>) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(self.width, 560.0))),
            events,
            ..Default::default()
        };
        self.out = self.ctx.run(input, |ctx| self.app.show(ctx));
    }

    fn settle_until(&mut self, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.frame(vec![]);
            if condition(self) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Studio UI did not reach the expected state"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn click(&mut self, pos: Pos2) {
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                pressed,
                button: PointerButton::Primary,
                modifiers: Modifiers::NONE,
            }]);
        }
    }

    fn text(&self, label: &str) -> Option<Pos2> {
        fn find(shape: &Shape, clip: Rect, label: &str) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if text.galley.text() == label => {
                    let visible = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    visible.is_positive().then_some(visible.center())
                }
                Shape::Vec(shapes) => shapes
                    .iter()
                    .rev()
                    .find_map(|shape| find(shape, clip, label)),
                _ => None,
            }
        }
        self.out
            .shapes
            .iter()
            .rev()
            .find_map(|shape| find(&shape.shape, shape.clip_rect, label))
    }

    fn chat(&mut self, id: u64) {
        let label = self
            .app
            .model
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .unwrap()
            .name
            .clone();
        self.settle_until(|window| window.text(&label).is_some());
        self.click(self.text(&label).unwrap());
        assert_eq!(self.app.model.active, id);
    }

    fn menu(&mut self, option: &str) {
        let inset = if self.width >= 740.0 { 40.0 } else { 28.0 };
        self.click(pos2(self.width - inset, 34.0));
        self.settle_until(|window| {
            window.text(option).is_some()
                && window.text("Reading saved chat preferences…").is_none()
        });
    }

    fn action(&mut self, label: &str) {
        self.click(self.text(label).expect("visible preference action"));
    }
}

#[test]
fn wide_pin_and_compact_mute_persist_then_unpin_and_unmute() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
    let selected = 4;
    let mut wide = Window::new(dir.path(), 1160.0);
    wide.chat(selected);
    wide.menu("Pin chat");
    wide.action("Pin chat");
    wide.settle_until(|window| {
        window.app.model.selected().pinned && window.app.model.chats[0].id == selected
    });
    assert!(!wide.app.model.selected().muted);

    // Confirm local order even without a UI, then reopen in compact mode.
    drop(wide);
    let mut compact = Window::new(dir.path(), 390.0);
    assert_eq!(compact.app.model.chats[0].id, selected);
    compact.chat(selected);
    compact.menu("Mute locally");
    assert!(
        compact
            .text("Doesn't change device notifications.")
            .is_some()
    );
    compact.action("Mute locally");
    compact.settle_until(|window| window.app.model.selected().muted);
    assert!(compact.app.model.selected().pinned);
    drop(compact);

    let db = Store::open(dir.path()).unwrap();
    let saved = db.conversation_preferences(selected as i64).unwrap();
    assert!(saved.pinned && saved.muted);
    assert_eq!(saved.revision, 2);
    drop(db);
    let mut wide = Window::new(dir.path(), 1160.0);
    wide.chat(selected);
    wide.menu("Unpin chat");
    wide.action("Unpin chat");
    wide.settle_until(|window| {
        !window.app.model.selected().pinned && window.app.model.chats[0].id != selected
    });
    wide.menu("Unmute locally");
    wide.action("Unmute locally");
    wide.settle_until(|window| !window.app.model.selected().muted);
    drop(wide);
    let db = Store::open(dir.path()).unwrap();
    let saved = db.conversation_preferences(selected as i64).unwrap();
    assert!(!saved.pinned && !saved.muted);
    assert_eq!(saved.revision, 4);
}

#[test]
fn stale_menu_cas_restores_authoritative_preferences_without_writing_intent() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
    let mut wide = Window::new(dir.path(), 1160.0);
    wide.chat(4);
    wide.menu("Mute locally");
    let mut db = Store::open(dir.path()).unwrap();
    let initial = db.conversation_preferences(4).unwrap();
    let changed = db
        .update_conversation(4, initial.revision, Change::Pin(true))
        .unwrap();
    assert!(!wide.app.model.selected().pinned);
    wide.action("Mute locally");
    assert!(!wide.app.model.selected().muted);
    wide.settle_until(|window| {
        window.app.model.selected().pinned && window.app.model.chats[0].id == 4
    });
    assert_eq!(db.conversation_preferences(4).unwrap(), changed);
    assert!(!wide.app.model.selected().muted);
}
