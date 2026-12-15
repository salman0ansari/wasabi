//! Exercise the same frame function as eframe, including real child widgets.
use super::*;
use egui::{Event, PointerButton, Pos2, RawInput};

#[derive(Default)]
struct Window {
    app: Studio,
    ctx: Context,
}

impl Window {
    fn frame(&mut self, width: f32, events: Vec<Event>) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 560.0))),
            events,
            ..Default::default()
        };
        let out = self.ctx.run(input, |ctx| self.app.show(ctx));
        assert!(!out.shapes.is_empty());
    }

    fn key(&mut self, width: f32, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(
                width,
                vec![Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers,
                }],
            );
        }
    }

    fn click(&mut self, width: f32, x: f32, y: f32) {
        let pos = pos2(x, y);
        self.frame(width, vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(
                width,
                vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        self.frame(width, vec![]);
    }
}

#[test]
fn compact_mode_reopens_the_same_row_and_returns_to_search_without_dropping_a_draft() {
    let mut window = Window::default();
    let width = 360.0;
    window.frame(width, vec![]);
    let initial = window.app.model.active;
    window.click(width, 95.0, 210.0);
    assert!(window.app.conversation);
    assert_eq!(window.app.model.active, initial);
    window.frame(width, vec![Event::Text("Draft".into())]);
    assert_eq!(window.app.model.selected().draft, "Draft");
    window.click(width, 30.0, HEADER / 2.0);
    assert!(!window.app.conversation);
    window.click(width, 95.0, 210.0);
    assert!(window.app.conversation);
    assert_eq!(window.app.model.selected().draft, "Draft");
    window.key(width, Key::K, Modifiers::COMMAND);
    assert!(!window.app.conversation);
    let target = window.app.model.chats[1].clone();
    window.frame(width, vec![Event::Text(target.name.clone())]);
    assert_eq!(window.app.model.query, target.name);
    window.key(width, Key::Enter, Modifiers::NONE);
    assert!(window.app.conversation);
    assert_eq!(window.app.model.active, target.id);
    assert_eq!(window.app.model.selected().messages, target.messages);
    assert_eq!(window.app.model.chats[0].draft, "Draft");
    window.key(width, Key::ArrowLeft, Modifiers::ALT);
    assert!(!window.app.conversation);
}

#[test]
fn changing_theme_and_resizing_keep_the_same_session_and_selection() {
    let mut window = Window::default();
    let width = 1160.0;
    window.frame(width, vec![]);
    window.key(width, Key::Tab, Modifiers::CTRL);
    let chat = window.app.model.active;
    assert_eq!(chat, window.app.model.chats[1].id);
    window.frame(width, vec![Event::Text("Not sent".into())]);
    let (left, _) = panes(window.ctx.screen_rect(), true);
    window.click(width, left.unwrap().right() - 34.0, HEADER / 2.0);
    assert!(window.app.model.dark);
    assert!(window.ctx.style().visuals.dark_mode);
    for w in [360.0, 739.0, 740.0, 1160.0, 2048.0, 1160.0] {
        window.frame(w, vec![]);
        assert_eq!(window.app.model.active, chat);
        assert_eq!(window.app.model.selected().draft, "Not sent");
    }
    window.click(width, left.unwrap().right() - 34.0, HEADER / 2.0);
    assert!(!window.app.model.dark);
    assert!(!window.ctx.style().visuals.dark_mode);
    window.key(width, Key::Tab, Modifiers::CTRL | Modifiers::SHIFT);
    assert_eq!(window.app.model.active, window.app.model.chats[0].id);
    assert_eq!(window.app.model.chats[1].draft, "Not sent");
}

fn ask_to_close(window: &mut Window) -> bool {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1160.0, 560.0))),
        ..Default::default()
    };
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);
    let out = window.ctx.run(input, |ctx| window.app.show(ctx));
    out.viewport_output
        .values()
        .flat_map(|viewport| &viewport.commands)
        .any(|command| matches!(command, egui::ViewportCommand::CancelClose))
}

#[test]
fn a_clean_close_flushes_a_draft_typed_in_the_real_studio_frame() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wasabi-studio");
    let mut window = Window::default();
    let (store, model) = LocalSession::open_test_profile(path.clone());
    window.app.local = Some(store);
    window.app.model = model;
    window.frame(1160.0, vec![]);
    window.key(1160.0, Key::Tab, Modifiers::CTRL);
    window.frame(1160.0, vec![Event::Text("Restored immediately".into())]);
    assert_eq!(window.app.model.selected().draft, "Restored immediately");
    assert!(!ask_to_close(&mut window));
    let active = window.app.model.active;
    drop(window);
    let (_, restored) = LocalSession::open_test_profile(path);
    assert_eq!(restored.active, active);
    assert_eq!(restored.selected().draft, "Restored immediately");
}

#[test]
fn unwriteable_profile_cancels_close_instead_of_dropping_recent_input() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wasabi-studio");
    let mut window = Window::default();
    let (store, model) = LocalSession::open_test_profile(path.clone());
    window.app.local = Some(store);
    window.app.model = model;
    // Make the destination fail without changing permissions of the runner.
    std::fs::create_dir(path.join("state.json")).unwrap();
    window.frame(1160.0, vec![]);
    window.key(1160.0, Key::Tab, Modifiers::CTRL);
    window.frame(1160.0, vec![Event::Text("Still in memory".into())]);
    assert!(ask_to_close(&mut window));
    assert!(window.app.close_blocked);
    assert_eq!(window.app.model.selected().draft, "Still in memory");
    assert!(window.app.local.as_ref().unwrap().can_retry_save());

    std::fs::remove_dir(path.join("state.json")).unwrap();
    assert!(!ask_to_close(&mut window));
    assert!(!window.app.close_blocked);
    assert!(path.join("state.json").is_file());
}
