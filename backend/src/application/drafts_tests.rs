use super::*;
use crate::Delivery;
use crate::application::{CAPACITY, Error, channel, sync_channel};
use std::time::Duration;

fn fixture() -> (tempfile::TempDir, LocalApplication) {
    let root = tempfile::tempdir().unwrap();
    let app = LocalApplication::start(root.path().join("app-drafts")).unwrap();
    app.track_conversation(1, "Draft actor fixture")
        .unwrap()
        .wait()
        .unwrap();
    (root, app)
}
fn save(app: &LocalApplication, expected: DraftVersion, text: &str) -> Draft {
    let DraftOutcome::Applied(draft) = app
        .save_draft(expected, text, None)
        .unwrap()
        .wait()
        .unwrap()
    else {
        panic!("fixture save did not apply");
    };
    draft
}

#[test]
fn dropped_accepted_response_drains_and_replay_keeps_the_later_draft() {
    let (root, app) = fixture();
    let draft = save(
        &app,
        app.draft(1).unwrap().wait().unwrap().version,
        "one queued fixture",
    );
    let cmd = EnqueueDraft {
        version: draft.version,
        request_key: "actor-commit",
        now_ms: 17,
    };
    let (resume, hold) = channel();
    let (reached, blocked) = sync_channel(1);
    app.commands
        .as_ref()
        .unwrap()
        .send(Command::Hold(hold, reached))
        .unwrap();
    blocked.recv_timeout(Duration::from_secs(1)).unwrap();
    let consume = app.enqueue_draft(cmd).unwrap();
    assert!(consume.poll().is_none());
    drop(consume);
    let stale = app
        .save_draft(draft.version, "stale queued edit", None)
        .unwrap();
    resume.send(()).unwrap();
    let DraftOutcome::Refresh(cleared) = stale.wait().unwrap() else {
        panic!("expected CAS refresh")
    };
    assert!(cleared.text.is_empty());
    assert_eq!(cleared.version.revision(), draft.version.revision() + 1);
    let later = save(&app, cleared.version, "newer draft");
    app.close().unwrap();
    let app = LocalApplication::start(root.path().join("app-drafts")).unwrap();
    let page = app.page(1, None, 10).unwrap().wait().unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(
        (page[0].body.as_str(), page[0].delivery),
        ("one queued fixture", Delivery::Queued)
    );
    assert_eq!(
        app.enqueue_draft(cmd).unwrap().wait().unwrap(),
        DraftOutcome::Applied(page[0].id)
    );
    assert_eq!(app.draft(1).unwrap().wait().unwrap(), later);
}

#[test]
fn oversized_input_rejected_before_copy_and_full_queue_never_accepts_it() {
    let (root, app) = fixture();
    let draft = save(
        &app,
        app.draft(1).unwrap().wait().unwrap().version,
        "draft stays",
    );
    let cmd = EnqueueDraft {
        version: draft.version,
        request_key: "not-accepted",
        now_ms: 18,
    };
    let (resume, hold) = channel();
    let (reached, blocked) = sync_channel(1);
    app.commands
        .as_ref()
        .unwrap()
        .send(Command::Hold(hold, reached))
        .unwrap();
    blocked.recv_timeout(Duration::from_secs(1)).unwrap();
    for _ in 0..CAPACITY {
        drop(app.draft(1).unwrap());
    }
    assert!(matches!(
        app.save_draft(draft.version, &"é".repeat(8193), None),
        Err(Error::Local(StoreError::Invalid("draft text or quote")))
    ));
    assert!(matches!(
        app.enqueue_draft(EnqueueDraft {
            request_key: &"x".repeat(97),
            ..cmd
        }),
        Err(Error::Local(StoreError::Invalid("request key")))
    ));
    assert!(matches!(app.enqueue_draft(cmd), Err(Error::QueueFull)));
    assert!(matches!(
        app.save_draft(draft.version, "valid but full", None),
        Err(Error::QueueFull)
    ));
    resume.send(()).unwrap();
    app.close().unwrap();
    let app = LocalApplication::start(root.path().join("app-drafts")).unwrap();
    assert_eq!(app.draft(1).unwrap().wait().unwrap(), draft);
    assert!(app.page(1, None, 10).unwrap().wait().unwrap().is_empty());
    assert!(matches!(
        app.enqueue_draft(cmd).unwrap().wait().unwrap(),
        DraftOutcome::Applied(_)
    ));
}
