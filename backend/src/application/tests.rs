use super::*;
use crate::Delivery;
use std::time::{Duration, Instant};

fn one<'a>(key: &'a str, text: &'a str) -> SendText<'a> {
    SendText {
        conversation: 1,
        request_key: key,
        text,
        reply_to: None,
        now_ms: 3,
    }
}

#[test]
fn pending_command_ticket_does_not_block_and_ack_means_durable() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("app-profile");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "Fixture")
        .unwrap()
        .wait()
        .unwrap();
    let (resume, hold) = channel();
    let (reached, reached_rx) = sync_channel(1);
    app.commands
        .as_ref()
        .unwrap()
        .send(Command::Hold(hold, reached))
        .unwrap();
    reached_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let pending = app.stage_text(one("key", "fixture")).unwrap();
    assert!(pending.poll().is_none());
    resume.send(()).unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    let id = loop {
        if let Some(id) = pending.poll() {
            break id.unwrap();
        }
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(1));
    };
    app.close().unwrap();
    let app = LocalApplication::start(path).unwrap();
    let page = app.page(1, None, 20).unwrap().wait().unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, id);
    assert_eq!(page[0].delivery, Delivery::Queued);
}

#[test]
fn full_queue_refuses_extra_commands_without_dropping_accepted_work() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("drain-profile");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "Fixture")
        .unwrap()
        .wait()
        .unwrap();
    let (resume, hold) = channel();
    let (reached, reached_rx) = sync_channel(1);
    app.commands
        .as_ref()
        .unwrap()
        .send(Command::Hold(hold, reached))
        .unwrap();
    reached_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    for i in 0..CAPACITY {
        // The UI drops each ticket (e.g. switches chats).
        drop(app.stage_text(one(&format!("key-{i}"), "fixture")).unwrap());
    }
    assert!(matches!(
        app.stage_text(one("not-accepted", "fixture")),
        Err(Error::QueueFull)
    ));
    resume.send(()).unwrap();
    app.close().unwrap();
    let app = LocalApplication::start(path).unwrap();
    let page = app.page(1, None, 200).unwrap().wait().unwrap();
    assert_eq!(page.len(), CAPACITY);
    assert_eq!(
        app.stage_text(one("not-accepted", "fixture"))
            .unwrap()
            .wait()
            .unwrap(),
        page[0].id + 1
    );
}

#[test]
fn invalid_data_has_no_storage_effect_and_ticket_orders_requests() {
    let temp = tempfile::tempdir().unwrap();
    let app = LocalApplication::start(temp.path().join("checks")).unwrap();
    assert!(matches!(
        app.stage_text(one("oversize", &"a".repeat(16_385))),
        Err(Error::Local(StoreError::Invalid(_)))
    ));
    let invalid = app.stage_text(one("needs-chat", "valid")).unwrap().wait();
    assert!(matches!(
        invalid,
        Err(Error::Local(StoreError::MissingReference))
    ));
    let chat = app.track_conversation(1, "Fixture").unwrap();
    let send = app.stage_text(one("needs-chat", "valid")).unwrap();
    let page = app.page(1, None, 200).unwrap();
    chat.wait().unwrap();
    let id = send.wait().unwrap();
    assert_eq!(page.wait().unwrap().as_slice()[0].id, id);
    assert_eq!(
        app.stage_text(one("needs-chat", "valid"))
            .unwrap()
            .wait()
            .unwrap(),
        id
    );
    app.close().unwrap();
}

#[test]
fn refused_startup_returns_error_to_caller() {
    assert!(matches!(
        LocalApplication::start(PathBuf::from("relative-path")),
        Err(Error::Local(StoreError::Invalid(_)))
    ));
}

fn search(query: &str, chat: ConversationId) -> SearchText<'_> {
    SearchText {
        query,
        conversation: Some(chat),
        before: None,
        limit: 1,
    }
}

#[test]
fn search_and_context_are_independent_bounded_tickets_on_a_held_worker() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("search-profile");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "Fixture A")
        .unwrap()
        .wait()
        .unwrap();
    app.track_conversation(2, "Fixture B")
        .unwrap()
        .wait()
        .unwrap();
    let first = app
        .stage_text(one("one", "Café beacon first"))
        .unwrap()
        .wait()
        .unwrap();
    let other = app
        .stage_text(SendText {
            conversation: 2,
            ..one("other", "Café beacon in other chat")
        })
        .unwrap()
        .wait()
        .unwrap();
    let last = app
        .stage_text(one("last", "Café beacon latest"))
        .unwrap()
        .wait()
        .unwrap();

    let (resume, hold) = channel();
    let (reached, reached_rx) = sync_channel(1);
    app.commands
        .as_ref()
        .unwrap()
        .send(Command::Hold(hold, reached))
        .unwrap();
    reached_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let mut mutable_query = String::from("CAFE beacon");
    let newest = app.search_messages(search(&mutable_query, 1)).unwrap();
    mutable_query.replace_range(.., "different");
    let exact = app.context_around(1, first, 1).unwrap();
    let wrong_scope = app.context_around(1, other, 1).unwrap();
    let scoped_other = app.search_messages(search("cafe beacon", 2)).unwrap();
    let vanished_query = app.search_messages(search(&mutable_query, 1)).unwrap();
    assert!(newest.poll().is_none());
    assert!(exact.poll().is_none());
    assert!(scoped_other.poll().is_none());
    drop(vanished_query);
    resume.send(()).unwrap();

    let page = newest.wait().unwrap();
    assert_eq!(page.rows[0].id, last);
    assert_eq!(page.next_before, Some(last));
    let context = exact.wait().unwrap();
    assert_eq!(context.anchor, first);
    assert_eq!(
        context.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [first, last]
    );
    assert!(matches!(
        wrong_scope.wait(),
        Err(Error::Local(StoreError::MissingReference))
    ));
    let other_page = scoped_other.wait().unwrap();
    assert_eq!(other_page.rows[0].id, other);
    assert_eq!(other_page.next_before, None);
    let older = app
        .search_messages(SearchText {
            before: page.next_before,
            ..search("CAFE beacon", 1)
        })
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(older.rows[0].id, first);
    assert_eq!(older.next_before, None);
    app.close().unwrap();
    let reopened = LocalApplication::start(path).unwrap();
    assert_eq!(
        reopened
            .context_around(1, first, 1)
            .unwrap()
            .wait()
            .unwrap(),
        context
    );
}

#[test]
fn invalid_search_and_context_are_rejected_before_queueing_and_a_full_queue_never_blocks() {
    let temp = tempfile::tempdir().unwrap();
    let app = LocalApplication::start(temp.path().join("bounded-query")).unwrap();
    app.track_conversation(1, "Fixture")
        .unwrap()
        .wait()
        .unwrap();
    let first = app
        .stage_text(one("first", "fixture"))
        .unwrap()
        .wait()
        .unwrap();

    let (resume, hold) = channel();
    let (reached, reached_rx) = sync_channel(1);
    app.commands
        .as_ref()
        .unwrap()
        .send(Command::Hold(hold, reached))
        .unwrap();
    reached_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let pending = app.search_messages(search("fixture", 1)).unwrap();
    let context = app.context_around(1, first, 0).unwrap();
    for _ in 2..CAPACITY {
        drop(app.search_messages(search("fixture", 1)).unwrap());
    }
    assert!(pending.poll().is_none());
    assert!(context.poll().is_none());
    assert!(matches!(
        app.search_messages(search("fixture", 1)),
        Err(Error::QueueFull)
    ));
    assert!(matches!(
        app.context_around(1, first, 0),
        Err(Error::QueueFull)
    ));
    for invalid in ["x".repeat(513), "a ".repeat(17), "nul\0query".into()] {
        assert!(matches!(
            app.search_messages(search(&invalid, 1)),
            Err(Error::Local(StoreError::Invalid(_)))
        ));
    }
    for bad in [
        SearchText {
            limit: 101,
            ..search("fixture", 1)
        },
        SearchText {
            before: Some(0),
            ..search("fixture", 1)
        },
        search("fixture", 0),
    ] {
        assert!(matches!(
            app.search_messages(bad),
            Err(Error::Local(StoreError::Invalid(_)))
        ));
    }
    assert!(matches!(
        app.context_around(1, first, 101),
        Err(Error::Local(StoreError::Invalid(_)))
    ));
    resume.send(()).unwrap();
    assert_eq!(pending.wait().unwrap().rows[0].id, first);
    assert_eq!(context.wait().unwrap().anchor, first);
    app.close().unwrap();
}
