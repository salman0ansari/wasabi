use eframe::egui::{Key, Modifiers};
use wasabi_backend::{
    InboundReceipt, InboundText, SendText, Store,
    inbox_state::{Change, Filter},
};

use super::super::archive::tests::Window;
use crate::shell::Studio;

fn receive(store: &mut Store, sequence: i64, conversation: i64, text: &str) -> i64 {
    let InboundReceipt::Applied(id) = store
        .ingest_text(InboundText {
            stream_key: "unread-local-fixture",
            event_key: &format!("local-{sequence}"),
            sequence,
            conversation,
            text,
            reply_to: None,
            created_ms: sequence,
        })
        .unwrap()
    else {
        panic!("expected one new fixture row");
    };
    id
}

#[test]
fn selecting_and_searching_never_mark_read_and_the_explicit_boundary_does_not_swallow_late_input() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    drop(Studio::open_durable(&path).unwrap());
    let mut store = Store::open(&path).unwrap();
    receive(&mut store, 1, 1, "Northern beacon");
    receive(&mut store, 2, 1, "Other incoming");
    let last_reviewed = store
        .enqueue_text(SendText {
            conversation: 1,
            request_key: "local-outgoing",
            text: "Not another unread message",
            now_ms: 5,
            reply_to: None,
        })
        .unwrap();
    for id in 40..=140 {
        store
            .put_conversation(id, &format!("Unlisted fixture {id}"))
            .unwrap();
        store
            .enqueue_text(SendText {
                conversation: id,
                request_key: &format!("unlisted-{id}"),
                text: "Newer unrelated outgoing fixture",
                now_ms: id,
                reply_to: None,
            })
            .unwrap();
    }
    assert!(
        !store
            .list_conversations(Filter::Inbox, None, 100)
            .unwrap()
            .rows
            .iter()
            .any(|summary| summary.id == 1)
    );
    let mut window = Window::open(&path, false);
    window.click("Unread  1", true);
    window.click("Mira Kapoor", true);
    assert_eq!(window.app.model.selected().unread, 2);
    assert!(window.text("Weekend Club", true).is_none());
    assert_eq!(
        store
            .conversation_summary(1)
            .unwrap()
            .preferences
            .read_through,
        0
    );

    window.key(Key::K, Modifiers::COMMAND);
    window.type_text("Northern beacon");
    window.wait_label("Messages · 1", true);
    window.key(Key::ArrowDown, Modifiers::NONE);
    window.key(Key::Enter, Modifiers::NONE);
    window.wait_label("Return to latest", false);
    assert_eq!(store.conversation_summary(1).unwrap().unread, 2);

    window.open_menu("Mark as read locally");
    let late = receive(&mut store, 3, 1, "Came in after the menu");
    window.click("Mark as read locally", false);
    window.wait_until(|window| {
        window.app.model.selected().unread == 1
            && store
                .conversation_summary(1)
                .unwrap()
                .preferences
                .read_through
                == last_reviewed
    });
    assert!(late > last_reviewed);
    assert_eq!(store.conversation_summary(1).unwrap().unread, 1);

    window.menu("Mark as read locally");
    window.wait_until(|window| window.app.model.selected().unread == 0);
    assert_eq!(
        store
            .conversation_summary(1)
            .unwrap()
            .preferences
            .read_through,
        late
    );
    assert_eq!(store.page(1, None, 10).unwrap().len(), 4);
}

#[test]
fn zero_count_manual_mark_is_retained_on_restart_and_only_an_explicit_clear_removes_it() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    let mut window = Window::open(&path, true);
    window.click("Weekend Club", true);
    assert_eq!(window.app.model.active, 2);
    assert_eq!(window.app.model.selected().unread, 0);
    window.menu("Mark as unread locally");
    window.click("Unread  1", true);
    assert!(window.text("Weekend Club", true).is_some());
    assert!(window.text("Mira Kapoor", true).is_none());
    drop(window);

    let store = Store::open(&path).unwrap();
    let manual = store.conversation_summary(2).unwrap();
    assert_eq!(
        (
            manual.latest,
            manual.unread,
            manual.preferences.marked_unread
        ),
        (None, 0, true)
    );
    let mut window = Window::open(&path, true);
    window.click("Unread  1", true);
    window.click("Weekend Club", true);
    assert!(
        store
            .conversation_summary(2)
            .unwrap()
            .preferences
            .marked_unread
    );
    window.menu("Mark as read locally");
    window.wait_label("No unread chats", true);
    let after = store.conversation_summary(2).unwrap();
    assert!(!after.preferences.marked_unread);
    assert_eq!(after.preferences.read_through, 0);

    let mut other = Window::open(&root.path().join("isolated"), true);
    other.click("Unread", true);
    other.wait_label("No unread chats", true);
}

#[test]
fn gallery_owns_input_and_stale_unread_intent_cannot_overwrite_the_new_revision() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("preview");
    let mut window = Window::open(&path, false);
    let mut store = Store::open(&path).unwrap();
    let draft = store.draft(1).unwrap();
    let revision = store.conversation_preferences(1).unwrap();

    window.open_menu("Mark as unread locally");
    let old_target = window.wait_label("Mark as unread locally", false);
    window.click("Saved PNGs", false);
    window.wait_label("Close saved PNGs", false);
    window.click_at(old_target);
    window.key(Key::K, Modifiers::COMMAND);
    window.key(Key::Enter, Modifiers::NONE);
    assert_eq!(store.conversation_preferences(1).unwrap(), revision);
    assert_eq!(store.draft(1).unwrap(), draft);
    window.wait_label("Close saved PNGs", false);
    window.key(Key::Escape, Modifiers::NONE);
    window.wait_until(|window| window.text("Close saved PNGs", false).is_none());

    window.open_menu("Mark as unread locally");
    let newer = store
        .update_conversation(1, revision.revision, Change::Mute(true))
        .unwrap();
    window.click("Mark as unread locally", false);
    window.wait_label(
        "Preferences changed elsewhere. Latest values loaded; retry if needed.",
        false,
    );
    assert_eq!(store.conversation_preferences(1).unwrap(), newer);
    assert!(!store.conversation_preferences(1).unwrap().marked_unread);
    window.menu("Mark as unread locally");
    window.wait_label("Unread  1", true);
    let saved = store.conversation_preferences(1).unwrap();
    assert_eq!(saved.revision, newer.revision + 1);
    assert!(saved.muted && saved.marked_unread);
    assert_eq!(store.draft(1).unwrap(), draft);
}
