use eframe::egui::{Key, Modifiers};
use wasabi_backend::{
    SendText, Store,
    application::PreferenceResult,
    groups::FixtureActorId,
    inbox_state::{Change, Filter},
    local_chats::CreateLocalChat,
};

use super::super::archive::tests::Window;
use super::DurableText;
use crate::shell::Studio;

fn action(store: &mut Store, chat: i64, change: Change) {
    let revision = store.conversation_preferences(chat).unwrap().revision;
    store.update_conversation(chat, revision, change).unwrap();
}

fn message(store: &mut Store, chat: i64, key: &str, text: &str) -> i64 {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text,
            reply_to: None,
            now_ms: chat,
        })
        .unwrap()
}

#[test]
fn local_menu_changes_are_independent_of_pin_and_archive_and_keep_the_active_draft() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("local");
    drop(Studio::open_durable(&path).unwrap());
    let mut store = Store::open(&path).unwrap();
    action(&mut store, 1, Change::Pin(true));
    let quote = message(&mut store, 1, "draft-target", "A saved target");
    let draft = store
        .save_draft(
            store.draft(1).unwrap().version,
            "Keep this local draft",
            Some(quote),
        )
        .unwrap();

    let mut window = Window::open(&path, false);
    window.click("Favourites", true);
    window.wait_label("No Favourites yet", true);
    assert!(window.text("Mira Kapoor", true).is_none());
    window.menu("Add to Favourites");
    window.wait_label("Mira Kapoor", true);
    assert!(store.conversation_preferences(1).unwrap().favourite);
    assert_eq!(window.app.model.active, 1);
    assert_eq!(window.app.model.selected().draft, draft.text);
    drop(window);

    let mut window = Window::open(&path, true);
    window.click("Favourites", true);
    window.wait_label("Mira Kapoor", true);
    window.menu("Archive locally");
    window.wait_label("No Favourites yet", true);
    let saved = store.conversation_preferences(1).unwrap();
    assert!(saved.archived && saved.favourite && saved.pinned);
    assert_eq!(window.app.model.active, 1);
    window.click("Back to chats", true);
    window.click("Archived", true);
    window.wait_label("Mira Kapoor", true);
    window.menu("Restore to chats");
    window.wait_label("No archived chats", true);
    window.click("Back to chats", true);
    window.click("Favourites", true);
    window.wait_label("Mira Kapoor", true);
    window.menu("Remove from Favourites");
    window.wait_label("No Favourites yet", true);
    let saved = store.conversation_preferences(1).unwrap();
    assert!(!saved.favourite && !saved.archived && saved.pinned);
    assert_eq!(window.app.model.active, 1);
    assert_eq!(window.app.model.selected().draft, draft.text);
    assert_eq!(store.draft(1).unwrap(), draft);
}

#[test]
fn second_favourites_page_hydrates_exact_group_and_global_search_exits_the_tray() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("local");
    drop(Studio::open_durable(&path).unwrap());
    let mut store = Store::open(&path).unwrap();
    let group = store
        .create_allocated_fixture_group("Old favourite room", FixtureActorId::new(1).unwrap())
        .unwrap()
        .conversation();
    let group_row = message(&mut store, group, "old-group", "Only in the old room");
    action(&mut store, group, Change::Favourite(true));
    let ordinary = message(&mut store, 1, "ordinary", "Silver beacon in ordinary Inbox");
    for i in 1..=50u128 {
        if i <= 34 {
            let direct = store
                .create_local_chat(CreateLocalChat {
                    request_key: i.to_be_bytes(),
                    label: &format!("New favourite {i}"),
                })
                .unwrap();
            message(
                &mut store,
                direct.id,
                &format!("direct-{i}"),
                "Newer message",
            );
            action(&mut store, direct.id, Change::Favourite(true));
        }
        let other = store
            .create_allocated_fixture_group(
                &format!("Other room {i}"),
                FixtureActorId::new(1).unwrap(),
            )
            .unwrap()
            .conversation();
        message(
            &mut store,
            other,
            &format!("group-{i}"),
            "Newer unrelated group message",
        );
    }
    assert!(
        !store
            .list_conversations(Filter::Favourites, None, 32)
            .unwrap()
            .rows
            .iter()
            .any(|row| row.id == group)
    );
    let mut window = Window::open(&path, true);
    window.click("Favourites", true);
    window.wait_label("Load more Favourites", true);
    assert!(
        !window
            .app
            .model
            .chats
            .iter()
            .any(|chat| chat.id == group as u64)
    );
    window.click("Load more Favourites", true);
    window.wait_until(|w| w.app.model.chats.iter().any(|chat| chat.id == group as u64));
    window.key(Key::Tab, Modifiers::CTRL | Modifiers::SHIFT);
    window.wait_until(|w| {
        w.app
            .model
            .selected()
            .messages
            .iter()
            .any(|row| row.id == group_row as u64)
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

    window.key(Key::K, Modifiers::COMMAND);
    window.type_text("Silver beacon");
    window.wait_label("Messages · 1", true);
    assert!(window.text("Search all chats", true).is_none());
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
            .any(|row| row.id == ordinary as u64)
    );
}

#[test]
fn closed_tray_drops_ready_obsolete_page_after_a_membership_revision() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("local");
    drop(Studio::open_durable(&path).unwrap());
    let mut store = Store::open(&path).unwrap();
    action(&mut store, 1, Change::Favourite(true));

    let (mut view, mut model) = DurableText::open(&path).unwrap();
    view.select_favourites_tray(true);
    view.request_favourites_page();
    let version = store.conversation_preferences(1).unwrap().revision;
    let PreferenceResult::Applied(saved) = view
        .app
        .update_conversation(1, version, Change::Favourite(false))
        .unwrap()
        .wait()
        .unwrap()
    else {
        panic!("test change must be accepted");
    };
    let current = view.app.conversation_summary(1).unwrap().wait().unwrap();
    assert_eq!(saved, current.preferences);
    view.controls.apply_chat_summary(&mut model, &current);
    view.select_favourites_tray(false);
    model.select(2);
    assert!(!view.poll_favourites(&mut model));
    assert_eq!(model.active, 2);
    assert!(view.favourites_order().is_empty());
}
