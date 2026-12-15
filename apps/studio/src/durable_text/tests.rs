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
fn queue_full_and_sql_busy_keep_the_draft_until_explicit_retry() {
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
    session.poll(&mut model, false);
    assert!(
        session
            .drafts
            .notice(model.selected())
            .unwrap()
            .contains("queue is full")
    );
    assert_eq!(model.selected().draft, "a durable draft");
    lock.execute_batch("ROLLBACK").unwrap();
    blocker.wait().unwrap();
    for ticket in fillers {
        ticket.wait().unwrap();
    }

    // Retrying a rejected save may save the editor, but never sends it.
    session.drafts.retry(model.selected(), Instant::now());
    wait(|| {
        session.poll(&mut model, false);
        session.drafts.notice(model.selected()) == Some("Draft saved locally")
    });
    let db = wasabi_backend::Store::open(dir.path()).unwrap();
    assert!(db.page(id as i64, None, 10).unwrap().is_empty());

    // Hold the actual SQLite write lock past the worker's busy timeout.
    let lock = write_lock(dir.path());
    session.submit(&model);
    session.poll(&mut model, false);
    wait(|| {
        session.poll(&mut model, false);
        !session.submitting()
    });
    assert!(
        session
            .drafts
            .notice(model.selected())
            .unwrap()
            .contains("Could not queue")
    );
    assert_eq!(model.selected().draft, "a durable draft");
    assert!(model.selected().messages.is_empty());
    lock.execute_batch("ROLLBACK").unwrap();
    for _ in 0..8 {
        session.poll(&mut model, false);
    }
    assert!(db.page(id as i64, None, 10).unwrap().is_empty());

    assert_eq!(
        session.drafts.retry_label(model.selected()),
        "Retry local queue"
    );
    session.drafts.retry(model.selected(), Instant::now());
    wait(|| {
        session.poll(&mut model, false);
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
    wait(|| {
        session.poll(&mut model, true);
        session.drafts.notice(model.selected()) == Some("Draft saved locally")
    });
    session.submit(&model);
    session.poll(&mut model, false); // accepts consume but cannot poll it until the next frame
    assert!(session.submitting());
    assert!(model.selected().messages.is_empty());
    session.close().unwrap();
    let db = wasabi_backend::Store::open(dir.path()).unwrap();
    let rows = db.page(model.active as i64, None, 20).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].body, "save before shutdown");
    assert_eq!(rows[0].delivery, Delivery::Queued);
    assert!(db.draft(model.active as i64).unwrap().text.is_empty());
}

fn text_center_where(output: &egui::FullOutput, needle: &str, min_x: f32) -> Option<Pos2> {
    fn visit(shape: &egui::Shape, needle: &str, min_x: f32) -> Option<Pos2> {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == needle && text.pos.x >= min_x => {
                Some(text.pos + text.galley.rect.center().to_vec2())
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| visit(shape, needle, min_x)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|shape| visit(&shape.shape, needle, min_x))
}

fn text_center(output: &egui::FullOutput, needle: &str) -> Option<Pos2> {
    text_center_where(output, needle, 0.0)
}

fn focus_editor(ctx: &Context, chat: u64) {
    ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(("draft", chat))));
}

#[test]
fn studio_close_flushes_two_unsent_drafts_without_outbox_writes() {
    let dir = profile();
    let mut app = Studio::open_durable(dir.path()).unwrap();
    let ctx = Context::default();
    frame(&mut app, &ctx, vec![], false);
    let chat_a = app.model.active;
    let chat_b = app.model.chats[1].id;
    click(&mut app, &ctx, pos2(100.0, 210.0), PointerButton::Primary);
    frame(&mut app, &ctx, vec![Event::Text("line one".into())], false);
    frame(
        &mut app,
        &ctx,
        vec![pressed(Key::Tab, Modifiers::CTRL)],
        false,
    );
    assert_eq!(app.model.active, chat_b);
    frame(
        &mut app,
        &ctx,
        vec![Event::Text("other editor".into())],
        false,
    );

    let close = frame(&mut app, &ctx, vec![], true);
    assert!(
        close.viewport_output[&ViewportId::ROOT]
            .commands
            .contains(&ViewportCommand::CancelClose)
    );
    let db = wasabi_backend::Store::open(dir.path()).unwrap();
    wait(|| {
        frame(&mut app, &ctx, vec![], false);
        db.draft(chat_a as i64).unwrap().text == "line one"
            && db.draft(chat_b as i64).unwrap().text == "other editor"
    });
    let close = frame(&mut app, &ctx, vec![], true);
    assert!(
        !close.viewport_output[&ViewportId::ROOT]
            .commands
            .contains(&ViewportCommand::CancelClose)
    );
    drop(app);
    let restored = Studio::open_durable(dir.path()).unwrap();
    for (id, text) in [(chat_a, "line one"), (chat_b, "other editor")] {
        let chat = restored
            .model
            .chats
            .iter()
            .find(|chat| chat.id == id)
            .unwrap();
        assert_eq!(chat.draft, text);
        assert!(chat.messages.is_empty());
        assert!(db.page(id as i64, None, 5).unwrap().is_empty());
    }
    assert!(!dir.path().join("state.json").exists());
}

#[test]
fn studio_draft_conflict_offers_both_explicit_resolutions_without_queueing() {
    let dir = profile();
    let mut app = Studio::open_durable(dir.path()).unwrap();
    let ctx = Context::default();
    frame(&mut app, &ctx, vec![], false);
    let chat = app.model.active;
    let mut db = wasabi_backend::Store::open(dir.path()).unwrap();
    let mut put = |text: &str| {
        let version = db.draft(chat as i64).unwrap().version;
        db.save_draft(version, text, None).unwrap();
    };
    put("saved elsewhere");
    focus_editor(&ctx, chat);
    frame(
        &mut app,
        &ctx,
        vec![Event::Text("my unsaved draft".into())],
        false,
    );
    frame(
        &mut app,
        &ctx,
        vec![pressed(Key::Enter, Modifiers::NONE)],
        false,
    );
    let mut keep = None;
    wait(|| {
        let out = frame(&mut app, &ctx, vec![], false);
        keep = text_center(&out, "Keep my draft");
        keep.is_some()
    });
    assert_eq!(app.model.selected().draft, "my unsaved draft");
    click(&mut app, &ctx, keep.unwrap(), PointerButton::Primary);
    let db_read = wasabi_backend::Store::open(dir.path()).unwrap();
    wait(|| {
        frame(&mut app, &ctx, vec![], false);
        db_read.draft(chat as i64).unwrap().text == "my unsaved draft"
    });
    assert!(db_read.page(chat as i64, None, 10).unwrap().is_empty());

    // The worker ack for the explicit Keep may arrive after the store write.
    frame(&mut app, &ctx, vec![], false);
    put("newer saved version");
    focus_editor(&ctx, chat);
    frame(
        &mut app,
        &ctx,
        vec![Event::Text(" another edit".into())],
        false,
    );
    frame(&mut app, &ctx, vec![], true);
    let mut accept = None;
    wait(|| {
        let out = frame(&mut app, &ctx, vec![], false);
        accept = text_center(&out, "Use saved draft");
        accept.is_some()
    });
    let first = accept.unwrap();
    let stabilized = frame(&mut app, &ctx, vec![Event::PointerMoved(first)], false);
    let second = text_center(&stabilized, "Use saved draft").unwrap();
    let clicked = click(&mut app, &ctx, second, PointerButton::Primary);
    assert_eq!(
        app.model.selected().draft,
        "newer saved version",
        "{first:?} -> {second:?}: {:?}",
        texts(&clicked)
    );
    assert_eq!(
        db_read.draft(chat as i64).unwrap().text,
        "newer saved version"
    );
    assert!(db_read.page(chat as i64, None, 10).unwrap().is_empty());
}

#[test]
fn studio_reply_menu_persists_scoped_quote_then_atomically_queues_it() {
    let dir = profile();
    let (session, model) = DurableText::open(dir.path()).unwrap();
    let chat = model.active;
    session.close().unwrap();
    let mut db = wasabi_backend::Store::open(dir.path()).unwrap();
    let receipt = db
        .ingest_text(wasabi_backend::InboundText {
            stream_key: "draft-quote-test",
            sequence: 1,
            event_key: "draft-quote-fixture",
            conversation: chat as i64,
            text: "Reference from this chat",
            reply_to: None,
            created_ms: 3_600_001,
        })
        .unwrap();
    let wasabi_backend::InboundReceipt::Applied(message) = receipt else {
        panic!("expected new receive")
    };
    let ctx = Context::default();
    let mut app = Studio::open_durable(dir.path()).unwrap();
    frame(&mut app, &ctx, vec![], false);
    let output = frame(&mut app, &ctx, vec![], false);
    let bubble = text_center_where(&output, "Reference from this chat", 355.0).unwrap();
    click(&mut app, &ctx, bubble, PointerButton::Secondary);
    let menu = frame(&mut app, &ctx, vec![], false);
    let labels = texts(&menu);
    assert!(
        labels.iter().any(|label| label == "Copy text"),
        "{labels:?}"
    );
    assert!(!labels.iter().any(|label| label == "Edit message"));
    assert!(labels.iter().any(|label| label == "Saved stars…"));
    click(
        &mut app,
        &ctx,
        text_center(&menu, "Reply").unwrap(),
        PointerButton::Primary,
    );
    assert_eq!(app.model.selected().reply_to, Some(message as u64));
    frame(
        &mut app,
        &ctx,
        vec![Event::Text("A durable reply".into())],
        false,
    );
    frame(&mut app, &ctx, vec![], true);
    wait(|| {
        frame(&mut app, &ctx, vec![], false);
        db.draft(chat as i64).unwrap().reply_to == Some(message)
            && db.draft(chat as i64).unwrap().text == "A durable reply"
    });
    drop(app);

    let mut reopened = Studio::open_durable(dir.path()).unwrap();
    let ctx = Context::default();
    frame(&mut reopened, &ctx, vec![], false);
    assert_eq!(reopened.model.selected().reply_to, Some(message as u64));
    assert_eq!(reopened.model.selected().draft, "A durable reply");
    focus_editor(&ctx, chat);
    frame(&mut reopened, &ctx, vec![], false);
    frame(
        &mut reopened,
        &ctx,
        vec![pressed(Key::Enter, Modifiers::NONE)],
        false,
    );
    wait(|| {
        frame(&mut reopened, &ctx, vec![], false);
        reopened.model.selected().messages.len() == 2
    });
    let rows = db.page(chat as i64, None, 10).unwrap();
    assert_eq!(rows[0].body, "A durable reply");
    assert_eq!(rows[0].reply_to, Some(message));
    assert_eq!(rows[0].delivery, Delivery::Queued);
    let consumed = db.draft(chat as i64).unwrap();
    assert!(consumed.text.is_empty());
    assert!(consumed.reply_to.is_none());
    assert!(reopened.model.selected().reply_to.is_none());
}

#[test]
fn rapid_edits_while_an_older_save_is_in_flight_queue_only_the_explicit_snapshot() {
    let dir = profile();
    let (mut session, mut model) = DurableText::open(dir.path()).unwrap();
    let id = model.active as i64;
    let lock = write_lock(dir.path());
    model.selected_mut().draft = "older autosave".into();
    session.poll(&mut model, true);
    assert!(session.submitting());
    assert!(!session.locked(model.active));

    model.selected_mut().draft = "exact newer draft".into();
    session.submit(&model);
    assert!(session.locked(model.active));
    lock.execute_batch("ROLLBACK").unwrap();
    wait(|| {
        session.poll(&mut model, false);
        model.selected().messages.len() == 1
    });
    let db = wasabi_backend::Store::open(dir.path()).unwrap();
    let rows = db.page(id, None, 9).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].body, "exact newer draft");
    assert!(db.draft(id).unwrap().text.is_empty());
}

#[test]
fn worker_rejects_a_foreign_chat_quote_without_changing_the_draft_or_outbox() {
    let dir = profile();
    let (mut session, mut model) = DurableText::open(dir.path()).unwrap();
    let first = model.active as i64;
    let other = model.chats[1].id as i64;
    let mut db = wasabi_backend::Store::open(dir.path()).unwrap();
    let wasabi_backend::InboundReceipt::Applied(foreign) = db
        .ingest_text(wasabi_backend::InboundText {
            stream_key: "wrong-quote-test",
            sequence: 1,
            event_key: "wrong-quote-fixture",
            conversation: other,
            text: "Other chat body",
            reply_to: None,
            created_ms: 3_600_001,
        })
        .unwrap()
    else {
        panic!("expected new receive")
    };
    model.selected_mut().draft = "Keep this local edit".into();
    model.selected_mut().reply_to = Some(foreign as u64);
    session.submit(&model);
    wait(|| {
        session.poll(&mut model, false);
        session
            .drafts
            .notice(model.selected())
            .is_some_and(|note| note.contains("quoted message"))
    });
    let saved = db.draft(first).unwrap();
    assert!(saved.text.is_empty());
    assert!(saved.reply_to.is_none());
    assert!(db.page(first, None, 9).unwrap().is_empty());
    assert_eq!(model.selected().draft, "Keep this local edit");

    model.cancel_reply();
    session.drafts.retry(model.selected(), Instant::now());
    wait(|| {
        session.poll(&mut model, false);
        session.drafts.notice(model.selected()) == Some("Draft saved locally")
    });
    let saved = db.draft(first).unwrap();
    assert_eq!(saved.text, "Keep this local edit");
    assert!(saved.reply_to.is_none());
    assert!(db.page(first, None, 9).unwrap().is_empty());
}
