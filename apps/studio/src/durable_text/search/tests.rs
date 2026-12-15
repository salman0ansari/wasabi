use super::*;
use crate::shell::Studio;
use eframe::egui::{
    self, Context, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2,
};
use std::{path::Path, thread};
use wasabi_backend::{InboundReceipt, InboundText, SendText, Store};

const CHAT: u64 = 2;
const ANCHOR: &str = "Café beacon first and historic";
const TAIL: &str = "New tail committed while reading";

fn add(store: &mut Store, chat: u64, key: &str, body: &str) -> u64 {
    store
        .enqueue_text(SendText {
            conversation: chat as i64,
            request_key: key,
            text: body,
            reply_to: None,
            now_ms: 9,
        })
        .unwrap() as u64
}

fn initialize(path: &Path) {
    DurableText::open(path).unwrap().0.close().unwrap();
}

fn seed(path: &Path) -> u64 {
    initialize(path);
    let mut db = Store::open(path).unwrap();
    let prev = add(&mut db, CHAT, "old", "Reference to an earlier note");
    let InboundReceipt::Applied(anchor) = db
        .ingest_text(InboundText {
            stream_key: "sample",
            event_key: "historical",
            sequence: 1,
            conversation: CHAT as i64,
            text: ANCHOR,
            reply_to: Some(prev as i64),
            created_ms: 1,
        })
        .unwrap()
    else {
        panic!("expected an inbound anchor")
    };
    for i in 0..112 {
        add(
            &mut db,
            CHAT,
            &format!("fill-{i}"),
            "A more recent ordinary message",
        );
    }
    add(&mut db, 1, "other", "Café beacon other conversation");
    anchor as u64
}

fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn frame(app: &mut Studio, ctx: &Context, width: f32, events: Vec<Event>) -> egui::FullOutput {
    let modifiers = events
        .iter()
        .find_map(|e| match e {
            Event::Key { modifiers, .. } => Some(*modifiers),
            _ => None,
        })
        .unwrap_or_default();
    ctx.run(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 640.))),
            modifiers,
            events,
            ..Default::default()
        },
        |ctx| app.show(ctx),
    )
}

fn press(app: &mut Studio, ctx: &Context, width: f32, key_code: Key, mods: Modifiers) {
    frame(app, ctx, width, vec![key(key_code, mods)]);
}

fn click(app: &mut Studio, ctx: &Context, width: f32, pos: Pos2) {
    frame(app, ctx, width, vec![Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        frame(
            app,
            ctx,
            width,
            vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }],
        );
    }
}

fn text_at(out: &egui::FullOutput, needle: &str, min_x: f32) -> Option<Pos2> {
    fn find(shape: &egui::Shape, clip: Rect, needle: &str, min_x: f32) -> Option<Pos2> {
        match shape {
            egui::Shape::Text(text)
                if text.galley.text().contains(needle) && text.pos.x >= min_x =>
            {
                let visible = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                visible.is_positive().then_some(visible.center())
            }
            egui::Shape::Vec(shapes) => shapes
                .iter()
                .find_map(|shape| find(shape, clip, needle, min_x)),
            _ => None,
        }
    }
    out.shapes
        .iter()
        .find_map(|s| find(&s.shape, s.clip_rect, needle, min_x))
}

fn wait_text(
    app: &mut Studio,
    ctx: &Context,
    width: f32,
    needle: &str,
    min_x: f32,
) -> egui::FullOutput {
    let until = Instant::now() + Duration::from_secs(4);
    loop {
        let out = frame(app, ctx, width, vec![]);
        if text_at(&out, needle, min_x).is_some() {
            return out;
        }
        assert!(Instant::now() < until, "expected visible text {needle}");
        thread::sleep(Duration::from_millis(6));
    }
}

#[test]
fn split_keyboard_opens_old_exact_context_then_reloads_latest_after_append() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    let id = seed(&path);
    let mut studio = Studio::open_durable(&path).unwrap();
    let ctx = Context::default();
    let w = 1160.;
    studio
        .model
        .chats
        .iter_mut()
        .find(|chat| chat.id == CHAT)
        .unwrap()
        .draft = "Keep this draft".into();
    frame(&mut studio, &ctx, w, vec![]);
    press(&mut studio, &ctx, w, Key::K, Modifiers::COMMAND);
    let pending = frame(
        &mut studio,
        &ctx,
        w,
        vec![Event::Text("CAFE beacon".into())],
    );
    assert!(text_at(&pending, "Searching saved messages", 0.).is_some());
    wait_text(&mut studio, &ctx, w, "Messages · 2", 0.);
    assert!(
        !studio
            .model
            .chats
            .iter()
            .find(|c| c.id == CHAT)
            .unwrap()
            .messages
            .iter()
            .any(|m| m.id == id)
    );
    for _ in 0..2 {
        press(&mut studio, &ctx, w, Key::ArrowDown, Modifiers::NONE);
    }
    press(&mut studio, &ctx, w, Key::Enter, Modifiers::NONE);
    let view = wait_text(&mut studio, &ctx, w, ANCHOR, 350.);
    assert!(text_at(&view, "Message context", 350.).is_some());
    assert_eq!(studio.model.active, CHAT);
    assert_eq!(studio.model.selected().draft, "Keep this draft");
    assert!(!studio.model.selected().messages.iter().any(|m| m.id == id));
    let mut db = Store::open(&path).unwrap();
    let latest = add(&mut db, CHAT, "fresh", TAIL);
    click(
        &mut studio,
        &ctx,
        w,
        text_at(&view, "Return to latest", 350.).unwrap(),
    );
    let view = wait_text(&mut studio, &ctx, w, TAIL, 350.);
    assert!(text_at(&view, "Message context", 350.).is_none());
    assert!(text_at(&view, ANCHOR, 350.).is_none());
    assert_eq!(studio.model.selected().messages.last().unwrap().id, latest);
    assert_eq!(studio.model.selected().draft, "Keep this draft");
}

#[test]
fn compact_pointer_opens_stored_result_and_escape_drops_results() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    seed(&path);
    let ctx = Context::default();
    let w = 360.;
    let mut studio = Studio::open_durable(&path).unwrap();
    studio.model.dark = true;
    frame(&mut studio, &ctx, w, vec![]);
    press(&mut studio, &ctx, w, Key::K, Modifiers::COMMAND);
    frame(
        &mut studio,
        &ctx,
        w,
        vec![Event::Text("CAFE beacon".into())],
    );
    let view = wait_text(&mut studio, &ctx, w, "Café beacon first", 0.);
    click(
        &mut studio,
        &ctx,
        w,
        text_at(&view, "Café beacon first", 0.).unwrap(),
    );
    let opened = wait_text(&mut studio, &ctx, w, "Return to latest", 0.);
    assert!(text_at(&opened, "Message context", 0.).is_some());
    assert_eq!(studio.model.active, CHAT);
    wait_text(&mut studio, &ctx, w, ANCHOR, 0.);
    press(&mut studio, &ctx, w, Key::K, Modifiers::COMMAND);
    press(&mut studio, &ctx, w, Key::Escape, Modifiers::NONE);
    assert_eq!(studio.model.query, "");
    press(&mut studio, &ctx, w, Key::K, Modifiers::COMMAND);
    frame(
        &mut studio,
        &ctx,
        w,
        vec![Event::Text("no-fixture-found".into())],
    );
    let empty = wait_text(&mut studio, &ctx, w, "No matching chats or messages", 0.);
    assert!(text_at(&empty, "Messages · 2", 0.).is_none());
}

fn settle(session: &mut DurableText, query: &str, scope: &[u64]) {
    let until = Instant::now() + Duration::from_secs(4);
    loop {
        let now = Instant::now();
        session.update_search(query, false, scope.to_vec(), now + DEBOUNCE);
        if !session.search_waiting() {
            break;
        }
        assert!(now < until);
        thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(session.search_error(), None);
}

#[test]
fn filtered_pages_merge_scoped_streams_and_reset_older_cursor_on_filter_change() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    initialize(&path);
    let mut db = Store::open(&path).unwrap();
    let mut expected = Vec::new();
    let mut newest_for_group = 0;
    for i in 0..27 {
        expected.push(add(&mut db, 1, &format!("a{i}"), "Matched older fixture"));
        newest_for_group = add(&mut db, CHAT, &format!("b{i}"), "Matched older fixture");
        expected.push(newest_for_group);
    }
    add(&mut db, 3, "excluded", "Matched older fixture");
    drop(db);
    let (mut session, _) = DurableText::open(&path).unwrap();
    settle(&mut session, "matched", &[1, CHAT]);
    for n in [20, 40] {
        assert_eq!(session.search_rows().len(), n);
        assert!(session.search_more());
        session.continue_search();
        settle(&mut session, "matched", &[1, CHAT]);
    }
    expected.reverse();
    assert_eq!(
        session
            .search_rows()
            .iter()
            .map(|hit| hit.message.id)
            .collect::<Vec<_>>(),
        expected
    );
    assert!(!session.search_more());
    settle(&mut session, "matched", &[CHAT]);
    assert_eq!(session.search_rows().len(), 20);
    assert_eq!(session.search_rows()[0].message.id, newest_for_group);
    assert!(session.search_rows().iter().all(|hit| hit.chat == CHAT));
}

fn block(path: &Path, session: &DurableText) -> (rusqlite::Connection, Ticket<i64>) {
    let lock = rusqlite::Connection::open(path.join(super::super::DATABASE_FILES[0])).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let blocker = session
        .app
        .stage_text(SendText {
            conversation: 1,
            request_key: "blocked",
            text: "Other control row",
            reply_to: None,
            now_ms: 20,
        })
        .unwrap();
    (lock, blocker)
}

#[test]
fn stale_search_and_context_tickets_cannot_replace_new_choices() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    initialize(&path);
    let mut db = Store::open(&path).unwrap();
    let old = add(&mut db, 1, "old", "abandoned token");
    let correct = add(&mut db, 1, "correct", "correct token");
    drop(db);
    let (mut session, mut model) = DurableText::open(&path).unwrap();
    let (lock, blocker) = block(&path, &session);
    let now = Instant::now();
    session.update_search("abandoned", false, vec![1], now);
    session.update_search("abandoned", false, vec![1], now + DEBOUNCE);
    assert!(session.search_waiting());
    session.open_search_hit(1, old);
    assert!(session.poll_history_view(&mut model));
    session.update_search("correct", false, vec![1], now + DEBOUNCE);
    session.cancel_pending_open();
    assert!(session.search_rows().is_empty());
    assert!(!session.poll_history_view(&mut model));
    session.open_search_hit(1, correct);
    lock.execute_batch("ROLLBACK").unwrap();
    blocker.wait().unwrap();
    settle(&mut session, "correct", &[1]);
    let until = Instant::now() + Duration::from_secs(4);
    while session.poll_history_view(&mut model) {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(model.jump_to, Some(correct));
    assert_eq!(session.context_chat(1).unwrap().1, correct);
    assert_eq!(session.search_rows().len(), 1);
    assert_eq!(session.search_rows()[0].message.id, correct);
}

#[test]
fn a_full_worker_is_visible_and_retry_reissues_the_same_current_query() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    initialize(&path);
    let mut db = Store::open(&path).unwrap();
    let correct = add(&mut db, 1, "correct", "correct token");
    drop(db);
    let (mut session, _) = DurableText::open(&path).unwrap();
    let (lock, blocker) = block(&path, &session);
    // Give the worker its first write then refill the finite queue.
    for _ in 0..4 {
        let mut full = false;
        for _ in 0..64 {
            match session.app.search_messages(SearchText {
                query: "other",
                conversation: Some(1),
                before: None,
                limit: 1,
            }) {
                Ok(ticket) => drop(ticket),
                Err(Error::QueueFull) => {
                    full = true;
                    break;
                }
                Err(error) => panic!("unexpected queue error: {error}"),
            }
        }
        assert!(full);
        thread::sleep(Duration::from_millis(2));
    }
    let now = Instant::now();
    session.update_search("correct", false, vec![1], now);
    session.update_search("correct", false, vec![1], now + DEBOUNCE);
    assert!(!session.search_waiting());
    assert!(session.search_error().is_some());
    assert!(session.search_can_retry());
    assert!(session.search_rows().is_empty());
    lock.execute_batch("ROLLBACK").unwrap();
    blocker.wait().unwrap();
    let until = Instant::now() + Duration::from_secs(4);
    loop {
        session.continue_search();
        session.update_search("correct", false, vec![1], Instant::now());
        if !session.search_rows().is_empty() {
            break;
        }
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(session.search_error(), None);
    assert_eq!(session.search_rows()[0].message.id, correct);
}
