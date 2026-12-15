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
