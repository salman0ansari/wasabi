//! Exercise actual local row controls at the Studio Workspace entry point.
use super::{
    Area, DRAFT, Event, InboundReceipt, InboundText, Key, Modifiers, Store, Studio, ThemeChoice,
    Window, minimal_png,
};
use crate::{shell::selection_generation, timeline};
use eframe::egui::{DroppedFile, Id, PointerButton, Pos2};
use std::path::Path;
use wasabi_backend::{
    SendText,
    image_message::SendImage,
    local_chats::CreateLocalChat,
    local_message_info::{LocalMessageContent, LocalMessageState},
    queued_text_cancel::{CancelQueuedText, CancelQueuedTextOutcome},
    reading_positions::{ReadingOffset, ReadingPosition},
};

const ACTION: &str = "Local message info…";
const PANEL: &str = "Local message info";
const LOCAL_ONLY: &str = "Only in this Workspace. No delivery or read receipts are verified here.";
const CANCELED: &str = "Outgoing · Canceled locally";
const INCOMING: &str = "Incoming · Recorded locally";
const QUOTED: &str = "Quotes a saved local message";
const ROW: &str = "Privately canceled fixture text";
const QUOTE: &str = "Independent quoted fixture";
const OTHER: &str = "Incoming from the second workspace";
const LABEL: &str = "Exact local fixture chat";
const EPOCH_MS: i64 = 1_700_000_000_000;

fn open_empty(path: &Path) -> Store {
    assert!(!path.exists());
    let mut app = Window::open(path, ThemeChoice::Light);
    app.wait_label("No chats yet", Area::Workspace);
    app.check_empty();
    app.clean_close();
    Store::open(path).unwrap()
}

fn chat(db: &mut Store, request: u8, label: &str) -> i64 {
    db.create_local_chat(CreateLocalChat {
        request_key: [request; 16],
        label,
    })
    .unwrap()
    .id
}

fn inbound(db: &mut Store, chat: i64, key: &str, sequence: i64, text: &str) -> i64 {
    let InboundReceipt::Applied(id) = db
        .ingest_text(InboundText {
            stream_key: "isolated-info-fixtures",
            event_key: key,
            sequence,
            conversation: chat,
            text,
            reply_to: None,
            created_ms: EPOCH_MS + 60_000 * sequence,
        })
        .unwrap()
    else {
        panic!("expected a newly saved synthetic row");
    };
    id
}

fn cancel(db: &mut Store, chat: i64, quote: i64) -> i64 {
    let row = db
        .enqueue_text(SendText {
            conversation: chat,
            request_key: "canceled-for-info-test",
            text: ROW,
            reply_to: Some(quote),
            now_ms: EPOCH_MS + 253_000,
        })
        .unwrap();
    let prepared = db.prepare_queued_text_cancel(chat, row).unwrap().unwrap();
    assert_eq!(
        db.cancel_queued_text(CancelQueuedText {
            expected: prepared.version,
            now_ms: EPOCH_MS + 301_000,
        })
        .unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    row
}

fn raw_pointer(window: &mut Window, pos: Pos2, button: PointerButton) {
    window.frame(vec![Event::PointerMoved(pos)], vec![], false);
    for pressed in [true, false] {
        window.frame(
            vec![Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            }],
            vec![],
            false,
        );
    }
}

fn open_row_menu(window: &mut Window, body: &str, row: i64) {
    let row_id = u64::try_from(row).unwrap();
    window.wait(|frame| {
        frame.selected().is_some_and(|chat| {
            chat.messages
                .iter()
                .any(|message| message.id == row_id && message.text == body)
        }) && frame.text(body, Area::MessageBody).is_some()
    });
    // The ordinary native menu binds an exact eligibility stamp on opening.
    // Complete the already-queued opening read on the same worker, then give
    // the real layout a frame to adopt it before any synthetic pointer work.
    let active = i64::try_from(window.selected_id().unwrap()).unwrap();
    exact_actor_barrier(window, active, row);
    window.frame(vec![], vec![], false);
    // Resample the real timeline instance after moving the pointer, rather
    // than clicking a stale galley or the same body in a quote/sidebar.
    let body_at = window.wait_label(body, Area::MessageBody);
    window.frame(vec![Event::PointerMoved(body_at)], vec![], false);
    let settled = window.wait_label(body, Area::MessageBody);
    window.pointer(settled, PointerButton::Secondary);
    let chat = window.selected_id().unwrap();
    let selection = selection_generation(&window.ctx);
    assert!(timeline::durable_message_menu_open(
        &window.ctx,
        chat,
        selection
    ));
    window.wait_label("Copy text", Area::Workspace);
}

fn request_info_without_an_extra_frame(window: &mut Window) {
    let action = window.wait_label(ACTION, Area::Workspace);
    window.frame(vec![Event::PointerMoved(action)], vec![], false);
    let settled = window.wait_label(ACTION, Area::Workspace);
    raw_pointer(window, settled, PointerButton::Primary);
    assert!(info_open(window), "a real row popup must admit the request");
}

fn info_open(window: &Window) -> bool {
    window
        .app
        .durable
        .as_ref()
        .is_some_and(|durable| durable.message_info_open())
}

fn exact_actor_barrier(window: &Window, chat: i64, row: i64) {
    window
        .app
        .durable
        .as_ref()
        .unwrap()
        .wait_for_workspace_message_info_for_test(chat, row);
}

#[test]
fn workspace_info_is_exact_canceled_metadata_not_message_body_or_a_receipt() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("explicit-info");
    let png = root.path().join("untouched-drop.png");
    minimal_png(&png);
    let mut db = open_empty(&path);
    let chat = chat(&mut db, 81, LABEL);
    let quote = inbound(&mut db, chat, "one-local-incoming", 1, QUOTE);
    let row = cancel(&mut db, chat, quote);
    let id = u64::try_from(chat).unwrap();
    let saved = db
        .save_draft(db.draft(chat).unwrap().version, DRAFT, Some(quote))
        .unwrap();
    let history = db.page(chat, None, 10).unwrap();
    let preferences = db.conversation_preferences(chat).unwrap();
    let anchor = ReadingPosition::Anchor {
        message: quote,
        offset: ReadingOffset::new(-6).unwrap(),
    };
    db.save_reading_position(db.reading_position(chat).unwrap().version, anchor)
        .unwrap();
    let anchored = db.reading_position(chat).unwrap();
    assert_eq!(anchored.position, anchor);
    db.save_reading_position(anchored.version, ReadingPosition::Latest)
        .unwrap();
    let reading = db.reading_position(chat).unwrap();
    assert_eq!(reading.position, ReadingPosition::Latest);
    assert!(reading.version.revision() > anchored.version.revision());
    let printed = db.local_message_info(chat, row).unwrap();
    assert_eq!((printed.conversation, printed.message), (chat, row));
    assert_eq!(printed.created_ms, EPOCH_MS + 253_000);
    assert_eq!(printed.state, LocalMessageState::OutgoingCanceledLocally);
    assert_eq!(printed.content, LocalMessageContent::Text);
    assert!(printed.has_quote);
    assert!(!printed.edited_locally && !printed.forwarded_locally);

    let mut window = Window::open(&path, ThemeChoice::Light);
    window.click(LABEL, Area::Sidebar);
    window.wait(|frame| {
        frame.selected().is_some_and(|chat| {
            chat.draft == DRAFT && chat.reply_to == Some(u64::try_from(quote).unwrap())
        }) && timeline::visible_timeline_message(&frame.ctx, id).is_some()
    });
    let baseline_scroll = timeline::visible_timeline_message(&window.ctx, id).unwrap();
    let selection = selection_generation(&window.ctx);
    open_row_menu(&mut window, ROW, row);
    request_info_without_an_extra_frame(&mut window);
    exact_actor_barrier(&window, chat, row);
    window.wait_label(PANEL, Area::Workspace);
    window.wait_label(CANCELED, Area::Workspace);
    window.wait_label(LOCAL_ONLY, Area::Workspace);
    window.wait_label(QUOTED, Area::Workspace);
    window.wait_label("Message time (UTC)", Area::Workspace);
    window.wait_label("2023-11-14T22:17:33Z", Area::Workspace);
    assert!(window.text(INCOMING, Area::Workspace).is_none());
    for never in [
        ROW,
        QUOTE,
        "Edit queued text…",
        "View PNG preview",
        "Queue PNG locally",
        "Delivered",
        "Read",
        "Recipients",
    ] {
        assert!(window.text(never, Area::Any).is_none(), "{never}");
    }

    window.key(Key::F, Modifiers::COMMAND);
    window.frame(
        vec![],
        vec![DroppedFile {
            path: Some(png),
            ..Default::default()
        }],
        false,
    );
    assert!(!timeline::find_open(&window.ctx, id));
    let durable = window.app.durable.as_ref().unwrap();
    assert!(!durable.image_dialog_open() && !durable.has_media_draft());
    window.wait_label(CANCELED, Area::Workspace);
    assert_eq!(window.selected_id(), Some(id));
    assert_eq!(selection_generation(&window.ctx), selection);

    window.key(Key::Escape, Modifiers::NONE);
    window.wait_label(ROW, Area::MessageBody);
    assert!(!info_open(&window));
    assert!(window.text(PANEL, Area::Workspace).is_none());
    assert_eq!(
        timeline::visible_timeline_message(&window.ctx, id),
        Some(baseline_scroll)
    );
    window.key(Key::F, Modifiers::COMMAND);
    window.wait_label("Find in chat", Area::Workspace);
    assert!(timeline::find_open(&window.ctx, id));
    window.clean_close();
    assert_eq!(db.draft(chat).unwrap(), saved);
    assert_eq!(db.page(chat, None, 10).unwrap(), history);
    assert_eq!(db.conversation_preferences(chat).unwrap(), preferences);
    assert_eq!(db.reading_position(chat).unwrap(), reading);
}

#[test]
fn message_info_ready_reply_cannot_survive_escape_or_a_new_workspace_reusing_ids() {
    let root = tempfile::tempdir().unwrap();
    let old_path = root.path().join("old-info-owner");
    let new_path = root.path().join("new-info-owner");
    let mut old_db = open_empty(&old_path);
    let old_chat = chat(&mut old_db, 82, LABEL);
    let quote = inbound(&mut old_db, old_chat, "old-local-quote", 1, QUOTE);
    let old_row = cancel(&mut old_db, old_chat, quote);
    const SAME_PROFILE: &str = "Another local chat in the old profile";
    let sibling = chat(&mut old_db, 83, SAME_PROFILE);
    inbound(
        &mut old_db,
        sibling,
        "old-other-chat",
        2,
        "Sibling chat timeline row",
    );

    let mut new_db = open_empty(&new_path);
    let new_chat = chat(&mut new_db, 82, LABEL);
    inbound(
        &mut new_db,
        new_chat,
        "new-prior",
        1,
        "An independent first row",
    );
    let new_row = inbound(&mut new_db, new_chat, "new-latest", 2, OTHER);
    assert_eq!((old_chat, old_row), (new_chat, new_row));

    let mut window = Window::open(&old_path, ThemeChoice::Dark);
    window.click(LABEL, Area::Sidebar);
    open_row_menu(&mut window, ROW, old_row);
    request_info_without_an_extra_frame(&mut window);
    // Worker completes before the next frame; real Escape wins over the
    // already-ready result, not merely over an artificial unloaded state.
    exact_actor_barrier(&window, old_chat, old_row);
    window.key(Key::Escape, Modifiers::NONE);
    window.wait_label(ROW, Area::MessageBody);
    assert!(window.text(PANEL, Area::Workspace).is_none());
    assert!(window.text(CANCELED, Area::Workspace).is_none());
    let first_selection = selection_generation(&window.ctx);
    window.click(SAME_PROFILE, Area::Sidebar);
    window.wait_label("Sibling chat timeline row", Area::MessageBody);
    assert_eq!(window.selected_id(), Some(u64::try_from(sibling).unwrap()));
    assert_ne!(selection_generation(&window.ctx), first_selection);
    assert!(!info_open(&window));
    window.click(LABEL, Area::Sidebar);

    open_row_menu(&mut window, ROW, old_row);
    request_info_without_an_extra_frame(&mut window);
    exact_actor_barrier(&window, old_chat, old_row);
    let old_app = std::mem::replace(&mut window.app, Studio::open_workspace(&new_path).unwrap());
    drop(old_app);
    window.frame(vec![], vec![], false);
    assert_eq!(window.selected_id(), None);
    window.click(LABEL, Area::Sidebar);
    window.wait_label(OTHER, Area::MessageBody);
    assert!(window.text(PANEL, Area::Workspace).is_none());
    assert!(window.text(CANCELED, Area::Workspace).is_none());
    assert!(window.text(QUOTED, Area::Workspace).is_none());

    open_row_menu(&mut window, OTHER, new_row);
    request_info_without_an_extra_frame(&mut window);
    exact_actor_barrier(&window, new_chat, new_row);
    window.wait_label(PANEL, Area::Workspace);
    window.wait_label(INCOMING, Area::Workspace);
    assert!(window.text(CANCELED, Area::Workspace).is_none());
    assert!(window.text(QUOTED, Area::Workspace).is_none());
    window.click("Done", Area::Workspace);
    window.wait_label(OTHER, Area::MessageBody);
    assert!(window.text(PANEL, Area::Workspace).is_none());
}

#[test]
fn ordinary_sqlite_preview_has_real_row_menu_without_workspace_message_info() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("ordinary-message-preview");
    drop(Studio::open_durable(&path).unwrap());
    let mut db = Store::open(&path).unwrap();
    let chat = chat(&mut db, 87, LABEL);
    let row = inbound(&mut db, chat, "preview-incoming", 1, OTHER);
    assert_eq!(
        db.local_message_info(chat, row).unwrap().state,
        LocalMessageState::IncomingSaved
    );
    let mut window = Window::with_app(Studio::open_durable(&path).unwrap(), ThemeChoice::Light);
    window.wait_label("SQLite preview · Delivery off", Area::Any);
    window.click(LABEL, Area::Sidebar);
    open_row_menu(&mut window, OTHER, row);
    assert!(window.text(ACTION, Area::Workspace).is_none());
    assert!(window.text(PANEL, Area::Workspace).is_none());
}

#[test]
fn png_info_reports_only_bound_reference_metadata_without_opening_an_image() {
    const CAPTION: &str = "Private saved PNG caption";
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("png-info-workspace");
    let png = root.path().join("synthetic-png-source.png");
    minimal_png(&png);
    let mut db = open_empty(&path);
    let chat = chat(&mut db, 88, LABEL);
    let bytes = std::fs::read(&png).unwrap();
    let object = db.stage_image(bytes.as_slice(), 4096).unwrap();
    let row = db
        .enqueue_image(SendImage {
            conversation: chat,
            request_key: "only-local-png-info",
            caption: CAPTION,
            reply_to: None,
            now_ms: EPOCH_MS,
            image: object.id,
        })
        .unwrap();
    let printed = db.local_message_info(chat, row).unwrap();
    assert_eq!(
        printed.content,
        LocalMessageContent::PngReference {
            byte_size: object.byte_size
        }
    );

    let mut window = Window::open(&path, ThemeChoice::Dark);
    window.click(LABEL, Area::Sidebar);
    window.wait_label("View PNG preview", Area::MessageBody);
    open_row_menu(&mut window, CAPTION, row);
    request_info_without_an_extra_frame(&mut window);
    exact_actor_barrier(&window, chat, row);
    // Begin physical key-down before the first cover frame. Continued
    // presses genuinely repeat in egui's own key state until release.
    for (pressed, repeat) in [(true, false), (true, true), (true, true), (false, false)] {
        window.frame(
            vec![Event::Key {
                key: Key::Enter,
                physical_key: Some(Key::Enter),
                pressed,
                repeat,
                modifiers: Modifiers::NONE,
            }],
            vec![],
            false,
        );
        assert!(info_open(&window), "a held key cannot dismiss the cover");
    }
    window.wait_label(PANEL, Area::Workspace);
    window.wait_label(
        &format!("PNG reference · {} bytes", object.byte_size),
        Area::Workspace,
    );
    assert!(window.text(CAPTION, Area::Any).is_none());
    assert!(window.text(&object.id.to_string(), Area::Any).is_none());
    assert!(window.text("synthetic-png-source.png", Area::Any).is_none());
    assert!(window.text("View PNG preview", Area::Workspace).is_none());
    assert!(!window.app.durable.as_ref().unwrap().image_dialog_open());
    window.wait_label("Done", Area::Workspace);
    let focused = window.ctx.memory(|memory| memory.focused()).unwrap();
    assert_ne!(focused, Id::new(("draft", u64::try_from(chat).unwrap())));
    window.key(Key::Enter, Modifiers::NONE);
    window.wait_label(CAPTION, Area::MessageBody);
    assert!(!info_open(&window));
}
