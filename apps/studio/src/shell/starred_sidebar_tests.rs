//! Real Studio frames, using only independent disposable SQLite profiles.
use super::{Context, Id, Key, Modifiers, Studio, ThemeChoice, desktop, pos2, vec2};
use eframe::egui::{Event, FullOutput, PointerButton, Pos2, RawInput, Rect, Shape};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use wasabi_backend::{SendText, Store, inbox_state::Change, local_chats::CreateLocalChat};

const WIDTH: f32 = 1280.;
const ORDINARY: &str = "My ordinary chat";
const ORDINARY_BODY: &str = "An ordinary beacon";
const ARCHIVE: &str = "A saved archived room";
const STAR: &str = "An exact old starred body";
const DRAFT: &str = "Retain this unsent draft";

#[derive(Clone, Copy)]
enum Area {
    Sidebar,
    Workspace,
    Any,
}

struct Window {
    app: Studio,
    ctx: Context,
    output: FullOutput,
    time: f64,
}

impl Window {
    fn open(path: &Path, theme: ThemeChoice) -> Self {
        let mut state = Self {
            app: Studio::open_workspace(path).unwrap(),
            ctx: Context::default(),
            output: FullOutput::default(),
            time: 0.,
        };
        state.app.set_theme(theme);
        state.frame(vec![]);
        state
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.time += 1. / 60.;
        let modifiers = events
            .iter()
            .find_map(|event| match event {
                Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        self.output = self.ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, 800.))),
                events,
                modifiers,
                time: Some(self.time),
                ..Default::default()
            },
            |ctx| self.app.show(ctx),
        );
    }

    fn text(&self, label: &str, area: Area) -> Option<Pos2> {
        fn scan(shape: &Shape, clip: Rect, label: &str, area: Area) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if text.galley.text() == label => {
                    let clipped = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    let x = clipped.center().x;
                    let in_area = match area {
                        Area::Sidebar => x < 390.,
                        Area::Workspace => x >= 390.,
                        Area::Any => true,
                    };
                    (clipped.is_positive() && in_area).then(|| clipped.center())
                }
                Shape::Vec(shapes) => shapes
                    .iter()
                    .find_map(|shape| scan(shape, clip, label, area)),
                _ => None,
            }
        }
        self.output
            .shapes
            .iter()
            .find_map(|shape| scan(&shape.shape, shape.clip_rect, label, area))
    }

    #[track_caller]
    fn wait(&mut self, done: impl Fn(&Self) -> bool) {
        let expires = Instant::now() + Duration::from_secs(3);
        loop {
            self.frame(vec![]);
            if done(self) {
                break;
            }
            assert!(
                Instant::now() < expires,
                "Starred Studio state did not settle"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[track_caller]
    fn label(&mut self, label: &str, area: Area) -> Pos2 {
        self.wait(|window| window.text(label, area).is_some());
        self.text(label, area).unwrap()
    }

    fn pointer(&mut self, pos: Pos2, button: PointerButton) {
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.frame(vec![]);
    }

    #[track_caller]
    fn click(&mut self, label: &str, area: Area) {
        let pos = self.label(label, area);
        self.pointer(pos, PointerButton::Primary);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                modifiers,
                repeat: false,
            }]);
        }
    }

    fn text_input(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.to_owned())]);
    }

    fn starred(&mut self) {
        self.pointer(pos2(desktop::RAIL / 2., 138.), PointerButton::Primary);
        self.label("Across local chats, including archived", Area::Sidebar);
    }
}

fn direct(store: &mut Store, token: u128, label: &str) -> i64 {
    store
        .create_local_chat(CreateLocalChat {
            request_key: token.to_be_bytes(),
            label,
        })
        .unwrap()
        .id
}

fn message(store: &mut Store, chat: i64, key: &str, text: &str) -> i64 {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text,
            now_ms: 1,
            reply_to: None,
        })
        .unwrap()
}

#[test]
fn real_starred_destination_verifies_old_archive_target_and_global_search_returns_to_all() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace");
    drop(Studio::open_workspace(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    let ordinary = direct(&mut db, 1, ORDINARY);
    let archived = direct(&mut db, 2, ARCHIVE);
    message(&mut db, ordinary, "ordinary-note", ORDINARY_BODY);
    let anchor = message(&mut db, archived, "old-star", STAR);
    db.set_message_star(db.message_star(archived, anchor).unwrap().version, true)
        .unwrap();
    let saved = db
        .update_conversation(archived, 0, Change::Archive(true))
        .unwrap();
    for i in 0..130 {
        message(
            &mut db,
            archived,
            &format!("recent-{i}"),
            "Later history in archive",
        );
    }
    let recent = db.page(archived, None, 100).unwrap();
    assert!(!recent.iter().any(|row| row.id == anchor));
    let mut window = Window::open(&path, ThemeChoice::Light);
    window.label("Choose a chat", Area::Workspace);
    window
        .ctx
        .memory_mut(|memory| memory.request_focus(Id::new("desktop-starred")));
    window.key(Key::Enter, Modifiers::NONE);
    window.label("Across local chats, including archived", Area::Sidebar);
    window.label(STAR, Area::Sidebar);
    assert!(window.app.model.active_id().is_none());

    // The Chats rail remains a real route. Return to the ordinary list and
    // compose without touching any preference or queued message.
    window.pointer(pos2(desktop::RAIL / 2., 92.), PointerButton::Primary);
    window.click(ORDINARY, Area::Sidebar);
    window.wait(|window| {
        window
            .app
            .durable
            .as_ref()
            .is_some_and(|s| !s.locked(ordinary as u64))
    });
    window
        .ctx
        .memory_mut(|memory| memory.request_focus(Id::new(("draft", ordinary as u64))));
    window.text_input(DRAFT);
    window.wait(|window| {
        window
            .app
            .model
            .active_chat()
            .is_some_and(|chat| chat.draft == DRAFT)
    });
    window.click("Groups", Area::Sidebar);
    window.starred();
    window.label(STAR, Area::Sidebar);
    assert_eq!(window.app.model.active_id(), Some(ordinary as u64));
    assert_eq!(window.app.model.selected().draft, DRAFT);

    window.click(STAR, Area::Sidebar);
    window.label("Return to latest", Area::Workspace);
    window.label(STAR, Area::Workspace);
    assert_eq!(window.app.model.active_id(), Some(archived as u64));
    assert_eq!(db.conversation_preferences(archived).unwrap(), saved);
    assert_eq!(db.page(archived, None, 100).unwrap(), recent);
    assert_eq!(
        window
            .app
            .model
            .chats
            .iter()
            .find(|chat| chat.id == ordinary as u64)
            .unwrap()
            .draft,
        DRAFT
    );

    window.key(Key::K, Modifiers::COMMAND);
    window.text_input(ORDINARY_BODY);
    window.label("Messages · 1", Area::Sidebar);
    assert!(!window.app.starred_sidebar);
    assert_eq!(window.app.model.active_id(), Some(archived as u64));
    window.key(Key::ArrowDown, Modifiers::NONE);
    window.key(Key::Enter, Modifiers::NONE);
    window.wait(|window| window.app.model.active_id() == Some(ordinary as u64));
    assert_eq!(window.app.model.selected().draft, DRAFT);
}

#[test]
fn gallery_and_saved_stars_keep_keyboard_ownership_over_starred_sidebar() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace");
    drop(Studio::open_workspace(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    let ordinary = direct(&mut db, 1, ORDINARY);
    let id = message(&mut db, ordinary, "ordinary-note", ORDINARY_BODY);
    db.set_message_star(db.message_star(ordinary, id).unwrap().version, true)
        .unwrap();
    let before = db.conversation_preferences(ordinary).unwrap();
    let mut window = Window::open(&path, ThemeChoice::Dark);
    window.click(ORDINARY, Area::Sidebar);
    window.starred();
    window.label(ORDINARY_BODY, Area::Sidebar);

    window.pointer(pos2(WIDTH - 40., 34.), PointerButton::Primary);
    window.click("Saved PNGs", Area::Workspace);
    window.label("Close saved PNGs", Area::Any);
    window.key(Key::K, Modifiers::COMMAND);
    assert!(window.app.starred_sidebar);
    window.label("Close saved PNGs", Area::Any);
    window.key(Key::Escape, Modifiers::NONE);
    window.wait(|window| window.text("Close saved PNGs", Area::Any).is_none());
    assert!(window.app.starred_sidebar);

    let body = window.label(ORDINARY_BODY, Area::Workspace);
    window.pointer(body, PointerButton::Secondary);
    window.click("Saved stars…", Area::Workspace);
    window.label("Saved stars", Area::Any);
    window.key(Key::K, Modifiers::COMMAND);
    assert!(window.app.starred_sidebar);
    window.label("Saved stars", Area::Any);
    window.key(Key::Escape, Modifiers::NONE);
    window.wait(|window| window.text("Saved stars", Area::Any).is_none());
    assert!(window.app.starred_sidebar);
    assert_eq!(window.app.model.active_id(), Some(ordinary as u64));
    assert_eq!(db.conversation_preferences(ordinary).unwrap(), before);

    window.key(Key::K, Modifiers::COMMAND);
    window.wait(|window| !window.app.starred_sidebar);
}

#[test]
fn ready_starred_result_yields_to_focused_composer_and_find_edit_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace");
    drop(Studio::open_workspace(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    let ordinary = direct(&mut db, 1, ORDINARY) as u64;
    let target = direct(&mut db, 2, "Another chat with a saved star");
    message(&mut db, ordinary as i64, "ordinary-note", ORDINARY_BODY);
    let id = message(&mut db, target, "other-chat-star", STAR);
    db.set_message_star(db.message_star(target, id).unwrap().version, true)
        .unwrap();

    let mut window = Window::open(&path, ThemeChoice::Light);
    window.click(ORDINARY, Area::Sidebar);
    window.wait(|window| {
        window
            .app
            .durable
            .as_ref()
            .is_some_and(|session| !session.locked(ordinary))
    });
    let generation = super::selection_generation(&window.ctx);
    let composer = Id::new(("draft", ordinary));
    window
        .ctx
        .memory_mut(|memory| memory.request_focus(composer));
    window.text_input(DRAFT);
    assert_eq!(window.app.model.selected().draft, DRAFT);
    // egui uses the supplied frame time for its undo stability window.
    window.time += 2.;
    window.frame(vec![]);

    window.starred();
    for (key, modifiers, expected) in [
        (
            Key::Backspace,
            Modifiers::NONE,
            DRAFT.strip_suffix('t').unwrap(),
        ),
        (Key::Z, Modifiers::COMMAND, DRAFT),
    ] {
        window.click(STAR, Area::Sidebar);
        window
            .app
            .durable
            .as_mut()
            .unwrap()
            .wait_for_starred_activation_for_test();
        // Do not click the composer: a separate pointer guard would then
        // mask a regression in keyboard-only activation ownership.
        window
            .ctx
            .memory_mut(|memory| memory.request_focus(composer));
        window.key(key, modifiers);
        assert_eq!(window.app.model.active_id(), Some(ordinary));
        assert_eq!(super::selection_generation(&window.ctx), generation);
        assert_eq!(window.app.model.selected().draft, expected);
    }

    window.key(Key::F, Modifiers::COMMAND);
    window.label("Find in chat", Area::Workspace);
    window.text_input("An ordinary beaconX");
    window.label("An ordinary beaconX", Area::Workspace);
    window.click(STAR, Area::Sidebar);
    window
        .app
        .durable
        .as_mut()
        .unwrap()
        .wait_for_starred_activation_for_test();
    let find = Id::new((
        "find-in-chat",
        super::view_session_id(&window.ctx),
        ordinary,
    ))
    .with("query");
    window.ctx.memory_mut(|memory| memory.request_focus(find));
    window.key(Key::Backspace, Modifiers::NONE);
    window.label("1 / 1", Area::Workspace);
    assert_eq!(window.app.model.active_id(), Some(ordinary));
    assert_eq!(super::selection_generation(&window.ctx), generation);
    assert_eq!(window.app.model.selected().draft, DRAFT);

    // The same valid result still opens on a fresh click with no competing
    // editor input. The cancels above did not merely break row activation.
    window.click(STAR, Area::Sidebar);
    window.wait(|window| window.app.model.active_id() == Some(target as u64));
}

#[test]
fn timeline_star_and_unstar_refresh_the_viewed_older_page_without_leaving_the_chat() {
    const OLDER: &str = "Older page sentinel";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace");
    drop(Studio::open_workspace(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    let ordinary = direct(&mut db, 1, ORDINARY);
    let others = direct(&mut db, 2, "Other saved messages");
    let changed = message(&mut db, ordinary, "old-target", ORDINARY_BODY);
    let quote = message(&mut db, ordinary, "draft-quote", "Separate saved quote");
    let kept = message(&mut db, others, "old-keeper", OLDER);
    db.set_message_star(db.message_star(others, kept).unwrap().version, true)
        .unwrap();
    for i in 0..12 {
        let id = message(
            &mut db,
            others,
            &format!("newer-star-{i}"),
            "Head page fixture",
        );
        db.set_message_star(db.message_star(others, id).unwrap().version, true)
            .unwrap();
    }
    let draft = db
        .save_draft(db.draft(ordinary).unwrap().version, DRAFT, Some(quote))
        .unwrap();
    let prefs = db
        .update_conversation(ordinary, 0, Change::MarkUnread(true))
        .unwrap();
    let read_position = db.reading_position(ordinary).unwrap();
    let history = db.page(ordinary, None, 10).unwrap();

    let mut window = Window::open(&path, ThemeChoice::Dark);
    window.click(ORDINARY, Area::Sidebar);
    window.wait(|window| {
        window.app.model.active_chat().is_some_and(|chat| {
            chat.id == ordinary as u64 && chat.draft == DRAFT && chat.reply_to == Some(quote as u64)
        })
    });
    let generation = super::selection_generation(&window.ctx);
    window.starred();
    window.click("Next page", Area::Sidebar);
    window.label(OLDER, Area::Sidebar);
    assert!(window.text(ORDINARY_BODY, Area::Sidebar).is_none());
    assert!(window.text("Head page fixture", Area::Sidebar).is_none());

    for (action, desired) in [("Star", true), ("Unstar", false)] {
        let body = window.label(ORDINARY_BODY, Area::Workspace);
        window.pointer(body, PointerButton::Secondary);
        window.click(action, Area::Workspace);
        window.wait(|window| {
            db.message_star(ordinary, changed).unwrap().starred == desired
                && window.text(ORDINARY_BODY, Area::Sidebar).is_some() == desired
                && window.text(OLDER, Area::Sidebar).is_some()
                && window.text("First page", Area::Sidebar).is_some()
        });
        assert!(window.text("Head page fixture", Area::Sidebar).is_none());
        assert!(window.app.starred_sidebar);
        assert_eq!(window.app.model.active_id(), Some(ordinary as u64));
        assert_eq!(super::selection_generation(&window.ctx), generation);
        assert_eq!(
            (
                window.app.model.selected().draft.as_str(),
                window.app.model.selected().reply_to
            ),
            (DRAFT, Some(quote as u64))
        );
    }

    assert_eq!(db.draft(ordinary).unwrap(), draft);
    assert_eq!(db.conversation_preferences(ordinary).unwrap(), prefs);
    assert_eq!(db.reading_position(ordinary).unwrap(), read_position);
    assert_eq!(db.page(ordinary, None, 10).unwrap(), history);
}

#[cfg(target_os = "linux")]
mod workspace_pin_inspector;
