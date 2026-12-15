use super::*;
use crate::{
    SendText,
    application::{CAPACITY, Error, channel, sync_channel},
};
use std::time::Duration;

#[test]
fn matched_actor_commands_are_bounded_and_an_accepted_star_drains_on_close() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "Fixture")
        .unwrap()
        .wait()
        .unwrap();
    app.track_conversation(2, "Another fixture")
        .unwrap()
        .wait()
        .unwrap();
    let message = app
        .stage_text(SendText {
            conversation: 1,
            request_key: "actor-star",
            text: "Synthetic fixture",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap()
        .wait()
        .unwrap();
    let initial = app.message_star(1, message).unwrap().wait().unwrap();
    assert!(matches!(
        app.message_star(2, message).unwrap().wait(),
        Err(Error::Local(crate::Error::MissingReference))
    ));

    let (resume, pause) = channel();
    let (started, reached) = sync_channel(1);
    app.commands
        .as_ref()
        .unwrap()
        .send(Command::Hold(pause, started))
        .unwrap();
    reached.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(matches!(
        app.message_star(1, 0),
        Err(Error::Local(crate::Error::Invalid(_)))
    ));
    assert!(matches!(
        app.starred_messages(StarScope::All, None, 101),
        Err(Error::Local(crate::Error::Invalid(_)))
    ));
    let applied = app.set_message_star(initial.version, true).unwrap();
    assert!(applied.poll().is_none());
    drop(applied);
    let stale_same_value = app.set_message_star(initial.version, true).unwrap();
    let page_after_write = app.starred_messages(StarScope::All, None, 1).unwrap();
    for _ in 3..CAPACITY {
        drop(app.message_star(1, message).unwrap());
    }
    assert!(matches!(
        app.set_message_star(initial.version, false),
        Err(Error::QueueFull)
    ));
    resume.send(()).unwrap();
    app.close().unwrap();

    let app = LocalApplication::start(path).unwrap();
    let current = app.message_star(1, message).unwrap().wait().unwrap();
    assert!(current.starred);
    assert_eq!(current.version.revision(), 1);
    assert_eq!(
        stale_same_value.wait().unwrap(),
        StarOutcome::Refresh(current)
    );
    assert_eq!(page_after_write.wait().unwrap().rows, [current]);
    assert!(
        app.starred_messages(StarScope::Conversation(2), None, 1)
            .unwrap()
            .wait()
            .unwrap()
            .rows
            .is_empty()
    );
    app.close().unwrap();
}
