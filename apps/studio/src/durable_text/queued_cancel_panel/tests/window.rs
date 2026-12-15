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
    Delivery, Outcome, SearchText, SendText, Store,
    local_chats::CreateLocalChat,
    reading_positions::{ReadingOffset, ReadingOutcome, ReadingPosition},
};

const CHAT_TITLE: &str = "Workspace cancellation fixture";
const BODY: &str = "anchorcancelproof";
const DRAFT: &str = "Workspace quoted unsent draft";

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
            .find_map(|event| match event {
                Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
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

    fn text(&self, label: &str, exact: bool, bounds: impl Fn(Pos2) -> bool) -> Option<Pos2> {
        fn scan(
            shape: &Shape,
            clip: Rect,
            label: &str,
            exact: bool,
            bounds: &impl Fn(Pos2) -> bool,
        ) -> Option<Pos2> {
            match shape {
                Shape::Text(text)
                    if (exact && text.galley.text() == label)
                        || (!exact && text.galley.text().contains(label)) =>
                {
                    let rect = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    (rect.is_positive() && bounds(rect.center())).then(|| rect.center())
                }
                Shape::Vec(items) => items
                    .iter()
                    .find_map(|item| scan(item, clip, label, exact, bounds)),
                _ => None,
            }
        }
        self.output
            .shapes
            .iter()
            .find_map(|item| scan(&item.shape, item.clip_rect, label, exact, &bounds))
    }

    #[track_caller]
    fn wait(&mut self, label: &str, exact: bool, bounds: impl Fn(Pos2) -> bool) -> Pos2 {
        let until = Instant::now() + Duration::from_secs(4);
        loop {
            self.frame(Vec::new());
            if let Some(pos) = self.text(label, exact, &bounds) {
                return pos;
            }
            assert!(
                Instant::now() < until,
                "cancel Workspace missing visible control {label:?}"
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

    #[track_caller]
    fn click(&mut self, label: &str, bounds: impl Fn(Pos2) -> bool) {
        let pos = self.wait(label, true, bounds);
        self.click_at(pos, PointerButton::Primary);
    }

    fn enter(&mut self) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key {
                key: Key::Enter,
                physical_key: Some(Key::Enter),
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]);
        }
    }

    fn message_menu(&mut self) {
        let p = self.wait(BODY, true, |p| p.x > 800.);
        self.click_at(p, PointerButton::Secondary);
    }
}

#[test]
fn actual_workspace_cancel_handles_uncertain_readback_then_explicit_confirm_and_preserves_history()
{
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("cancel-workspace");
    let blank = Studio::open_workspace(&path).unwrap();
    assert!(blank.model.chats.is_empty());
    drop(blank);
    let mut store = Store::open(&path).unwrap();
    let chat = store
        .create_local_chat(CreateLocalChat {
            request_key: [171; 16],
            label: CHAT_TITLE,
        })
        .unwrap()
        .id;
    let source = |request_key: &'static str, text: &'static str, reply_to| SendText {
        conversation: chat,
        request_key,
        text,
        reply_to,
        now_ms: 1,
    };
    let quote = store
        .enqueue_text(source(
            "cancel-original-quote",
            "Preserve the original quote",
            None,
        ))
        .unwrap();
    let message = store
        .enqueue_text(source("cancel-queued-body", BODY, Some(quote)))
        .unwrap();
    let following = store
        .enqueue_text(source(
            "cancel-following",
            "The next local FIFO fixture",
            None,
        ))
        .unwrap();
    let draft = store
        .save_draft(store.draft(chat).unwrap().version, DRAFT, Some(quote))
        .unwrap();
    let ReadingOutcome::Applied(anchor) = store
        .save_reading_position(
            store.reading_position(chat).unwrap().version,
            ReadingPosition::Anchor {
                message: quote,
                offset: ReadingOffset::new(-6).unwrap(),
            },
        )
        .unwrap()
    else {
        panic!("fixture anchor")
    };
    let ReadingOutcome::Applied(latest) = store
        .save_reading_position(anchor.version, ReadingPosition::Latest)
        .unwrap()
    else {
        panic!("fixture latest")
    };
    let preferences = store.conversation_preferences(chat).unwrap();
    let original = store
        .context_around(chat, message, 0)
        .unwrap()
        .rows
        .pop()
        .unwrap();
    // Declining this one accepted Store job with a synthetic transaction
    // fault exercises the actual missing-success path, not a fake panel.
    let sql = rusqlite::Connection::open(path.join("wasabi-backend.sqlite3")).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER fixture_cancel_fault BEFORE UPDATE OF canceled_local_ms ON outbox
                       BEGIN SELECT RAISE(ABORT,'synthetic cancellation not committed'); END;",
    )
    .unwrap();

    let mut window = Window::open(&path, ThemeChoice::Light);
    window.click(CHAT_TITLE, |p| p.x < 400.);
    assert!(crate::inbox::ordinary_all_route(&window.ctx));
    assert_eq!(window.studio.model.active, chat as u64);
    window.message_menu();
    window.click("Cancel local delivery…", |_| true);
    window.wait("Current local text", true, |_| true);
    window.enter();
    assert_eq!(
        store
            .context_around(chat, message, 0)
            .unwrap()
            .rows
            .as_slice(),
        std::slice::from_ref(&original)
    );
    window.click("Confirm cancellation", |_| true);
    window.wait(
        "Couldn't confirm whether the cancellation was recorded.",
        false,
        |_| true,
    );
    sql.execute_batch("DROP TRIGGER fixture_cancel_fault;")
        .unwrap();
    window.click("Check local cancellation", |_| true);
    window.wait(
        "No cancellation was recorded at the last check.",
        false,
        |_| true,
    );
    window.enter();
    assert_eq!(
        store
            .context_around(chat, message, 0)
            .unwrap()
            .rows
            .as_slice(),
        std::slice::from_ref(&original)
    );
    window.click("Review current text", |_| true);
    window.wait("Current local text", true, |_| true);
    assert_eq!(
        store
            .context_around(chat, message, 0)
            .unwrap()
            .rows
            .as_slice(),
        std::slice::from_ref(&original)
    );
    window.click("Confirm cancellation", |_| true);
    window.wait(
        "Local cancellation recorded. The text stays in history.",
        true,
        |_| true,
    );
    window.click("Done", |_| true);
    window.wait("Canceled locally", false, |p| p.x > 440.);
    assert_eq!(window.studio.model.active, chat as u64);
    assert_eq!(window.studio.model.selected().draft, DRAFT);
    assert_eq!(window.studio.model.selected().reply_to, Some(quote as u64));
    window.message_menu();
    window.wait("Copy text", true, |_| true);
    for label in [
        "Forward text…",
        "Edit queued text…",
        "Cancel local delivery…",
    ] {
        assert!(
            window.text(label, true, |_| true).is_none(),
            "terminal menu offered {label}"
        );
    }
    let canceled = store
        .context_around(chat, message, 0)
        .unwrap()
        .rows
        .pop()
        .unwrap();
    assert_eq!(canceled.delivery, Delivery::CanceledLocally);
    assert_eq!(canceled.body, original.body);
    assert_eq!(canceled.reply_to, Some(quote));
    assert_eq!(canceled.created_ms, original.created_ms);
    assert_eq!(
        store
            .search_messages(SearchText {
                query: BODY,
                conversation: Some(chat),
                before: None,
                limit: 5
            })
            .unwrap()
            .rows
            .as_slice(),
        std::slice::from_ref(&canceled)
    );
    drop(window);
    drop(sql);
    drop(store);

    let mut reopen = Window::open(&path, ThemeChoice::Dark);
    reopen.click(CHAT_TITLE, |p| p.x < 400.);
    reopen.wait("Canceled locally", false, |p| p.x > 440.);
    drop(reopen);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.draft(chat).unwrap(), draft);
    assert_eq!(store.reading_position(chat).unwrap(), latest);
    assert_eq!(store.conversation_preferences(chat).unwrap(), preferences);
    assert_eq!(
        store
            .context_around(chat, message, 0)
            .unwrap()
            .rows
            .as_slice(),
        std::slice::from_ref(&canceled)
    );
    let first = store.claim_next(2, 5).unwrap().unwrap();
    assert_eq!(first.message.id, quote);
    store.finish(first.token, Outcome::Confirmed, 3).unwrap();
    let next = store.claim_next(3, 5).unwrap().unwrap();
    assert_eq!(next.message.id, following);
    assert_eq!(
        store.context_around(chat, message, 0).unwrap().rows,
        [canceled]
    );
}
