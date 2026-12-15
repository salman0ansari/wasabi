use super::*;
use crate::shell::{Studio, ThemeChoice};
use eframe::egui::{
    DroppedFile, Event, FullOutput, PointerButton, Pos2, RawInput, Rect, Shape, vec2,
};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use wasabi_backend::{SendText, Store};

const SIZE: Vec2 = vec2(1280., 800.);
const COMPOSER: &str = "Keep the original draft";

struct Window {
    app: Studio,
    ctx: Context,
    time: f64,
}

impl Window {
    fn new(app: Studio) -> Self {
        let mut this = Self {
            app,
            ctx: Context::default(),
            time: 0.,
        };
        this.frame(vec![], vec![]);
        this
    }

    fn frame(&mut self, events: Vec<Event>, dropped_files: Vec<DroppedFile>) -> FullOutput {
        self.time += 1. / 60.;
        let modifiers = events
            .iter()
            .find_map(|event| match event {
                Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        self.ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)),
                time: Some(self.time),
                modifiers,
                events,
                dropped_files,
                ..Default::default()
            },
            |ctx| self.app.show(ctx),
        )
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(
                vec![Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers,
                }],
                vec![],
            );
        }
    }

    fn type_text(&mut self, value: &str) {
        self.frame(vec![Event::Text(value.into())], vec![]);
    }

    fn wait(&mut self, label: &str) -> Pos2 {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let out = self.frame(vec![], vec![]);
            if let Some(at) = position(&out, label) {
                return at;
            }
            assert!(Instant::now() < until, "expected visible {label:?}");
            thread::sleep(Duration::from_millis(6));
        }
    }

    fn click(&mut self, label: &str) {
        let at = self.wait(label);
        self.frame(vec![Event::PointerMoved(at)], vec![]);
        for pressed in [true, false] {
            self.frame(
                vec![Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
                vec![],
            );
        }
        self.frame(vec![], vec![]);
    }
}

fn position(output: &FullOutput, label: &str) -> Option<Pos2> {
    fn inner(shape: &Shape, clip: Rect, label: &str) -> Option<Pos2> {
        match shape {
            Shape::Text(t) if t.galley.text() == label => clip
                .intersect(Rect::from_min_size(t.pos, t.galley.size()))
                .is_positive()
                .then(|| t.pos + t.galley.size() / 2.),
            Shape::Vec(shapes) => shapes.iter().find_map(|shape| inner(shape, clip, label)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|shape| inner(&shape.shape, shape.clip_rect, label))
}

fn wait_draft(window: &mut Window, path: &Path, id: u64, expected: &str) {
    let db = Store::open(path).unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        window.frame(vec![], vec![]);
        if db.draft(id as i64).unwrap().text == expected {
            return;
        }
        assert!(Instant::now() < until, "expected draft to be saved");
        thread::sleep(Duration::from_millis(6));
    }
}

#[test]
fn actual_new_chat_opens_exact_id_keeps_old_draft_and_reopens_via_search() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    let mut window = Window::new(Studio::open_durable(&path).unwrap());
    let old = window.app.model.active;
    window.click("Write a message");
    window.type_text(COMPOSER);
    wait_draft(&mut window, &path, old, COMPOSER);

    window.click("New chat");
    window.wait("New local chat");
    window.key(Key::Enter, Modifiers::NONE); // empty is inert
    window.wait("New local chat");
    window.wait("Name this conversation");
    window.type_text("Sketch notebook");
    window.wait("Sketch notebook");
    window.key(Key::Enter, Modifiers::NONE);
    window.wait("Local chat #1024 · No delivery");
    let created = window.app.model.active;
    assert_ne!(created, old);
    assert_eq!(window.app.model.selected().name, "Sketch notebook");
    let db = Store::open(&path).unwrap();
    let persisted = db.local_chat(created as i64).unwrap().unwrap();
    assert_eq!(persisted.label, "Sketch notebook");
    assert_eq!(db.local_chat_page(None, 10).unwrap().rows, [persisted]);
    assert_eq!(db.draft(old as i64).unwrap().text, COMPOSER);
    assert!(db.page(old as i64, None, 10).unwrap().is_empty());
    assert!(db.page(created as i64, None, 10).unwrap().is_empty());
    window.wait("Write a message");
    let wait = Instant::now() + Duration::from_secs(2);
    while !window
        .ctx
        .memory(|memory| memory.has_focus(Id::new(("draft", created))))
    {
        window.frame(vec![], vec![]);
        assert!(Instant::now() < wait, "new composer should gain focus");
        thread::sleep(Duration::from_millis(5));
    }
    window.type_text("Private fixture draft");
    wait_draft(&mut window, &path, created, "Private fixture draft");
    drop(window);
    drop(db);

    let mut window = Window::new(Studio::open_durable(&path).unwrap());
    window.app.set_theme(ThemeChoice::Dark);
    window.key(Key::K, Modifiers::COMMAND);
    window.type_text("Sketch");
    window.wait("No messages yet");
    window.key(Key::Enter, Modifiers::NONE);
    window.wait("Private fixture draft");
    assert_eq!(window.app.model.active, created);
    assert_eq!(window.app.model.selected().draft, "Private fixture draft");
    assert_eq!(
        window
            .app
            .model
            .chats
            .iter()
            .find(|chat| chat.id == old)
            .unwrap()
            .draft,
        COMPOSER
    );
}

#[test]
fn saved_chat_pagination_hydrates_exact_names_and_lazily_reads_old_history() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    drop(Studio::open_durable(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    let mut very_old = None;
    for index in 1..=35u128 {
        let label = match index {
            1 => "Half-forgotten notebook".into(),
            34 | 35 => "Shared label".into(),
            _ => format!("Fixture {index}"),
        };
        let chat = db
            .create_local_chat(CreateLocalChat {
                request_key: index.to_be_bytes(),
                label: &label,
            })
            .unwrap();
        if index == 1 {
            let row = db
                .enqueue_text(SendText {
                    conversation: chat.id,
                    request_key: "older-durable-row",
                    text: "Older message loads on demand",
                    reply_to: None,
                    now_ms: 4,
                })
                .unwrap();
            db.save_draft(
                db.draft(chat.id).unwrap().version,
                "Old quoted draft",
                Some(row),
            )
            .unwrap();
            very_old = Some((chat.id as u64, row as u64));
        }
    }
    let (old_id, old_message) = very_old.unwrap();
    let mut window = Window::new(Studio::open_durable(&path).unwrap());
    assert_eq!(
        window
            .app
            .model
            .chats
            .iter()
            .filter(|c| c.name.starts_with("Shared label · #"))
            .count(),
        2
    );
    assert!(!window.app.model.chats.iter().any(|chat| chat.id == old_id));
    window.key(Key::K, Modifiers::COMMAND);
    window.type_text("Half-forgotten");
    window.wait("No matches in loaded chats");
    window.click("Load more local chats");
    window.wait("Half-forgotten notebook");
    assert!(
        window
            .app
            .model
            .chats
            .iter()
            .find(|chat| chat.id == old_id)
            .unwrap()
            .messages
            .is_empty()
    );
    window.key(Key::K, Modifiers::COMMAND);
    window.key(Key::Enter, Modifiers::NONE);
    window.wait("Old quoted draft");
    assert_eq!(window.app.model.selected().id, old_id);
    assert_eq!(window.app.model.selected().reply_to, Some(old_message));
    let until = Instant::now() + Duration::from_secs(3);
    while window.app.model.selected().messages.is_empty() {
        window.frame(vec![], vec![]);
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(6));
    }
    assert_eq!(window.app.model.selected().messages[0].id, old_message);
}

#[test]
fn sqlite_fault_can_hide_and_retry_the_same_intent_without_sending_or_changing_selection() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    let mut window = Window::new(Studio::open_durable(&path).unwrap());
    let old = window.app.model.active;
    let raw = rusqlite::Connection::open(path.join("wasabi-backend.sqlite3")).unwrap();
    raw.execute_batch(
        "CREATE TRIGGER deny_test_create BEFORE INSERT ON local_chat_creations
         BEGIN SELECT RAISE(ABORT, 'isolated fixture failure'); END;",
    )
    .unwrap();
    window.click("New chat");
    window.wait("Name this conversation");
    window.type_text("Persistent request");
    window.key(Key::Enter, Modifiers::NONE);
    window
        .wait("Couldn't verify creation. Retry this same request, or check Chats after reopening.");
    window.click("Hide");
    assert_eq!(window.app.model.active, old);
    assert!(
        Store::open(&path)
            .unwrap()
            .local_chat_page(None, 32)
            .unwrap()
            .rows
            .is_empty()
    );
    raw.execute_batch("DROP TRIGGER deny_test_create;").unwrap();

    window.click("New chat");
    window.wait("Persistent request");
    window.click("Retry creation");
    window.wait("Local chat #1024 · No delivery");
    let db = Store::open(&path).unwrap();
    let rows = db.local_chat_page(None, 32).unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "Persistent request");
    assert!(db.page(old as i64, None, 32).unwrap().is_empty());
}

#[test]
fn new_chat_modal_owns_shortcuts_drops_and_cancel_without_leaking_input() {
    let mut window = Window::new(Studio::default());
    assert!(position(&window.frame(vec![], vec![]), "New chat").is_none());

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    let file = root.path().join("dropped.png");
    std::fs::write(&file, b"not an image").unwrap();
    let mut window = Window::new(Studio::open_durable(&path).unwrap());
    let old = window.app.model.active;
    window.click("Write a message");
    window.type_text(COMPOSER);
    wait_draft(&mut window, &path, old, COMPOSER);
    window.click("New chat");
    window.wait("New local chat");
    window.frame(
        vec![],
        vec![DroppedFile {
            path: Some(file),
            ..Default::default()
        }],
    );
    window.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
    assert!(!crate::command_palette::is_open(&window.ctx));
    window.type_text("Unused name");
    window.key(Key::Escape, Modifiers::NONE);
    let out = window.frame(vec![], vec![]);
    assert!(position(&out, "PNG attachment").is_none());
    assert!(position(&out, "New local chat").is_none());
    assert_eq!(window.app.model.active, old);
    assert_eq!(window.app.model.selected().draft, COMPOSER);
    assert!(
        Store::open(&path)
            .unwrap()
            .page(old as i64, None, 20)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_uncertain_reply_retains_exact_key_and_a_new_selection_revokes_old_focus_owner() {
    let ctx = Context::default();
    let owner = Selection::at(&ctx, Some(1));
    let mut form = Form {
        intent: Some(Intent {
            key: [13; 16],
            label: "Original private label".to_owned(),
        }),
        ..Default::default()
    };
    assert!(form.finish(Err(Error::WorkerClosed), owner).is_none());
    assert!(form.uncertain);
    assert_eq!(form.intent.as_ref().unwrap().key, [13; 16]);
    assert_eq!(
        form.intent.as_ref().unwrap().label,
        "Original private label"
    );
    assert!(!owner.current(&ctx, Some(2)));
    ctx.data_mut(|data| data.insert_temp(Id::new("explicit-chat-selection"), 1u64));
    assert!(
        !owner.current(&ctx, Some(1)),
        "even a repeated explicit selection supersedes"
    );
}

#[test]
fn a_real_delayed_create_ack_does_not_steal_a_newer_explicit_chat_selection() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    let mut window = Window::new(Studio::open_durable(&path).unwrap());
    let later = window.app.model.chats[1].id;
    let raw = rusqlite::Connection::open(path.join("wasabi-backend.sqlite3")).unwrap();
    raw.execute_batch("BEGIN IMMEDIATE;").unwrap();

    window.click("New chat");
    window.wait("Name this conversation");
    window.type_text("Created in the background");
    window.key(Key::Enter, Modifiers::NONE);
    window.wait("Creating the local chat…");
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)),
        time: Some(window.time),
        ..Default::default()
    };
    // Exercise the actual shared navigation entry point, as if another
    // accepted UI action arrived while the store was still blocked.
    let _ = window.ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            shell::open_chat(ui, &mut window.app.model, later);
        });
    });
    raw.execute_batch("ROLLBACK;").unwrap();

    window.wait("Local chat saved. You stayed in your current conversation.");
    assert_eq!(window.app.model.active, later);
    let db = Store::open(&path).unwrap();
    let rows = db.local_chat_page(None, 32).unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "Created in the background");
    assert!(
        window
            .app
            .model
            .chats
            .iter()
            .any(|chat| chat.id == rows[0].id as u64)
    );
}

#[test]
fn accepted_typed_name_beats_late_raw_discovery_without_overwriting_the_chat() {
    use wasabi_backend::local_chat_names::{LocalChatRenameOutcome, RenameLocalChat};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("projection");
    let (empty, model) = DurableText::open_workspace(&path).unwrap();
    assert!(model.chats.is_empty());
    empty.close().unwrap();

    let mut db = Store::open(&path).unwrap();
    let before = db
        .create_local_chat(CreateLocalChat {
            request_key: [83; 16],
            label: "One title",
        })
        .unwrap();
    let other = db
        .create_local_chat(CreateLocalChat {
            request_key: [84; 16],
            label: "One title",
        })
        .unwrap();
    let stale_summary = db.conversation_summary(before.id).unwrap();
    let older = db.local_chat_name(before.id).unwrap().unwrap();
    let (mut durable, mut model) = DurableText::open_workspace(&path).unwrap();
    let id = before.id as u64;
    model.select(id);
    model.selected_mut().draft = "Untouched private draft".into();
    let LocalChatRenameOutcome::Renamed(new) = db
        .rename_local_chat(RenameLocalChat {
            expected: older.version,
            label: "Updated title",
        })
        .unwrap()
    else {
        panic!("fixture rename");
    };
    assert!(durable.apply_local_chat_name(&mut model, new));
    // Proof for each actual raw arrival path: older typed result, page/create
    // discovery, and archive/favourite/Starred ChatSummary hydration.
    assert!(!durable.apply_local_chat_name(&mut model, older));
    durable.attach_local_chat(&mut model, before);
    durable.attach_saved_summary(&mut model, id, stale_summary);
    durable.label_local_chats(&mut model);

    assert_eq!(model.active_id(), Some(id));
    assert_eq!(model.selected().name, "Updated title");
    assert_eq!(model.selected().initials, "UT");
    assert_eq!(model.selected().draft, "Untouched private draft");
    assert_eq!(
        model
            .chats
            .iter()
            .find(|chat| chat.id == other.id as u64)
            .unwrap()
            .name,
        "One title"
    );
    durable.close().unwrap();
}
