use super::*;
use crate::shell::Studio;
use eframe::egui::{
    self, Context, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, ViewportCommand,
    ViewportEvent, ViewportId, pos2, vec2,
};
use rusqlite::Connection;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::thread;
use std::time::{Duration, Instant};

fn profile() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn write_lock(path: &Path) -> Connection {
    let connection = Connection::open(path.join(DATABASE_FILES[0])).unwrap();
    connection.execute_batch("BEGIN IMMEDIATE").unwrap();
    connection
}

fn wait(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if done() {
            break;
        }
        assert!(Instant::now() < deadline, "condition was not met");
        thread::sleep(Duration::from_millis(5));
    }
}

fn pressed(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn frame(app: &mut Studio, ctx: &Context, events: Vec<Event>, close: bool) -> egui::FullOutput {
    let mut input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1160.0, 760.0))),
        events,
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
    ctx.run(input, |ctx| app.show(ctx))
}

fn click(app: &mut Studio, ctx: &Context, pos: Pos2, button: PointerButton) -> egui::FullOutput {
    frame(app, ctx, vec![Event::PointerMoved(pos)], false);
    frame(
        app,
        ctx,
        vec![Event::PointerButton {
            pos,
            button,
            modifiers: Modifiers::NONE,
            pressed: true,
        }],
        false,
    );
    frame(
        app,
        ctx,
        vec![Event::PointerButton {
            pos,
            button,
            modifiers: Modifiers::NONE,
            pressed: false,
        }],
        false,
    )
}

fn texts(output: &egui::FullOutput) -> Vec<String> {
    fn visit(shape: &egui::Shape, texts: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => texts.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| visit(shape, texts)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    for shape in &output.shapes {
        visit(&shape.shape, &mut found);
    }
    found
}

#[test]
fn preview_refuses_unrelated_data_permissions_symlinks_and_duplicate_open() {
    let root = profile();
    let local = root.path().join("wasabi-studio");
    fs::create_dir(&local).unwrap();
    fs::write(local.join("state.json"), "sentinel").unwrap();
    assert!(DurableText::open(&local).is_err());
    assert_eq!(fs::read(local.join("state.json")).unwrap(), b"sentinel");
    assert_eq!(fs::read_dir(&local).unwrap().count(), 1);
    let bad = root.path().join("unmarked");
    DirBuilder::new().mode(0o700).create(&bad).unwrap();
    let db = bad.join(DATABASE_FILES[0]);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&db)
        .unwrap()
        .write_all(b"foreign file")
        .unwrap();
    assert!(DurableText::open(&bad).is_err());
    assert_eq!(fs::read(db).unwrap(), b"foreign file");
    assert!(!bad.join(MARKER).exists());
    let symlink_dir = root.path().join("redirect");
    symlink(&bad, &symlink_dir).unwrap();
    assert!(DurableText::open(&symlink_dir).is_err());
    assert!(DurableText::open(&symlink_dir.join("new")).is_err());
    assert!(DurableText::open(root.path()).is_err());
    let (session, _) = DurableText::open(&root.path().join("valid")).unwrap();
    assert!(DurableText::open(&root.path().join("valid")).is_err());
    session.close().unwrap();
    assert!(DurableText::open(&root.path().join("valid")).is_ok());
}

#[test]
fn studio_events_queue_only_after_ack_keep_chat_identity_and_reopen_the_database() {
    let root = profile();
    let mut app = Studio::open_durable(root.path()).unwrap();
    let ctx = Context::default();
    let start = frame(&mut app, &ctx, vec![], false);
    assert!(
        texts(&start)
            .iter()
            .any(|text| text.contains("Delivery off"))
    );
    assert!(app.model.chats.iter().all(|chat| chat.messages.is_empty()));
    let one = app.model.active;
    let two = app.model.chats[1].id;
    // Reopen the active row through the real inbox to give the editor focus.
    click(&mut app, &ctx, pos2(100.0, 210.0), PointerButton::Primary);
    frame(
        &mut app,
        &ctx,
        vec![Event::Text("first queue".into())],
        false,
    );
    let lock = write_lock(root.path());
    frame(
        &mut app,
        &ctx,
        vec![pressed(Key::Enter, Modifiers::NONE)],
        false,
    );
    let waiting = frame(&mut app, &ctx, vec![], true);
    assert!(
        waiting.viewport_output[&ViewportId::ROOT]
            .commands
            .contains(&ViewportCommand::CancelClose)
    );
    let pending = frame(&mut app, &ctx, vec![], false);
    let labels = texts(&pending);
    assert!(
        labels
            .iter()
            .any(|text| text.contains("Saving to the local outbox")),
        "{labels:?}"
    );

    assert_eq!(app.model.selected().draft, "first queue");
    assert!(app.model.selected().messages.is_empty());
    assert!(
        !texts(&waiting)
            .iter()
            .any(|text| text.contains("Queued locally"))
    );

    frame(
        &mut app,
        &ctx,
        vec![pressed(Key::Tab, Modifiers::CTRL)],
        false,
    );
    assert_eq!(app.model.active, two);
    let draft = "draft for the other chat";
    frame(&mut app, &ctx, vec![Event::Text(draft.into())], false);
    assert_eq!(app.model.selected().draft, draft);
    lock.execute_batch("ROLLBACK").unwrap();
    wait(|| {
        frame(&mut app, &ctx, vec![], false);
        app.model
            .chats
            .iter()
            .any(|chat| chat.id == one && chat.messages.len() == 1)
    });
    assert!(
        app.model
            .chats
            .iter()
            .find(|chat| chat.id == one)
            .unwrap()
            .draft
            .is_empty()
    );
    assert_eq!(app.model.selected().draft, draft);
    assert!(app.model.selected().messages.is_empty());

    let output = frame(&mut app, &ctx, vec![], false);
    let editor = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.text() == draft && t.pos.x > 350.0 => Some(t.pos),
            _ => None,
        })
        .expect("composer text shape");
    click(
        &mut app,
        &ctx,
        pos2(1107.0, editor.y + 9.0),
        PointerButton::Primary,
    );
    wait(|| {
        frame(&mut app, &ctx, vec![], false);
        app.model.selected().messages.len() == 1
    });
    let output = frame(&mut app, &ctx, vec![], false);
    assert!(
        texts(&output)
            .iter()
            .any(|text| text.contains("Queued locally"))
    );
    assert!(app.model.selected().draft.is_empty());
    assert!(!root.path().join("state.json").exists());
    let rows = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.text() == draft && t.pos.x > 350.0 => Some(t.pos),
            _ => None,
        })
        .expect("message row");
    let output = click(
        &mut app,
        &ctx,
        rows + vec2(6.0, 6.0),
        PointerButton::Secondary,
    );
    let labels = texts(&output);
    assert!(
        !labels
            .iter()
            .any(|text| text.contains("Delete message") || text.contains("Edit message"))
    );
    drop(app);

    let inspector = wasabi_backend::Store::open(root.path()).unwrap();
    for (id, body) in [(one, "first queue"), (two, draft)] {
        let page = inspector.page(id as i64, None, 20).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].body, body);
        assert_eq!(page[0].delivery, Delivery::Queued);
    }
    drop(inspector);
    let restored = Studio::open_durable(root.path()).unwrap();
    for (id, body) in [(one, "first queue"), (two, draft)] {
        let chat = restored
            .model
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .unwrap();
        assert_eq!(chat.messages[0].text, body);
    }
}

#[test]
fn queue_full_and_sql_busy_keep_the_draft_and_retry_the_same_request_key() {
    let dir = profile();
    let (mut session, mut model) = DurableText::open(dir.path()).unwrap();
    let id = model.active;
    let lock = write_lock(dir.path());
    let blocker = session
        .app
        .track_conversation(id as i64, &model.selected().name)
        .unwrap();
    thread::sleep(Duration::from_millis(40));
    let mut fillers = Vec::new();
    loop {
        match session.app.page(id as i64, None, 1) {
            Ok(ticket) => fillers.push(ticket),
            Err(Error::QueueFull) => break,
            Err(other) => panic!("{other}"),
        }
        assert!(fillers.len() <= 16);
    }
    model.selected_mut().draft = "a durable draft".into();
    session.submit(&model);
    assert!(session.notice(id).unwrap().contains("queue is full"));
    assert_eq!(model.selected().draft, "a durable draft");
    let key = session.chats[&id].retry.as_ref().unwrap().key.clone();
    lock.execute_batch("ROLLBACK").unwrap();
    blocker.wait().unwrap();
    for ticket in fillers {
        ticket.wait().unwrap();
    }

    // Hold the actual SQLite write lock past the worker's busy timeout.
    let lock = write_lock(dir.path());
    session.submit(&model);
    assert_eq!(
        session.chats[&id].sending.as_ref().unwrap().request.key,
        key
    );
    wait(|| {
        session.poll(&mut model);
        !session.locked(id)
    });
    assert!(session.notice(id).unwrap().contains("Could not save"));
    assert_eq!(model.selected().draft, "a durable draft");
    assert!(model.selected().messages.is_empty());
    lock.execute_batch("ROLLBACK").unwrap();

    session.submit(&model);
    assert_eq!(
        session.chats[&id].sending.as_ref().unwrap().request.key,
        key
    );
    wait(|| {
        session.poll(&mut model);
        model.selected().messages.len() == 1
    });
    assert!(model.selected().draft.is_empty());
    let id = model.selected().messages[0].id;
    assert_eq!(session.status(id), Some("Queued locally"));
    session.close().unwrap();
}

#[test]
fn utc_calendar_keeps_epoch_and_leap_day_stable() {
    assert_eq!(civil_date(0), "1970-01-01");
    assert_eq!(civil_date(11_016), "2000-02-29");
    assert_eq!(civil_date(19_782), "2024-02-29");
}

#[test]
fn incoming_rows_in_a_preview_profile_are_read_as_local_input_not_outbound() {
    let dir = profile();
    let (session, model) = DurableText::open(dir.path()).unwrap();
    let chat = model.active as i64;
    session.close().unwrap();
    let mut backend = wasabi_backend::Store::open(dir.path()).unwrap();
    let record = wasabi_backend::InboundText {
        stream_key: "synthetic-input",
        sequence: 1,
        event_key: "synthetic-receipt",
        conversation: chat,
        text: "A recorded sample",
        reply_to: None,
        created_ms: 3_600_001,
    };
    backend.ingest_text(record).unwrap();
    drop(backend);
    let (session, model) = DurableText::open(dir.path()).unwrap();
    let row = &model.selected().messages[0];
    assert!(!row.mine);
    assert_eq!(row.author, "Local input");
    assert_eq!(row.text, "A recorded sample");
    assert_eq!(session.status(row.id), Some("Recorded locally"));
}

#[test]
fn closing_with_an_unpolled_accepted_ticket_drains_the_real_worker() {
    let dir = profile();
    let (mut session, mut model) = DurableText::open(dir.path()).unwrap();
    model.selected_mut().draft = "save before shutdown".into();
    session.submit(&model);
    assert!(session.submitting());
    assert!(model.selected().messages.is_empty());
    session.close().unwrap();
    let db = wasabi_backend::Store::open(dir.path()).unwrap();
    let rows = db.page(model.active as i64, None, 20).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].body, "save before shutdown");
    assert_eq!(rows[0].delivery, Delivery::Queued);
}
