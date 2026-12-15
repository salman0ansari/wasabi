use crate::shell::{Studio, ThemeChoice};
use eframe::egui::{
    Context, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, pos2,
    vec2,
};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use wasabi_backend::{
    InboundText, SendText, Store, application::PreferenceResult, groups::FixtureActorId,
    inbox_state::Change, local_chats::CreateLocalChat,
};

pub(in crate::durable_text) struct Window {
    pub(in crate::durable_text) app: Studio,
    ctx: Context,
    out: FullOutput,
    time: f64,
}

impl Window {
    pub(in crate::durable_text) fn open(path: &Path, dark: bool) -> Self {
        let mut app = Studio::open_durable(path).unwrap();
        app.set_theme(if dark {
            ThemeChoice::Dark
        } else {
            ThemeChoice::Light
        });
        let mut this = Self {
            app,
            ctx: Context::default(),
            out: FullOutput::default(),
            time: 0.,
        };
        this.frame(vec![]);
        this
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
        self.out = self.ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
                events,
                modifiers,
                time: Some(self.time),
                ..Default::default()
            },
            |ctx| self.app.show(ctx),
        );
    }

    pub(in crate::durable_text) fn text(&self, label: &str, sidebar: bool) -> Option<Pos2> {
        fn find(shape: &Shape, clip: Rect, label: &str, sidebar: bool) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if text.galley.text() == label => {
                    let rect = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    (rect.is_positive() && (!sidebar || rect.center().x < 392.))
                        .then(|| rect.center())
                }
                Shape::Vec(shapes) => shapes.iter().find_map(|s| find(s, clip, label, sidebar)),
                _ => None,
            }
        }
        self.out
            .shapes
            .iter()
            .find_map(|s| find(&s.shape, s.clip_rect, label, sidebar))
    }

    #[track_caller]
    pub(in crate::durable_text) fn wait_until(&mut self, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            self.frame(vec![]);
            if condition(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "archive flow did not reach expected UI state"
            );
            std::thread::sleep(Duration::from_millis(6));
        }
    }

    #[track_caller]
    pub(in crate::durable_text) fn wait_label(&mut self, label: &str, sidebar: bool) -> Pos2 {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            self.frame(vec![]);
            if let Some(pos) = self.text(label, sidebar) {
                return pos;
            }
            assert!(
                Instant::now() < deadline,
                "couldn't find UI label {label:?}"
            );
            std::thread::sleep(Duration::from_millis(6));
        }
    }

    pub(in crate::durable_text) fn click_at(&mut self, pos: Pos2) {
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                pressed,
                button: PointerButton::Primary,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.frame(vec![]);
    }

    #[track_caller]
    pub(in crate::durable_text) fn click(&mut self, label: &str, sidebar: bool) {
        let pos = self.wait_label(label, sidebar);
        self.click_at(pos);
    }

    pub(in crate::durable_text) fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers,
            }]);
        }
    }

    pub(in crate::durable_text) fn type_text(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.into())]);
    }

    pub(in crate::durable_text) fn open_menu(&mut self, action: &str) {
        self.click_at(pos2(1240., 34.));
        self.wait_until(|window| {
            window.text(action, false).is_some()
                && window
                    .text("Reading saved chat preferences…", false)
                    .is_none()
        });
    }

    pub(in crate::durable_text) fn menu(&mut self, action: &str) {
        self.open_menu(action);
        self.click(action, false);
    }
}

fn archive(db: &mut Store, id: i64) {
    let revision = db.conversation_preferences(id).unwrap().revision;
    db.update_conversation(id, revision, Change::Archive(true))
        .unwrap();
}

fn enqueue(db: &mut Store, id: i64, key: &str, text: &str) -> i64 {
    db.enqueue_text(SendText {
        conversation: id,
        request_key: key,
        text,
        now_ms: 5,
        reply_to: None,
    })
    .unwrap()
}

#[test]
fn archive_and_restore_reopen_the_same_local_chat_without_touching_draft_unread_or_delivery() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    drop(Studio::open_durable(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    let queued = enqueue(&mut db, 1, "stays-local", "A local saved message");
    db.ingest_text(InboundText {
        stream_key: "archive-fixtures",
        event_key: "unread",
        sequence: 1,
        conversation: 1,
        text: "Existing unread input",
        reply_to: None,
        created_ms: 6,
    })
    .unwrap();
    db.update_conversation(1, 0, Change::MarkUnread(true))
        .unwrap();
    let draft = db
        .save_draft(
            db.draft(1).unwrap().version,
            "Unsent archive draft",
            Some(queued),
        )
        .unwrap();
    let before = db.page(1, None, 10).unwrap();

    let mut window = Window::open(&path, false);
    window.wait_label("Mira Kapoor", true);
    assert!(window.text("Archived", true).is_none());
    window.click("Mira Kapoor", true);
    assert_eq!(window.app.model.active, 1);
    window.menu("Archive locally");
    window.wait_label("Archived", true);
    assert!(window.text("Mira Kapoor", true).is_none());
    assert_eq!(window.app.model.active, 1);
    assert_eq!(window.app.model.selected().draft, draft.text);
    let props = db.conversation_preferences(1).unwrap();
    assert!(props.archived && props.marked_unread);
    assert_eq!(props.read_through, 0);
    assert_eq!(db.draft(1).unwrap(), draft);
    assert_eq!(db.page(1, None, 10).unwrap(), before);
    drop(window);

    let mut window = Window::open(&path, true);
    assert!(window.text("Mira Kapoor", true).is_none());
    window.click("Archived", true);
    window.click("Mira Kapoor", true);
    assert_eq!(window.app.model.active, 1);
    assert_eq!(window.app.model.selected().unread, 1);
    window.menu("Restore to chats");
    window.wait_label("No archived chats", true);
    assert_eq!(window.app.model.active, 1);
    assert_eq!(window.app.model.selected().draft, draft.text);
    window.click("Back to chats", true);
    window.wait_label("Mira Kapoor", true);
    assert!(window.text("Archived", true).is_none());
    let props = db.conversation_preferences(1).unwrap();
    assert!(!props.archived && props.marked_unread);
    assert_eq!(db.draft(1).unwrap(), draft);
    assert_eq!(db.page(1, None, 10).unwrap(), before);
}

#[test]
fn regular_search_is_not_starved_by_newer_archived_hits_and_switches_scope_safely() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    drop(Studio::open_durable(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    let old = enqueue(&mut db, 1, "old-visible", "zebra beacon in normal inbox");
    for i in 0..45 {
        enqueue(
            &mut db,
            2,
            &format!("hidden-{i}"),
            "zebra beacon in archive",
        );
    }
    archive(&mut db, 2);
    drop(db);
    let mut window = Window::open(&path, false);
    window.key(Key::K, Modifiers::COMMAND);
    window.type_text("zebra beacon");
    window.wait_label("Messages · 1", true);
    assert!(window.text("Weekend Club", true).is_none());
    window.key(Key::ArrowDown, Modifiers::NONE);
    window.key(Key::Enter, Modifiers::NONE);
    window.wait_label("Return to latest", false);
    assert_eq!(window.app.model.active, 1);
    assert!(
        window
            .app
            .model
            .selected()
            .messages
            .iter()
            .any(|row| row.id == old as u64)
    );

    window.click("Archived", true);
    window.key(Key::K, Modifiers::COMMAND);
    window.type_text("zebra beacon");
    window.wait_label("Messages · 20", true);
    assert!(window.text("Mira Kapoor", true).is_none());
    window.key(Key::ArrowDown, Modifiers::NONE);
    window.key(Key::Enter, Modifiers::NONE);
    window.wait_label("Return to latest", false);
    assert_eq!(window.app.model.active, 2);
    window.click("Back to chats", true);
    assert_eq!(window.app.model.query, "zebra beacon");
    window.wait_label("Messages · 1", true);
    assert!(window.text("Weekend Club", true).is_none());
}

#[test]
fn search_discloses_unloaded_archive_match_then_opens_exact_group_context() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    drop(Studio::open_durable(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    let group = db
        .create_allocated_fixture_group("Saved archive group", FixtureActorId::new(1).unwrap())
        .unwrap()
        .conversation();
    let message = enqueue(&mut db, group, "old-group-row", "Historic group fixture");
    archive(&mut db, group);
    for i in 1..=34u128 {
        let direct = db
            .create_local_chat(CreateLocalChat {
                request_key: i.to_be_bytes(),
                label: &format!("Archived fixture {i}"),
            })
            .unwrap();
        enqueue(&mut db, direct.id, &format!("new-{i}"), "Newer message");
        archive(&mut db, direct.id);
    }
    drop(db);
    let mut window = Window::open(&path, true);
    window.click("Archived", true);
    assert!(
        !window
            .app
            .model
            .chats
            .iter()
            .any(|chat| chat.id == group as u64)
    );
    window.key(Key::K, Modifiers::COMMAND);
    window.type_text("Historic group fixture");
    window.wait_label("Some matches are in chats not loaded yet.", true);
    assert!(window.text("Messages · 1", true).is_none());
    window.click("Load more archived chats", true);
    window.wait_label("Messages · 1", true);
    window.key(Key::K, Modifiers::COMMAND);
    window.key(Key::ArrowDown, Modifiers::NONE);
    window.key(Key::Enter, Modifiers::NONE);
    window.wait_label("Return to latest", false);
    assert_eq!(window.app.model.active, group as u64);
    window.click("Return to latest", false);
    window.wait_until(|w| {
        w.app
            .model
            .selected()
            .messages
            .iter()
            .any(|row| row.id == message as u64)
    });
    assert_eq!(window.app.model.active, group as u64);
    assert!(window.app.model.selected().group);
    assert_eq!(
        window
            .app
            .model
            .chats
            .iter()
            .filter(|chat| chat.id == group as u64)
            .count(),
        1
    );
}

#[test]
fn stale_archive_page_cannot_restore_a_finished_scope_or_replace_new_selection() {
    use super::DurableText;

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    drop(Studio::open_durable(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    archive(&mut db, 2);

    let (mut view, mut model) = DurableText::open(&path).unwrap();
    view.select_archive_tray(true);
    view.request_archive_page();
    assert!(view.archive.pending.is_some());
    // This worker is FIFO: the archived Page reply is in the ticket when
    // the later change completes, but the next UI frame has not polled it.
    let version = db.conversation_preferences(2).unwrap().revision;
    let PreferenceResult::Applied(restored) = view
        .app
        .update_conversation(2, version, Change::Archive(false))
        .unwrap()
        .wait()
        .unwrap()
    else {
        panic!("test restore must be accepted");
    };
    let summary = view.app.conversation_summary(2).unwrap().wait().unwrap();
    assert_eq!(summary.preferences, restored);
    view.controls.apply_chat_summary(&mut model, &summary);
    view.select_archive_tray(false);
    model.select(3);
    model.selected_mut().draft = "Newer work in another chat".into();
    assert!(!view.poll_archive(&mut model));
    assert!(view.archive_order().is_empty());
    assert!(!view.archive_contains(2, true));
    assert!(view.archive_contains(2, false));
    assert!(!view.may_discover_archive());
    assert_eq!(model.active, 3);
    assert_eq!(model.selected().draft, "Newer work in another chat");
}
