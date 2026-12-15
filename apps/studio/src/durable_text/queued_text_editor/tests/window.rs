#![cfg(target_os = "linux")]

use crate::shell::{Studio, ThemeChoice};
use eframe::egui::{
    Context, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, vec2,
};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use wasabi_backend::{
    Delivery, SearchText, SearchVisibility, SendText, Store, VisibleSearchText,
    local_chats::CreateLocalChat,
    reading_positions::{ReadingOffset, ReadingOutcome, ReadingPosition},
};

const CHAT_TITLE: &str = "A real empty workspace chat";
const OTHER_TITLE: &str = "Workspace FTS scope control";
const BEFORE: &str = "breakwaterold";
const AFTER: &str = "seaglassnew";
const DRAFT: &str = "Unsent quoted composer fixture";

struct Window {
    studio: Studio,
    ctx: Context,
    output: FullOutput,
    time: f64,
}

impl Window {
    fn open(path: &Path, theme: ThemeChoice) -> Self {
        let mut studio = Studio::open_workspace(path).unwrap();
        studio.set_theme(theme);
        Self {
            studio,
            ctx: Context::default(),
            output: FullOutput::default(),
            time: 0.,
        }
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.time += 1. / 60.;
        let modifiers = events
            .iter()
            .find_map(|event| {
                if let Event::Key { modifiers, .. } = event {
                    Some(*modifiers)
                } else {
                    None
                }
            })
            .unwrap_or_default();
        self.output = self.ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
                events,
                modifiers,
                time: Some(self.time),
                ..Default::default()
            },
            |ctx| self.studio.show(ctx),
        );
    }

    fn wait(&mut self, expected: &str, exact: bool, bounds: impl Fn(Pos2) -> bool) -> Pos2 {
        fn spot(
            shape: &Shape,
            clip: Rect,
            expected: &str,
            exact: bool,
            bounds: &impl Fn(Pos2) -> bool,
        ) -> Option<Pos2> {
            match shape {
                Shape::Text(text)
                    if (exact && text.galley.text() == expected)
                        || (!exact && text.galley.text().contains(expected)) =>
                {
                    let rect = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    (rect.is_positive() && bounds(rect.center())).then(|| rect.center())
                }
                Shape::Vec(shapes) => shapes
                    .iter()
                    .find_map(|shape| spot(shape, clip, expected, exact, bounds)),
                _ => None,
            }
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            self.frame(Vec::new());
            if let Some(point) = self
                .output
                .shapes
                .iter()
                .find_map(|shape| spot(&shape.shape, shape.clip_rect, expected, exact, &bounds))
            {
                return point;
            }
            assert!(
                Instant::now() < deadline,
                "missing actual Studio control {expected:?}"
            );
            thread::sleep(Duration::from_millis(4));
        }
    }

    fn click_at(&mut self, pos: Pos2, button: PointerButton) {
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
    }

    fn click(&mut self, label: &str, bounds: impl Fn(Pos2) -> bool) {
        let pos = self.wait(label, true, bounds);
        self.click_at(pos, PointerButton::Primary);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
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
}

fn text_ids(store: &Store, query: &str, chat: Option<i64>) -> Vec<i64> {
    store
        .search_messages(SearchText {
            query,
            conversation: chat,
            before: None,
            limit: 8,
        })
        .unwrap()
        .rows
        .into_iter()
        .map(|row| row.id)
        .collect()
}

#[test]
fn real_workspace_queued_edit_menu_preserves_draft_reading_and_exact_search_through_reopen() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("studio-edit");
    let blank_workspace = Studio::open_workspace(&path).unwrap();
    assert!(blank_workspace.model.chats.is_empty());
    assert!(blank_workspace.model.active_id().is_none());
    drop(blank_workspace);

    let mut store = Store::open(&path).unwrap();
    let chat = store
        .create_local_chat(CreateLocalChat {
            request_key: [81; 16],
            label: CHAT_TITLE,
        })
        .unwrap()
        .id;
    let other = store
        .create_local_chat(CreateLocalChat {
            request_key: [82; 16],
            label: OTHER_TITLE,
        })
        .unwrap()
        .id;
    assert_ne!(chat, other);
    let quote = store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: "edit-fixture-quote",
            text: "A retained original quote",
            reply_to: None,
            now_ms: 8,
        })
        .unwrap();
    let message = store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: "edit-fixture-original",
            text: BEFORE,
            reply_to: Some(quote),
            now_ms: 9,
        })
        .unwrap();
    let draft = store
        .save_draft(store.draft(chat).unwrap().version, DRAFT, Some(quote))
        .unwrap();
    let ReadingOutcome::Applied(history) = store
        .save_reading_position(
            store.reading_position(chat).unwrap().version,
            ReadingPosition::Anchor {
                message: quote,
                offset: ReadingOffset::new(-6).unwrap(),
            },
        )
        .unwrap()
    else {
        panic!("fixture anchor write")
    };
    let ReadingOutcome::Applied(latest) = store
        .save_reading_position(history.version, ReadingPosition::Latest)
        .unwrap()
    else {
        panic!("fixture latest write")
    };
    let read_preferences = store.conversation_preferences(chat).unwrap();
    assert_eq!(text_ids(&store, BEFORE, Some(chat)), [message]);
    assert!(text_ids(&store, AFTER, None).is_empty());

    let mut window = Window::open(&path, ThemeChoice::Light);
    window.click(CHAT_TITLE, |p| p.x < 400.);
    assert!(crate::inbox::ordinary_all_route(&window.ctx));
    assert_eq!(window.studio.model.active, chat as u64);
    let row = window.wait(BEFORE, true, |p| p.x > 800.);
    window.click_at(row, PointerButton::Secondary);
    window.click("Edit queued text…", |_| true);
    window.wait("Current queued text", true, |_| true);
    window.key(Key::Enter, Modifiers::NONE);
    assert_eq!(
        store.context_around(chat, message, 0).unwrap().rows[0].body,
        BEFORE
    );
    window.click("Edit text", |_| true);
    window.wait("Save local edit", true, |_| true);
    let edit_field = window.wait(BEFORE, true, |p| p.x > 400. && p.x < 800.);
    window.click_at(edit_field, PointerButton::Primary);
    window.key(Key::A, Modifiers::COMMAND);
    window.frame(vec![Event::Paste(AFTER.into())]);
    window.key(Key::Enter, Modifiers::NONE);
    window.key(Key::Enter, Modifiers::COMMAND);
    let before = store.context_around(chat, message, 0).unwrap();
    assert_eq!(before.rows[0].body, BEFORE);
    assert!(!before.rows[0].edited_locally);
    assert_eq!(store.draft(chat).unwrap(), draft);
    assert_eq!(store.page(chat, None, 10).unwrap().len(), 2);

    // Enter above can type into the isolated field but is never Save. Use
    // an exact replacement and require a separate fresh pointer activation.
    window.key(Key::A, Modifiers::COMMAND);
    window.frame(vec![Event::Paste(AFTER.into())]);
    window.click("Save local edit", |_| true);
    window.wait("Edited locally.", true, |_| true);
    assert_eq!(window.studio.model.active, chat as u64);
    window.click("Done", |_| true);
    window.wait("Edited locally ·", false, |p| p.x > 440.);
    assert_eq!(window.studio.model.selected().draft, DRAFT);
    assert_eq!(window.studio.model.selected().reply_to, Some(quote as u64));
    let row = store
        .context_around(chat, message, 0)
        .unwrap()
        .rows
        .pop()
        .unwrap();
    assert_eq!(row.body, AFTER);
    assert_eq!(row.reply_to, Some(quote));
    assert_eq!(row.delivery, Delivery::Queued);
    assert!(row.edited_locally);
    assert!(text_ids(&store, BEFORE, Some(chat)).is_empty());
    assert_eq!(text_ids(&store, AFTER, Some(chat)), [message]);
    assert!(text_ids(&store, AFTER, Some(other)).is_empty());
    let current_match = store
        .search_visible_messages(VisibleSearchText {
            query: AFTER,
            visibility: SearchVisibility::Inbox,
            conversation: Some(chat),
            before: None,
            limit: 8,
        })
        .unwrap();
    assert_eq!(current_match.rows.as_slice(), std::slice::from_ref(&row));
    drop(window);
    drop(store);

    let mut reopened = Window::open(&path, ThemeChoice::Dark);
    reopened.click(CHAT_TITLE, |p| p.x < 400.);
    reopened.wait("Edited locally ·", false, |p| p.x > 440.);
    let store = Store::open(&path).unwrap();
    assert_eq!(reopened.studio.model.active, chat as u64);
    assert_eq!(store.context_around(chat, message, 0).unwrap().rows, [row]);
    assert!(text_ids(&store, BEFORE, Some(chat)).is_empty());
    assert_eq!(text_ids(&store, AFTER, Some(chat)), [message]);
    assert!(text_ids(&store, AFTER, Some(other)).is_empty());
    assert_eq!(store.draft(chat).unwrap(), draft);
    assert_eq!(store.reading_position(chat).unwrap(), latest);
    assert_eq!(
        store.conversation_preferences(chat).unwrap(),
        read_preferences
    );
}
