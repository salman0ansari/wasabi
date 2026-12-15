use super::*;
use crate::{shell::Studio, timeline::visible_timeline_message};
use eframe::egui::{
    self, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput, Rect,
    ViewportEvent, ViewportId, pos2, vec2,
};
use std::{path::Path, thread};
use wasabi_backend::{SendText, Store};

const WIN: f32 = 1280.0;
const FIRST: i64 = 1;

fn seed(path: &Path, count: usize) {
    DurableText::open(path).unwrap().0.close().unwrap();
    let mut store = Store::open(path).unwrap();
    for index in 0..count {
        let caption = if index == 3 {
            "Distinct offline search beacon"
        } else if index == count - 40 {
            "In chat find landmark"
        } else {
            "An ordinary reading position fixture message"
        };
        store
            .enqueue_text(SendText {
                conversation: FIRST,
                request_key: &format!("reading-fixture-{index}"),
                text: caption,
                reply_to: None,
                now_ms: 10_000 + index as i64 * 1000,
            })
            .unwrap();
    }
}

struct Window {
    app: Studio,
    ctx: Context,
    at: f64,
    out: egui::FullOutput,
}
impl Window {
    fn open(path: &Path) -> Self {
        let mut window = Self {
            app: Studio::open_durable(path).unwrap(),
            ctx: Context::default(),
            at: 0.0,
            out: egui::FullOutput::default(),
        };
        for _ in 0..3 {
            window.frame(vec![], false);
        }
        window
    }

    fn frame(&mut self, events: Vec<Event>, close: bool) {
        self.at += 1.0 / 60.0;
        let modifiers = events
            .iter()
            .find_map(|event| match event {
                Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIN, 800.0))),
            time: Some(self.at),
            modifiers,
            events,
            ..Default::default()
        };
        if close {
            raw.viewports
                .get_mut(&ViewportId::ROOT)
                .unwrap()
                .events
                .push(ViewportEvent::Close);
        }
        self.out = self.ctx.run(raw, |ctx| self.app.show(ctx));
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
                false,
            );
        }
    }

    fn wheel(&mut self, at: Pos2, points: f32) {
        self.frame(
            vec![
                Event::PointerMoved(at),
                Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    delta: vec2(0.0, points),
                    modifiers: Modifiers::NONE,
                },
            ],
            false,
        );
    }

    fn position(&self, label: &str) -> Option<Pos2> {
        fn at(shape: &egui::Shape, clip: Rect, label: &str) -> Option<Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.text().contains(label) => {
                    let visible = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    visible.is_positive().then_some(visible.center())
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| at(shape, clip, label)),
                _ => None,
            }
        }
        self.out
            .shapes
            .iter()
            .find_map(|item| at(&item.shape, item.clip_rect, label))
    }

    fn click(&mut self, label: &str) {
        self.wait(|window| window.position(label).is_some());
        let p = self.position(label).unwrap();
        self.frame(vec![Event::PointerMoved(p)], false);
        for pressed in [true, false] {
            self.frame(
                vec![Event::PointerButton {
                    pos: p,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
                false,
            );
        }
    }

    #[track_caller]
    fn wait(&mut self, mut until: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.frame(vec![], false);
            if until(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "did not reach expected reading state"
            );
            thread::sleep(Duration::from_millis(6));
        }
    }

    fn settle(&mut self, duration: Duration) {
        let until = Instant::now() + duration;
        while Instant::now() < until {
            self.frame(vec![], false);
            thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn visible_sample_needs_finite_offset_and_the_true_timeline_tip() {
    assert_eq!(
        visible_checkpoint(Some((2, -17.7)), Some(5), Some(6), 0.0),
        Some(ReadingPosition::Anchor {
            message: 2,
            offset: ReadingOffset::new(-18).unwrap()
        }),
    );
    assert_eq!(
        visible_checkpoint(None, Some(6), Some(6), 71.0),
        Some(ReadingPosition::Latest)
    );
    assert_eq!(
        visible_checkpoint(Some((2, -4096.5)), Some(5), Some(6), 0.0),
        None
    );
    assert_eq!(
        visible_checkpoint(Some((2, f32::NAN)), Some(5), Some(6), 0.0),
        None
    );
    assert_eq!(
        visible_checkpoint(Some((2, 3.0)), Some(5), Some(6), f32::INFINITY),
        None
    );
}

#[test]
fn real_earlier_scroll_reopens_exact_anchor_past_cache_then_returns_to_latest() {
    let fs = tempfile::tempdir().unwrap();
    let path = fs.path().join("profile");
    seed(&path, 215);
    let db = Store::open(&path).unwrap();
    let mut window = Window::open(&path);
    assert_eq!(window.app.model.active, FIRST as u64);
    let first_cached = window.app.model.selected().messages[0].id;
    let newest = window.app.model.selected().messages.last().unwrap().id;

    window.click("Load earlier messages");
    window.wait(|window| window.position("Earlier history").is_some());
    window.click("Load earlier messages");
    window.settle(Duration::from_millis(60));
    window.wheel(pos2(790.0, 285.0), 5400.0);
    window.wait(|_| {
        matches!(
            db.reading_position(FIRST).unwrap().position,
            ReadingPosition::Anchor { message, .. } if (message as u64) < first_cached
        )
    });
    let saved = db.reading_position(FIRST).unwrap();
    let ReadingPosition::Anchor { message, offset } = saved.position else {
        panic!("no saved anchor")
    };
    let matches_anchor = |window: &Window| {
        visible_timeline_message(&window.ctx, FIRST as u64).is_some_and(|(id, top)| {
            id == message as u64 && (top - f32::from(offset.points())).abs() <= 1.5
        })
    };
    window.wait(matches_anchor);
    assert_eq!(
        window.app.model.selected().messages.last().unwrap().id,
        newest
    );

    window.key(Key::Tab, Modifiers::CTRL);
    assert_ne!(window.app.model.active, FIRST as u64);
    let other = window.app.model.active;
    assert_eq!(
        db.reading_position(other as i64)
            .unwrap()
            .version
            .revision(),
        0
    );
    window.key(Key::Tab, Modifiers::CTRL | Modifiers::SHIFT);
    assert_eq!(window.app.model.active, FIRST as u64);
    window.wait(matches_anchor);

    drop(window);
    let mut reopened = Window::open(&path);
    reopened.wait(matches_anchor);
    assert_eq!(reopened.app.model.selected().messages[0].id, first_cached);
    assert!(reopened.position("Earlier history").is_some());
    reopened.click("Return to latest");
    reopened.wait(|_| db.reading_position(FIRST).unwrap().position == ReadingPosition::Latest);
    assert_eq!(
        reopened.app.model.selected().messages.last().unwrap().id,
        newest
    );
    assert!(db.reading_position(FIRST).unwrap().version.revision() > saved.version.revision());
}

#[test]
fn programmatic_global_and_in_chat_search_do_not_write_even_on_window_close() {
    let fs = tempfile::tempdir().unwrap();
    let path = fs.path().join("profile");
    seed(&path, 155);
    let db = Store::open(&path).unwrap();
    let mut window = Window::open(&path);
    window.key(Key::F, Modifiers::COMMAND);
    window.frame(vec![Event::Text("In chat find landmark".into())], false);
    window.wait(|window| window.position("In chat find landmark").is_some());
    window.key(Key::Enter, Modifiers::NONE);
    window.key(Key::Escape, Modifiers::NONE);
    window.settle(SETTLE + Duration::from_millis(30));
    assert_eq!(db.reading_position(FIRST).unwrap().version.revision(), 0);

    window.key(Key::K, Modifiers::COMMAND);
    window.frame(
        vec![Event::Text("Distinct offline search beacon".into())],
        false,
    );
    window.wait(|window| window.position("Messages · 1").is_some());
    window.key(Key::ArrowDown, Modifiers::NONE);
    window.key(Key::Enter, Modifiers::NONE);
    window.wait(|window| window.position("Message context").is_some());
    window.wheel(pos2(800.0, 255.0), 320.0);
    window.settle(SETTLE + Duration::from_millis(30));
    window.frame(vec![], true);
    assert_eq!(db.reading_position(FIRST).unwrap().version.revision(), 0);
}

#[test]
fn ordinary_os_close_flushes_only_the_observed_dirty_position() {
    let fs = tempfile::tempdir().unwrap();
    let path = fs.path().join("profile");
    seed(&path, 80);
    let db = Store::open(&path).unwrap();
    let mut window = Window::open(&path);
    window.settle(Duration::from_millis(50));
    window.wheel(pos2(780.0, 275.0), 760.0);
    assert_eq!(db.reading_position(FIRST).unwrap().version.revision(), 0);
    window.frame(vec![], true);
    assert!(
        window.out.viewport_output[&ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::CancelClose)
    );
    window.wait(|_| {
        matches!(
            db.reading_position(FIRST).unwrap().position,
            ReadingPosition::Anchor { .. }
        )
    });
    assert_eq!(db.reading_position(FIRST).unwrap().version.revision(), 1);
}

#[test]
fn stale_worker_outcome_never_replays_a_queued_viewport() {
    let fs = tempfile::tempdir().unwrap();
    let path = fs.path().join("profile");
    seed(&path, 80);
    let mut db = Store::open(&path).unwrap();
    let start = db.reading_position(FIRST).unwrap();
    let first = ReadingPosition::Anchor {
        message: 4,
        offset: ReadingOffset::new(-7).unwrap(),
    };
    let extra = ReadingPosition::Anchor {
        message: 7,
        offset: ReadingOffset::new(-8).unwrap(),
    };
    let external = ReadingPosition::Anchor {
        message: 12,
        offset: ReadingOffset::new(-10).unwrap(),
    };
    let applied = db.save_reading_position(start.version, external).unwrap();
    let ReadingOutcome::Applied(external) = applied else {
        panic!("fixture CAS")
    };
    let app = LocalApplication::start(path.clone()).unwrap();
    let now = Instant::now();
    let mut entry = Entry {
        saved: Some(start),
        ..Entry::default()
    };
    entry.request(first, now);
    assert!(entry.tick(&app, FIRST as u64, now, true));
    entry.request(extra, now);
    let deadline = Instant::now() + Duration::from_secs(3);
    while entry.tick(&app, FIRST as u64, Instant::now(), true) {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(entry.saved, Some(external));
    assert_eq!(db.reading_position(FIRST).unwrap(), external);
}

#[test]
fn only_definitively_full_queue_defers_latest_position_and_has_a_deadline() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    seed(&path, 80);
    let db = Store::open(&path).unwrap();
    let saved = db.reading_position(FIRST).unwrap();
    let app = LocalApplication::start(path.clone()).unwrap();
    let lock = rusqlite::Connection::open(path.join("wasabi-backend.sqlite3")).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let blocker = app.track_conversation(FIRST, "Mira Kapoor").unwrap();
    thread::sleep(Duration::from_millis(40));
    let mut filler = Vec::new();
    loop {
        match app.page(FIRST, None, 1) {
            Ok(ticket) => filler.push(ticket),
            Err(Error::QueueFull) => break,
            Err(error) => panic!("unexpected fixture worker failure: {error}"),
        }
        assert!(filler.len() <= 16);
    }

    let now = Instant::now();
    let older = ReadingPosition::Anchor {
        message: 4,
        offset: ReadingOffset::new(-7).unwrap(),
    };
    let latest = ReadingPosition::Anchor {
        message: 7,
        offset: ReadingOffset::new(-8).unwrap(),
    };
    let mut entry = Entry {
        saved: Some(saved),
        ..Entry::default()
    };
    entry.request(older, now);
    assert!(entry.tick(&app, FIRST as u64, now, true));
    assert!(entry.saving.is_none());
    assert_eq!(entry.wanted.unwrap().position, older);
    assert_eq!(entry.wanted.unwrap().retry, Some(now + RETRY_DELAY));
    entry.request(latest, now);
    assert!(entry.tick(&app, FIRST as u64, now, true));
    assert!(entry.saving.is_none());

    let mut expired = Entry {
        saved: Some(saved),
        ..Entry::default()
    };
    expired.request(older, now);
    assert!(expired.tick(&app, FIRST as u64, now, true));
    assert!(!expired.tick(&app, FIRST as u64, now + SETTLE + WRITE_LIMIT, true));
    assert_eq!(expired.warning, Some(NOT_SAVED));
    assert_eq!(db.reading_position(FIRST).unwrap(), saved);

    lock.execute_batch("ROLLBACK").unwrap();
    blocker.wait().unwrap();
    for ticket in filler {
        ticket.wait().unwrap();
    }
    assert!(entry.tick(&app, FIRST as u64, now + RETRY_DELAY, true));
    let until = Instant::now() + Duration::from_secs(3);
    while entry.tick(&app, FIRST as u64, Instant::now(), true) {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(db.reading_position(FIRST).unwrap().position, latest);
    assert_eq!(db.reading_position(FIRST).unwrap().version.revision(), 1);
}

#[test]
fn a_deleted_checkpoint_reopens_latest_without_substituting_a_nearby_old_row() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    seed(&path, 150);
    let mut db = Store::open(&path).unwrap();
    let old = db.reading_position(FIRST).unwrap();
    let ReadingOutcome::Applied(saved) = db
        .save_reading_position(
            old.version,
            ReadingPosition::Anchor {
                message: 4,
                offset: ReadingOffset::new(-19).unwrap(),
            },
        )
        .unwrap()
    else {
        panic!("expected a fixture anchor");
    };
    let sqlite = rusqlite::Connection::open(path.join("wasabi-backend.sqlite3")).unwrap();
    sqlite
        .execute("DELETE FROM outbox WHERE message_id=4", [])
        .unwrap();
    sqlite
        .execute("DELETE FROM messages WHERE id=4", [])
        .unwrap();
    let mut window = Window::open(&path);
    window.wait(|window| {
        visible_timeline_message(&window.ctx, FIRST as u64)
            .is_some_and(|(message, _)| message > 100)
    });
    assert!(window.position("Earlier history").is_none());
    let effective = db.reading_position(FIRST).unwrap();
    assert_eq!(effective.version, saved.version);
    assert_eq!(effective.position, ReadingPosition::Latest);
}

#[test]
fn reused_egui_context_cannot_restore_the_previous_profiles_anchor_or_history_window() {
    let fs = tempfile::tempdir().unwrap();
    let one = fs.path().join("one");
    let two = fs.path().join("two");
    seed(&one, 155);
    seed(&two, 155);
    let mut first_db = Store::open(&one).unwrap();
    let checkpoint = first_db.reading_position(FIRST).unwrap();
    let stored = first_db
        .save_reading_position(
            checkpoint.version,
            ReadingPosition::Anchor {
                message: 18,
                offset: ReadingOffset::new(-11).unwrap(),
            },
        )
        .unwrap();
    assert!(matches!(stored, ReadingOutcome::Applied(_)));
    let mut first = Window::open(&one);
    first.wait(|window| {
        visible_timeline_message(&window.ctx, FIRST as u64)
            .is_some_and(|(message, _)| message == 18)
    });
    assert!(first.position("Earlier history").is_some());

    let mut second = Window {
        app: Studio::open_durable(&two).unwrap(),
        ctx: first.ctx.clone(),
        at: first.at,
        out: egui::FullOutput::default(),
    };
    drop(first);
    second.wait(|window| {
        visible_timeline_message(&window.ctx, FIRST as u64)
            .is_some_and(|(message, _)| message > 110)
    });
    assert!(second.position("Earlier history").is_none());
    let other = Store::open(&two).unwrap().reading_position(FIRST).unwrap();
    assert_eq!(other.position, ReadingPosition::Latest);
    assert_eq!(other.version.revision(), 0);
}
