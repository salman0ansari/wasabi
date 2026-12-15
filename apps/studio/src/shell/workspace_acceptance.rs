//! Deferred acceptance fixture, intended as a cfg(test) child of Studio's
//! shell after the empty SQLite Workspace implementation freezes. No profile
//! marker, CLI flag, filesystem permissions or migration assumptions here.
use super::{Studio, ThemeChoice};
use crate::timeline;
use eframe::egui::{
    Context, DroppedFile, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect,
    Shape, ViewportCommand, ViewportEvent, ViewportId, pos2, vec2,
};
use std::{
    ffi::OsString,
    path::Path,
    time::{Duration, Instant},
};
use wasabi_backend::{Delivery, InboundReceipt, InboundText, Store, inbox_state::Filter};

mod forward_batch;
mod group_info;
mod message_info;
mod saved_pdfs;

const LABEL: &str = "Workshop fixture";
const DRAFT: &str = "Private draft, not sent";
const BODY: &str = "Workspace finding note";
const WIDTH: f32 = 1280.;
const SIDEBAR_END: f32 = 390.;

#[derive(Clone, Copy)]
enum Area {
    Any,
    Sidebar,
    Workspace,
    Editor,
    GroupDialog,
    ForwardDialog,
    MessageBody,
}

impl Area {
    fn includes(self, center: Pos2) -> bool {
        match self {
            Self::Any => true,
            Self::Sidebar => center.x < SIDEBAR_END,
            Self::Workspace => center.x >= SIDEBAR_END,
            Self::Editor => center.x >= SIDEBAR_END && center.y > 120.,
            Self::MessageBody => center.x >= SIDEBAR_END && (68.0..740.0).contains(&center.y),
            Self::GroupDialog | Self::ForwardDialog => {
                (center.x - WIDTH * 0.5).abs() < 245. && (155.0..720.0).contains(&center.y)
            }
        }
    }
}

struct Window {
    app: Studio,
    ctx: Context,
    out: FullOutput,
    now: f64,
}

impl Window {
    fn with_app(app: Studio, theme: ThemeChoice) -> Self {
        let mut this = Self {
            app,
            ctx: Context::default(),
            out: FullOutput::default(),
            now: 0.,
        };
        this.app.set_theme(theme);
        this.frame(vec![], vec![], false);
        this
    }

    fn open(path: &Path, theme: ThemeChoice) -> Self {
        Self::with_app(Studio::open_workspace(path).unwrap(), theme)
    }

    fn selected(&self) -> Option<&crate::model::Chat> {
        let active = self.app.model.active_id()?;
        self.app.model.chats.iter().find(|chat| chat.id == active)
    }

    fn selected_id(&self) -> Option<u64> {
        self.selected().map(|chat| chat.id)
    }

    fn frame(&mut self, events: Vec<Event>, dropped_files: Vec<DroppedFile>, close: bool) {
        self.now += 1. / 60.;
        let modifiers = events
            .iter()
            .find_map(|event| match event {
                Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, 800.))),
            time: Some(self.now),
            events,
            modifiers,
            dropped_files,
            ..Default::default()
        };
        if close {
            input
                .viewports
                .get_mut(&ViewportId::ROOT)
                .unwrap()
                .events
                .push(ViewportEvent::Close);
        }
        self.out = self.ctx.run(input, |ctx| self.app.show(ctx));
    }

    fn text_where(&self, area: Area, predicate: impl Fn(&str) -> bool) -> Option<Pos2> {
        fn visible_text(
            shape: &Shape,
            clip: Rect,
            area: Area,
            predicate: &impl Fn(&str) -> bool,
        ) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if predicate(text.galley.text()) => {
                    let rect = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    (rect.is_positive() && area.includes(rect.center())).then(|| rect.center())
                }
                Shape::Vec(children) => children
                    .iter()
                    .find_map(|child| visible_text(child, clip, area, predicate)),
                _ => None,
            }
        }
        self.out
            .shapes
            .iter()
            .find_map(|shape| visible_text(&shape.shape, shape.clip_rect, area, &predicate))
    }

    fn text(&self, label: &str, area: Area) -> Option<Pos2> {
        self.text_where(area, |text| text == label)
    }

    #[track_caller]
    fn wait(&mut self, ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            self.frame(vec![], vec![], false);
            if ready(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "workspace acceptance state did not settle"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[track_caller]
    fn wait_label(&mut self, label: &str, area: Area) -> Pos2 {
        self.wait(|window| window.text(label, area).is_some());
        self.text(label, area).unwrap()
    }

    fn pointer(&mut self, at: Pos2, button: PointerButton) {
        self.frame(vec![Event::PointerMoved(at)], vec![], false);
        for pressed in [true, false] {
            self.frame(
                vec![Event::PointerButton {
                    pos: at,
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
                vec![],
                false,
            );
        }
        self.frame(vec![], vec![], false);
    }

    #[track_caller]
    fn click(&mut self, label: &str, area: Area) {
        let pos = self.wait_label(label, area);
        self.pointer(pos, PointerButton::Primary);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(
                vec![Event::Key {
                    key,
                    physical_key: Some(key),
                    modifiers,
                    pressed,
                    repeat: false,
                }],
                vec![],
                false,
            );
        }
    }

    fn type_text(&mut self, value: &str) {
        self.frame(vec![Event::Text(value.to_owned())], vec![], false);
    }

    fn check_empty(&self) {
        assert_eq!(self.app.model.active_id(), None);
        assert_eq!(self.selected_id(), None);
        assert!(self.app.model.chats.is_empty());
        assert!(self.app.model.jump_to.is_none());
        for never in [
            "Mira Kapoor",
            "Weekend Club",
            "Noah Reed",
            "Write a message",
            "Find in chat",
            "Reply",
            "Copy text",
            "PNG attachment",
            "Queue PNG locally",
            "Forward text…",
        ] {
            assert!(
                self.text(never, Area::Any).is_none(),
                "unexpected empty-workspace widget: {never}"
            );
        }
    }

    fn create(&mut self, path: &Path, label: &str) -> u64 {
        self.click("New chat", Area::Sidebar);
        self.wait_label("Create chat", Area::Any);
        self.type_text(label);
        self.key(Key::Enter, Modifiers::NONE);
        let store = Store::open(path).unwrap();
        self.wait(|window| {
            let Some(selected) = window.selected_id() else {
                return false;
            };
            let Ok(page) = store.local_chat_page(None, 2) else {
                return false;
            };
            page.rows.len() == 1
                && page.rows[0].label == label
                && page.rows[0].id as u64 == selected
                && window
                    .app
                    .durable
                    .as_ref()
                    .is_some_and(|store| !store.locked(selected))
        });
        let id = self.selected_id().unwrap();
        assert_eq!(store.local_chat(id as i64).unwrap().unwrap().label, label);
        id
    }

    fn preferences(&mut self, action: &str) {
        // Current stable desktop header anchor. Replace with accessibility
        // widget position if the v16 shell changes header control placement.
        self.pointer(pos2(WIDTH - 40., 34.), PointerButton::Primary);
        self.wait(|window| {
            window.text(action, Area::Workspace).is_some()
                && window
                    .text("Reading saved chat preferences…", Area::Any)
                    .is_none()
        });
        self.click(action, Area::Workspace);
    }

    fn clean_close(mut self) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            self.frame(vec![], vec![], true);
            let blocked = self
                .out
                .viewport_output
                .values()
                .flat_map(|viewport| &viewport.commands)
                .any(|command| matches!(command, ViewportCommand::CancelClose));
            if !blocked {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "workspace never became safe to close"
            );
            self.frame(vec![], vec![], false);
            std::thread::sleep(Duration::from_millis(5));
        }
        eframe::App::on_exit(&mut self.app, None);
    }
}

fn receive(store: &mut Store, chat: u64) -> i64 {
    let InboundReceipt::Applied(message) = store
        .ingest_text(InboundText {
            stream_key: "workspace-acceptance",
            event_key: "one-incoming",
            sequence: 1,
            conversation: chat as i64,
            text: BODY,
            reply_to: None,
            created_ms: 2,
        })
        .unwrap()
    else {
        panic!("expected one fixture input");
    };
    message
}

#[test]
fn empty_workspace_creates_exact_local_chat_restores_draft_and_searches_only_chosen_scope() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first-workspace");
    assert!(!path.exists(), "the app must initialize this absent path");
    let mut window = Window::open(&path, ThemeChoice::Light);
    window.wait_label("New chat", Area::Sidebar);
    window.wait_label("No chats yet", Area::Workspace);
    window.wait_label("Offline workspace · Delivery off", Area::Any);
    window.check_empty();
    let mut db = Store::open(&path).unwrap();
    for filter in [Filter::Inbox, Filter::Archived, Filter::Favourites] {
        assert!(
            db.list_conversations(filter, None, 10)
                .unwrap()
                .rows
                .is_empty()
        );
    }

    let id = window.create(&path, LABEL);
    // This is an explicit hit on the current workspace's composer, not
    // a model mutation or direct editor callback.
    window.click("Write a message", Area::Workspace);
    window.type_text(DRAFT);
    window.wait(|window| {
        window
            .selected()
            .is_some_and(|chat| chat.id == id && chat.draft == DRAFT)
    });
    window.clean_close();
    assert_eq!(db.draft(id as i64).unwrap().text, DRAFT);
    assert!(db.draft(id as i64).unwrap().reply_to.is_none());
    assert!(db.page(id as i64, None, 10).unwrap().is_empty());

    let message = receive(&mut db, id);
    let mut window = Window::open(&path, ThemeChoice::Dark);
    window.wait_label("Choose a chat", Area::Workspace);
    assert_eq!(window.app.model.active_id(), None);
    window.click(LABEL, Area::Sidebar);
    window.wait(|window| {
        window
            .selected()
            .is_some_and(|chat| chat.id == id && chat.draft == DRAFT)
    });
    assert_eq!(db.conversation_summary(id as i64).unwrap().unread, 1);

    window.key(Key::K, Modifiers::COMMAND);
    window.type_text(BODY);
    window.wait_label("Messages · 1", Area::Sidebar);
    window.key(Key::ArrowDown, Modifiers::NONE);
    window.key(Key::Enter, Modifiers::NONE);
    window.wait_label("Return to latest", Area::Workspace);
    assert_eq!(window.selected_id(), Some(id));

    window.preferences("Archive locally");
    window.wait_label("Archived", Area::Sidebar);
    assert_eq!(window.selected_id(), Some(id));
    assert!(db.conversation_preferences(id as i64).unwrap().archived);
    // The ordinary Inbox search cannot still surface the now archived row.
    window.wait_label("No matching chats or messages", Area::Sidebar);
    window.click("Archived", Area::Sidebar);
    window.click(LABEL, Area::Sidebar);
    window.key(Key::K, Modifiers::COMMAND);
    window.type_text(BODY);
    window.wait_label("Messages · 1", Area::Sidebar);
    window.key(Key::ArrowDown, Modifiers::NONE);
    window.key(Key::Enter, Modifiers::NONE);
    window.wait_label("Return to latest", Area::Workspace);
    assert_eq!(window.selected_id(), Some(id));

    let saved = db.conversation_summary(id as i64).unwrap();
    assert_eq!((saved.unread, saved.preferences.read_through), (1, 0));
    assert_eq!(db.draft(id as i64).unwrap().text, DRAFT);
    let rows = db.page(id as i64, None, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].id, rows[0].delivery),
        (message, Delivery::Received)
    );
}

fn minimal_png(path: &Path) {
    let output = std::fs::File::create(path).unwrap();
    let mut encoder = png::Encoder::new(output, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[34, 107, 72, 255]).unwrap();
    writer.finish().unwrap();
}

#[test]
fn a_new_empty_workspace_cannot_inherit_find_reply_or_dropped_png_input() {
    const OLD_QUERY: &str = "Search from the old workspace only";
    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("old-workspace");
    let new_path = dir.path().join("new-workspace");
    let png_path = dir.path().join("isolated-drop.png");
    minimal_png(&png_path);

    let mut old = Window::open(&old_path, ThemeChoice::Light);
    let old_id = old.create(&old_path, LABEL);
    old.clean_close();
    let mut old_store = Store::open(&old_path).unwrap();
    receive(&mut old_store, old_id);

    let mut window = Window::open(&old_path, ThemeChoice::Light);
    window.click(LABEL, Area::Sidebar);
    window.wait_label(BODY, Area::Workspace);
    window.key(Key::F, Modifiers::COMMAND);
    window.wait_label("Find in chat", Area::Workspace);
    assert!(timeline::find_open(&window.ctx, old_id));
    window.type_text(OLD_QUERY);
    window.wait_label(OLD_QUERY, Area::Workspace);
    // Leave a real timeline menu and Find state in the same egui Context.
    let bubble = window.wait_label(BODY, Area::Workspace);
    window.pointer(bubble, PointerButton::Secondary);
    let previous_reply = window.wait_label("Reply", Area::Workspace);
    assert!(timeline::find_open(&window.ctx, old_id));

    assert!(!new_path.exists());
    let old_app = std::mem::replace(&mut window.app, Studio::open_workspace(&new_path).unwrap());
    drop(old_app);
    window.frame(vec![], vec![], false);
    window.check_empty();
    assert!(!timeline::find_open(&window.ctx, old_id));
    window.pointer(previous_reply, PointerButton::Primary);
    window.key(Key::F, Modifiers::COMMAND);
    window.type_text("Not a workspace draft");
    window.key(Key::Enter, Modifiers::NONE);
    window.frame(
        vec![],
        vec![DroppedFile {
            path: Some(png_path),
            ..Default::default()
        }],
        false,
    );
    window.check_empty();
    let db = Store::open(&new_path).unwrap();
    assert!(
        db.list_conversations(Filter::Inbox, None, 10)
            .unwrap()
            .rows
            .is_empty()
    );

    // New explicit creation with a clean composer cannot apply retained
    // input from the empty pane or the old profile. Deliberately exercise
    // two independent profiles with the same numeric conversation ID.
    let id = window.create(&new_path, "Second workspace fixture");
    assert_eq!(id, old_id);
    window.wait_label("Write a message", Area::Workspace);
    let selected = window.selected().unwrap();
    assert!(selected.draft.is_empty());
    assert!(selected.reply_to.is_none());
    assert!(!timeline::find_open(&window.ctx, id));
    assert!(window.text("Find in chat", Area::Workspace).is_none());
    assert!(window.text(OLD_QUERY, Area::Workspace).is_none());
    assert!(window.text("PNG attachment", Area::Any).is_none());
    assert!(db.page(id as i64, None, 10).unwrap().is_empty());
    window.key(Key::F, Modifiers::COMMAND);
    window.wait_label("Find in chat", Area::Workspace);
    assert!(timeline::find_open(&window.ctx, id));
    assert!(window.text(OLD_QUERY, Area::Workspace).is_none());
    assert_eq!(
        old_store
            .conversation_summary(old_id as i64)
            .unwrap()
            .unread,
        1
    );
}

#[test]
fn original_json_and_seeded_sqlite_previews_stay_separate_from_the_new_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let json_path = dir.path().join("json-test-profile");
    let (local, model) = crate::local_store::LocalSession::open_test_profile(json_path);
    let original = Studio {
        local: Some(local),
        model,
        ..Studio::default()
    };
    let mut original = Window::with_app(original, ThemeChoice::Light);
    original.wait_label("Mira Kapoor", Area::Sidebar);
    assert!(original.text("New chat", Area::Sidebar).is_none());

    let preview_path = dir.path().join("seeded-preview");
    let mut seeded = Window::with_app(
        Studio::open_durable(&preview_path).unwrap(),
        ThemeChoice::Light,
    );
    seeded.wait_label("Mira Kapoor", Area::Sidebar);
    assert!(
        !Store::open(&preview_path)
            .unwrap()
            .list_conversations(Filter::Inbox, None, 10)
            .unwrap()
            .rows
            .is_empty()
    );

    // Do not attempt a live Client or helper launch in this test. Verify
    // these original routes are still explicit and reject extra paths.
    let args = |input: &[&str]| crate::arguments(input.iter().map(OsString::from));
    assert!(matches!(args(&[]), Ok(crate::Run::Local)));
    assert!(matches!(
        args(&["--offline-workspace", "/tmp/offline-studio-test"]),
        Ok(crate::Run::Workspace(_))
    ));
    assert!(matches!(
        args(&["--fenced-client-preview"]),
        Ok(crate::Run::FencedPreview)
    ));
    assert!(matches!(
        args(&["--fenced-client-check"]),
        Ok(crate::Run::FencedCheck)
    ));
    assert!(args(&["--fenced-client-preview", "/tmp/no-reuse"]).is_err());
}

#[test]
fn exact_workspace_chat_menu_renames_a_duplicate_without_losing_draft_quote_or_reading() {
    use wasabi_backend::{
        SendText,
        local_chat_names::{LocalChatRenameOutcome, RenameLocalChat},
        local_chats::CreateLocalChat,
        reading_positions::{ReadingOffset, ReadingPosition},
    };

    const SHARED: &str = "Cedar room";
    const PEER_SAVED: &str = "Competing title";
    const NEW: &str = "Neon grove";
    const SECOND_DRAFT: &str = "Other chat draft";

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("rename-workspace");
    let mut empty = Window::open(&path, ThemeChoice::Light);
    empty.wait_label("No chats yet", Area::Workspace);
    empty.check_empty();
    empty.clean_close();

    let mut db = Store::open(&path).unwrap();
    let original_intent = || CreateLocalChat {
        request_key: [34; 16],
        label: SHARED,
    };
    let original = db.create_local_chat(original_intent()).unwrap();
    let second = db
        .create_local_chat(CreateLocalChat {
            request_key: [35; 16],
            label: SHARED,
        })
        .unwrap();
    let original_id = original.id as u64;
    let second_id = second.id as u64;
    let quote = receive(&mut db, original_id);
    let queued = db
        .enqueue_text(SendText {
            conversation: original.id,
            request_key: "rename-workspace-queued-text",
            text: "A queued row stays put",
            reply_to: Some(quote),
            now_ms: 3,
        })
        .unwrap();
    let saved = db
        .save_draft(db.draft(original.id).unwrap().version, DRAFT, Some(quote))
        .unwrap();
    let other_draft = db
        .save_draft(db.draft(second.id).unwrap().version, SECOND_DRAFT, None)
        .unwrap();
    let before_reading = db.reading_position(original.id).unwrap();
    db.save_reading_position(
        before_reading.version,
        ReadingPosition::Anchor {
            message: queued,
            offset: ReadingOffset::new(-5).unwrap(),
        },
    )
    .unwrap();
    db.save_reading_position(
        db.reading_position(original.id).unwrap().version,
        ReadingPosition::Latest,
    )
    .unwrap();
    let reading = db.reading_position(original.id).unwrap();
    let preferences = db.conversation_preferences(original.id).unwrap();
    let other_preferences = db.conversation_preferences(second.id).unwrap();
    let history = db.page(original.id, None, 8).unwrap();
    let old_title = db.local_chat_name(original.id).unwrap().unwrap();
    let duplicate = format!("{SHARED} · #{original_id}");
    let duplicate_peer = format!("{SHARED} · #{second_id}");

    let mut window = Window::open(&path, ThemeChoice::Light);
    window.wait_label(&duplicate_peer, Area::Sidebar);
    window.click(&duplicate, Area::Sidebar);
    window.wait_label(&duplicate, Area::Workspace);
    window.wait_label("A queued row stays put", Area::Workspace);
    window.wait(|w| {
        w.selected()
            .is_some_and(|chat| chat.draft == DRAFT && chat.reply_to == Some(quote as u64))
    });
    let order: Vec<_> = window.app.model.chats.iter().map(|chat| chat.id).collect();
    let selection = super::selection_generation(&window.ctx);
    window.preferences("Rename local chat…");
    window.wait_label("Save local name", Area::Any);
    window.click(SHARED, Area::Any); // Only the undecorated editable field.
    window.key(Key::A, Modifiers::COMMAND);
    window.type_text("Stale proposed title");
    window.wait_label("Stale proposed title", Area::Any);
    window.key(Key::Enter, Modifiers::NONE);
    assert_eq!(
        db.local_chat_name(original.id).unwrap(),
        Some(old_title.clone())
    );
    assert_eq!(db.page(original.id, None, 8).unwrap(), history);

    // A valid synthetic PNG drop must not seize the foreground modal.
    let png_path = root.path().join("blocked-by-rename.png");
    minimal_png(&png_path);
    window.frame(
        vec![],
        vec![DroppedFile {
            path: Some(png_path),
            ..Default::default()
        }],
        false,
    );
    assert!(
        window
            .app
            .durable
            .as_ref()
            .is_some_and(|store| { store.rename_dialog_open() && !store.image_dialog_open() })
    );

    // Another Store changes the current revision while the real modal holds
    // an older one; explicit Save must ask for an authoritative reread.
    assert!(matches!(
        db.rename_local_chat(RenameLocalChat {
            expected: old_title.version,
            label: PEER_SAVED,
        })
        .unwrap(),
        LocalChatRenameOutcome::Renamed(_)
    ));
    window.click("Save local name", Area::Any);
    window.wait_label(
        "The name changed. Read the saved name before making another edit.",
        Area::Any,
    );
    assert_eq!(
        db.conversation_summary(original.id).unwrap().label,
        PEER_SAVED
    );
    window.click("Read current name", Area::Any);
    window.wait_label("Save local name", Area::Any);
    window.key(Key::Escape, Modifiers::NONE);
    window.wait_label(PEER_SAVED, Area::Workspace);

    // The same title appears in the sidebar and header. Target only
    // the workspace area below the header, where the editor is painted.
    window.preferences("Rename local chat…");
    window.wait_label("Save local name", Area::Any);
    window.click(PEER_SAVED, Area::Editor);
    window.key(Key::A, Modifiers::COMMAND);
    window.type_text(NEW);
    window.wait_label(NEW, Area::Any);
    window.key(Key::Enter, Modifiers::NONE);
    assert_eq!(
        db.conversation_summary(original.id).unwrap().label,
        PEER_SAVED
    );
    window.click("Save local name", Area::Any);
    window.wait_label("Local rename saved.", Area::Any);
    window.click("Done", Area::Any);

    window.wait_label(NEW, Area::Sidebar);
    window.wait_label(NEW, Area::Workspace);
    window.wait_label(SHARED, Area::Sidebar);
    assert!(window.text(&duplicate, Area::Sidebar).is_none());
    assert!(window.text(&duplicate_peer, Area::Sidebar).is_none());
    assert_eq!(window.selected_id(), Some(original_id));
    assert_eq!(super::selection_generation(&window.ctx), selection);
    assert_eq!(
        window
            .app
            .model
            .chats
            .iter()
            .map(|chat| chat.id)
            .collect::<Vec<_>>(),
        order
    );
    let active = window.selected().unwrap();
    assert_eq!(active.initials, "NG");
    assert_eq!(active.draft, DRAFT);
    assert_eq!(active.reply_to, Some(quote as u64));
    window.clean_close();

    let mut cleared = Window::open(&path, ThemeChoice::Dark);
    cleared.click(NEW, Area::Sidebar);
    cleared.wait_label(NEW, Area::Workspace);
    cleared.wait_label(SHARED, Area::Sidebar);
    cleared.wait(|w| {
        w.selected()
            .is_some_and(|chat| chat.draft == DRAFT && chat.reply_to == Some(quote as u64))
    });
    assert_eq!(cleared.selected_id(), Some(original_id));
    assert_eq!(cleared.selected().unwrap().initials, "NG");
    cleared.clean_close();

    let replay = db.create_local_chat(original_intent()).unwrap();
    assert_eq!(replay.id, original.id);
    assert_eq!(replay.label, NEW);
    assert_eq!(db.local_chat_page(None, 9).unwrap().rows.len(), 2);
    assert_eq!(
        db.conversation_preferences(original.id).unwrap(),
        preferences
    );
    assert_eq!(
        db.conversation_preferences(second.id).unwrap(),
        other_preferences
    );
    assert!(
        db.list_conversations(Filter::Archived, None, 9)
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(db.draft(original.id).unwrap(), saved);
    assert_eq!(db.draft(second.id).unwrap(), other_draft);
    assert_eq!(db.page(original.id, None, 8).unwrap(), history);
    assert_eq!(db.reading_position(original.id).unwrap(), reading);
}

#[test]
fn workspace_local_reaction_is_cold_read_exact_and_cannot_uncancel_or_send() {
    use wasabi_backend::{
        SendText,
        local_chats::CreateLocalChat,
        message_reactions::LocalReaction,
        queued_text_cancel::{CancelQueuedText, CancelQueuedTextOutcome},
        reading_positions::ReadingPosition,
    };

    const CHAT: &str = "Reaction fixture";
    const HISTORY: &str = "Canceled history can still be annotated";

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("explicit-local-react");
    let png = root.path().join("should-not-open.png");
    minimal_png(&png);
    let mut empty = Window::open(&path, ThemeChoice::Light);
    empty.wait_label("No chats yet", Area::Workspace);
    empty.check_empty();
    empty.clean_close();

    let mut db = Store::open(&path).unwrap();
    let chat = db
        .create_local_chat(CreateLocalChat {
            request_key: [91_u8; 16],
            label: CHAT,
        })
        .unwrap();
    let quote = receive(&mut db, chat.id as u64);
    let message = db
        .enqueue_text(SendText {
            conversation: chat.id,
            request_key: "reaction-holder",
            text: HISTORY,
            reply_to: Some(quote),
            now_ms: 3,
        })
        .unwrap();
    let preparation = db
        .prepare_queued_text_cancel(chat.id, message)
        .unwrap()
        .unwrap();
    assert_eq!(
        db.cancel_queued_text(CancelQueuedText {
            expected: preparation.version,
            now_ms: 4
        })
        .unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    let saved = db
        .save_draft(db.draft(chat.id).unwrap().version, DRAFT, Some(quote))
        .unwrap();
    db.save_reading_position(
        db.reading_position(chat.id).unwrap().version,
        ReadingPosition::Latest,
    )
    .unwrap();
    let reading = db.reading_position(chat.id).unwrap();
    let history = db.page(chat.id, None, 10).unwrap();
    let prefs = db.conversation_preferences(chat.id).unwrap();
    let initial = db.local_message_reaction(chat.id, message).unwrap();
    assert_eq!(initial.reaction, None);

    let mut app = Window::open(&path, ThemeChoice::Light);
    app.click(CHAT, Area::Sidebar);
    app.wait(|w| {
        w.selected()
            .is_some_and(|chat| chat.draft == DRAFT && chat.reply_to == Some(quote as u64))
    });
    let bubble = app.wait_label(HISTORY, Area::Workspace);
    app.pointer(bubble, PointerButton::Secondary);
    app.wait_label("Local reaction…", Area::Workspace);
    for never in [
        "Forward text…",
        "Edit queued text…",
        "Cancel local delivery…",
    ] {
        assert!(app.text(never, Area::Workspace).is_none());
    }
    app.click("Local reaction…", Area::Workspace);
    app.wait_label("🔥  Fire", Area::Any);
    app.frame(
        vec![],
        vec![DroppedFile {
            path: Some(png),
            ..Default::default()
        }],
        false,
    );
    assert!(
        app.app.durable.as_ref().is_some_and(|durable| {
            durable.local_reaction_open() && !durable.image_dialog_open()
        })
    );
    app.key(Key::F, Modifiers::COMMAND);
    assert!(!timeline::find_open(&app.ctx, chat.id as u64));
    assert_eq!(
        db.local_message_reaction(chat.id, message).unwrap(),
        initial
    );

    // A carried/held Enter has no choice owner. No reaction, message or
    // delivery change follows menu opening or a held key.
    for repeat in [false, true, true] {
        app.frame(
            vec![Event::Key {
                key: Key::Enter,
                physical_key: Some(Key::Enter),
                modifiers: Modifiers::NONE,
                pressed: true,
                repeat,
            }],
            vec![],
            false,
        );
    }
    app.frame(
        vec![Event::Key {
            key: Key::Enter,
            physical_key: Some(Key::Enter),
            modifiers: Modifiers::NONE,
            pressed: false,
            repeat: false,
        }],
        vec![],
        false,
    );
    assert_eq!(
        db.local_message_reaction(chat.id, message).unwrap(),
        initial
    );
    assert_eq!(db.page(chat.id, None, 10).unwrap(), history);

    app.click("🔥  Fire", Area::Any);
    app.wait_label("Local reaction updated.", Area::Any);
    app.click("Done", Area::Any);
    assert_eq!(
        db.local_message_reaction(chat.id, message)
            .unwrap()
            .reaction,
        Some(LocalReaction::Fire)
    );
    app.wait_label("🔥", Area::Workspace);
    app.wait(|w| {
        w.text_where(Area::Workspace, |label| label.contains("Canceled locally"))
            .is_some()
    });
    assert_eq!(db.page(chat.id, None, 10).unwrap(), history);
    assert_eq!(db.draft(chat.id).unwrap(), saved);
    app.clean_close();

    // No in-memory preview cache survives. The first displayed badge is
    // from a newly started ordered worker with the exact stored row scope.
    let mut cold = Window::open(&path, ThemeChoice::Dark);
    cold.click(CHAT, Area::Sidebar);
    cold.wait_label("🔥", Area::Workspace);
    let bubble = cold.wait_label(HISTORY, Area::Workspace);
    cold.pointer(bubble, PointerButton::Secondary);
    cold.wait_label("Local reaction…", Area::Workspace);
    for never in [
        "Forward text…",
        "Edit queued text…",
        "Cancel local delivery…",
    ] {
        assert!(cold.text(never, Area::Workspace).is_none());
    }
    cold.click("Local reaction…", Area::Workspace);
    cold.wait_label("Remove local reaction", Area::Any);
    // Use actual held arrows to reach and remain at the final Remove row.
    // With an eager focus anchor, pinned egui moves again at end_pass.
    for repeat in [false, true, true, true, true, true, true] {
        cold.frame(
            vec![Event::Key {
                key: Key::ArrowDown,
                physical_key: Some(Key::ArrowDown),
                modifiers: Modifiers::NONE,
                pressed: true,
                repeat,
            }],
            vec![],
            false,
        );
    }
    cold.frame(
        vec![Event::Key {
            key: Key::ArrowDown,
            physical_key: Some(Key::ArrowDown),
            modifiers: Modifiers::NONE,
            pressed: false,
            repeat: false,
        }],
        vec![],
        false,
    );
    // Real neutral frame is required before assigning native focus.
    cold.frame(vec![], vec![], false);
    assert!(
        cold.app
            .durable
            .as_ref()
            .is_some_and(|store| store.local_reaction_open())
    );
    assert_eq!(
        db.local_message_reaction(chat.id, message)
            .unwrap()
            .reaction,
        Some(LocalReaction::Fire)
    );
    cold.key(Key::Enter, Modifiers::NONE);
    cold.wait_label("Local reaction updated.", Area::Any);
    cold.click("Done", Area::Any);
    cold.wait(|w| w.text("🔥", Area::Workspace).is_none());
    assert_eq!(
        db.local_message_reaction(chat.id, message)
            .unwrap()
            .reaction,
        None
    );
    assert_eq!(
        db.local_message_reaction(chat.id, quote).unwrap().reaction,
        None
    );
    assert_eq!(cold.selected_id(), Some(chat.id as u64));
    assert!(
        cold.selected()
            .is_some_and(|row| row.draft == DRAFT && row.reply_to == Some(quote as u64))
    );
    cold.clean_close();

    let mut no_badge = Window::open(&path, ThemeChoice::Light);
    no_badge.click(CHAT, Area::Sidebar);
    no_badge.wait_label(HISTORY, Area::Workspace);
    no_badge.wait(|w| {
        w.app.durable.as_ref().is_some_and(|store| {
            store.verified_local_reaction_absent(&w.ctx, &w.app.model, message)
        })
    });
    assert!(no_badge.text("🔥", Area::Workspace).is_none());
    no_badge.wait(|w| {
        w.text_where(Area::Workspace, |label| label.contains("Canceled locally"))
            .is_some()
    });
    no_badge.clean_close();
    assert_eq!(db.page(chat.id, None, 10).unwrap(), history);
    assert_eq!(db.draft(chat.id).unwrap(), saved);
    assert_eq!(db.reading_position(chat.id).unwrap(), reading);
    assert_eq!(db.conversation_preferences(chat.id).unwrap(), prefs);
}

#[test]
fn workspace_exact_pin_review_replaces_and_removes_without_touching_local_history() {
    use wasabi_backend::{
        SendText,
        local_chats::CreateLocalChat,
        queued_text_cancel::{CancelQueuedText, CancelQueuedTextOutcome},
        workspace_message_pins::{PinTarget, SetWorkspacePinOutcome},
    };

    const CHAT: &str = "Pin-review local chat";
    const CANCELED: &str = "Canceled local text can be pinned";
    const MENU: &str = "Pin local message…";
    const CONFIRM: &str = "Confirm pin change";
    const SAVED: &str = "Local pin updated.";
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("explicit-workspace-pin");
    let drop = root.path().join("blocked-by-pin-review.png");
    minimal_png(&drop);
    let mut empty = Window::open(&path, ThemeChoice::Light);
    empty.wait_label("No chats yet", Area::Workspace);
    empty.check_empty();
    empty.clean_close();

    let mut db = Store::open(&path).unwrap();
    let chat = db
        .create_local_chat(CreateLocalChat {
            request_key: [64; 16],
            label: CHAT,
        })
        .unwrap();
    let chat_id = chat.id as u64;
    let quote = receive(&mut db, chat_id);
    let canceled = db
        .enqueue_text(SendText {
            conversation: chat.id,
            request_key: "pin-canceled-fixture",
            text: CANCELED,
            reply_to: Some(quote),
            now_ms: 3,
        })
        .unwrap();
    let prepared = db
        .prepare_queued_text_cancel(chat.id, canceled)
        .unwrap()
        .unwrap();
    assert_eq!(
        db.cancel_queued_text(CancelQueuedText {
            expected: prepared.version,
            now_ms: 4
        })
        .unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    let draft = db
        .save_draft(db.draft(chat.id).unwrap().version, DRAFT, Some(quote))
        .unwrap();
    let reading = db.reading_position(chat.id).unwrap();
    let prefs = db.conversation_preferences(chat.id).unwrap();
    let history = db.page(chat.id, None, 8).unwrap();
    assert_eq!(
        db.workspace_pin(chat.id).unwrap().state.target,
        PinTarget::None
    );

    let mut window = Window::open(&path, ThemeChoice::Light);
    window.click(CHAT, Area::Sidebar);
    window.wait(|w| {
        w.selected()
            .is_some_and(|chat| chat.draft == DRAFT && chat.reply_to == Some(quote as u64))
    });
    let selection = super::selection_generation(&window.ctx);
    let canceled_text = window.wait_label(CANCELED, Area::Workspace);
    window.pointer(canceled_text, PointerButton::Secondary);
    window.wait_label(MENU, Area::Workspace);
    for unavailable in [
        "Forward text…",
        "Edit queued text…",
        "Cancel local delivery…",
    ] {
        assert!(window.text(unavailable, Area::Workspace).is_none());
    }
    window.click(MENU, Area::Workspace);
    window.wait_label(CONFIRM, Area::Any);
    window.key(Key::Enter, Modifiers::NONE);
    assert_eq!(
        db.workspace_pin(chat.id).unwrap().state.target,
        PinTarget::None
    );
    window.frame(
        vec![],
        vec![DroppedFile {
            path: Some(drop),
            ..Default::default()
        }],
        false,
    );
    assert!(window.app.durable.as_ref().is_some_and(|durable| {
        durable.workspace_pin_set_open() && !durable.image_dialog_open()
    }));
    window.key(Key::F, Modifiers::COMMAND);
    assert!(!timeline::find_open(&window.ctx, chat_id));
    window.click(CONFIRM, Area::Any);
    window.wait_label(SAVED, Area::Any);
    window.click("Done", Area::Any);
    window.wait_label("Remove pin", Area::Workspace);
    assert_eq!(
        db.workspace_pin(chat.id).unwrap().state.target,
        PinTarget::Saved(canceled)
    );
    assert!(
        window
            .text_where(Area::Workspace, |label| label.contains("Canceled locally"))
            .is_some()
    );

    // A real menu review now holds the version of the canceled row's pin.
    // Another connection changes it before the separate explicit Confirm.
    let inbox_row = window.wait_label(BODY, Area::Workspace);
    window.pointer(inbox_row, PointerButton::Secondary);
    window.click(MENU, Area::Workspace);
    window.wait_label(
        "Replace the current local pin with this exact message?",
        Area::Any,
    );
    let old = db.workspace_pin(chat.id).unwrap().state.version;
    assert!(matches!(
        db.set_workspace_pin(old, None).unwrap(),
        SetWorkspacePinOutcome::Applied(_)
    ));
    window.click(CONFIRM, Area::Any);
    window.wait_label("Check saved pin", Area::Any);
    window.click("Check saved pin", Area::Any);
    window.wait_label(
        "The current local pin was checked. Start a new review to make any change.",
        Area::Any,
    );
    assert_eq!(
        db.workspace_pin(chat.id).unwrap().state.target,
        PinTarget::None
    );
    window.click("Done", Area::Any);

    // Seed the incumbent again only as a test setup, then exercise a real
    // replacement from the exact incoming row rather than a stale review.
    let empty = db.workspace_pin(chat.id).unwrap().state.version;
    assert!(matches!(
        db.set_workspace_pin(empty, Some(canceled)).unwrap(),
        SetWorkspacePinOutcome::Applied(_)
    ));
    let inbox_row = window.wait_label(BODY, Area::Workspace);
    window.pointer(inbox_row, PointerButton::Secondary);
    window.click(MENU, Area::Workspace);
    window.wait_label(
        "Replace the current local pin with this exact message?",
        Area::Any,
    );
    window.click(CONFIRM, Area::Any);
    window.wait_label(SAVED, Area::Any);
    window.click("Done", Area::Any);
    window.wait_label("Remove pin", Area::Workspace);
    assert_eq!(
        db.workspace_pin(chat.id).unwrap().state.target,
        PinTarget::Saved(quote)
    );
    assert_eq!(window.selected_id(), Some(chat_id));
    assert_eq!(super::selection_generation(&window.ctx), selection);
    window.clean_close();

    let mut cold = Window::open(&path, ThemeChoice::Dark);
    cold.click(CHAT, Area::Sidebar);
    cold.wait_label("Remove pin", Area::Workspace);
    cold.click("Remove pin", Area::Workspace);
    cold.wait_label(
        "Remove this local pin? The message stays in history.",
        Area::Any,
    );
    assert_eq!(
        db.workspace_pin(chat.id).unwrap().state.target,
        PinTarget::Saved(quote)
    );
    cold.click(CONFIRM, Area::Any);
    cold.wait_label(SAVED, Area::Any);
    cold.click("Done", Area::Any);
    cold.wait(|w| w.text("Remove pin", Area::Workspace).is_none());
    assert_eq!(
        db.workspace_pin(chat.id).unwrap().state.target,
        PinTarget::None
    );
    cold.clean_close();

    assert_eq!(db.page(chat.id, None, 8).unwrap(), history);
    assert_eq!(db.draft(chat.id).unwrap(), draft);
    assert_eq!(db.reading_position(chat.id).unwrap(), reading);
    assert_eq!(db.conversation_preferences(chat.id).unwrap(), prefs);
}
