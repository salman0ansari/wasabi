//! Public-API acceptance only. The child process gets a synthetic HOME and
//! profile root. The delivery script cannot contact a host or see message text.

use std::{env, fs, path::Path, process::Command};
use wasabi_backend::{
    ConversationId, Delivery, Error, InboundReceipt, InboundText, MessageId, SearchText, SendText,
    Store,
    application::{Error as WorkerError, LocalApplication},
    delivery_driver::{FixtureSink, FixtureStep, Tick, tick},
    receipts::{
        FixtureEnrollment, FixtureObservation, FixtureReceiptCounts, FixtureReceiptError,
        FixtureReceiptScope, FixtureReceiptView, FixtureRecipientId, FixtureUpdate,
    },
};

const A: ConversationId = 1;
const B: ConversationId = 2;
const BODY: &str = "Café lantern meeting before dawn";
const REPLY: &str = "Café lantern confirmed in a synthetic reply";

fn compose<'a>(chat: ConversationId, key: &'a str, text: &'a str) -> SendText<'a> {
    SendText {
        conversation: chat,
        request_key: key,
        text,
        reply_to: None,
        now_ms: 10,
    }
}

fn search(chat: Option<ConversationId>, before: Option<MessageId>) -> SearchText<'static> {
    SearchText {
        query: "CAFE lantern",
        conversation: chat,
        before,
        limit: 1,
    }
}

fn phase(id: MessageId, delivery: Delivery) -> Tick {
    Tick::Settled {
        message: id,
        delivery,
    }
}

fn scope(chat: ConversationId, message: MessageId) -> FixtureReceiptScope {
    FixtureReceiptScope {
        conversation: chat,
        message,
    }
}

fn run_fixture(root: &Path) {
    let primary = root.join("primary");
    let secondary = root.join("secondary");
    assert!(
        !primary.exists() && !secondary.exists(),
        "fresh isolated fixture required"
    );

    let actor = LocalApplication::start(primary.clone()).unwrap();
    actor
        .track_conversation(A, "Fictional A")
        .unwrap()
        .wait()
        .unwrap();
    actor
        .track_conversation(B, "Fictional B")
        .unwrap()
        .wait()
        .unwrap();
    let queued = actor
        .stage_text(compose(A, "send", BODY))
        .unwrap()
        .wait()
        .unwrap();
    let queued_page = actor.page(A, None, 20).unwrap().wait().unwrap();
    assert_eq!(queued_page.len(), 1);
    assert_eq!(queued_page[0].id, queued);
    assert_eq!(queued_page[0].delivery, Delivery::Queued);
    actor.close().unwrap();

    // Acknowledged compose is durable, and an exact resend after reopening is
    // an idempotent local request, not a second delivery.
    let actor = LocalApplication::start(primary.clone()).unwrap();
    assert_eq!(
        actor
            .stage_text(SendText {
                now_ms: 999,
                ..compose(A, "send", BODY)
            })
            .unwrap()
            .wait()
            .unwrap(),
        queued
    );
    assert!(matches!(
        actor
            .stage_text(compose(A, "send", "Different fixture"))
            .unwrap()
            .wait(),
        Err(WorkerError::Local(Error::Conflict))
    ));
    assert_eq!(
        actor.page(A, None, 20).unwrap().wait().unwrap(),
        queued_page
    );
    let ambiguous = actor
        .stage_text(compose(A, "ambiguous", "Fixture lacking outcome"))
        .unwrap()
        .wait()
        .unwrap();
    let blocked = actor
        .stage_text(compose(A, "blocked", "Second fixture waits"))
        .unwrap()
        .wait()
        .unwrap();
    let independent = actor
        .stage_text(compose(B, "independent", "Café lantern across chats"))
        .unwrap()
        .wait()
        .unwrap();
    actor.close().unwrap();

    // Only the explicitly supplied fixture may settle an outbox row.
    let mut db = Store::open(&primary).unwrap();
    assert_eq!(
        db.fixture_receipts(scope(A, queued)),
        Err(FixtureReceiptError::NotAccepted)
    );
    let mut script = FixtureSink::new(&[
        FixtureStep::Accept,
        FixtureStep::Unknown,
        FixtureStep::Accept,
    ]);
    assert_eq!(
        tick(&mut db, &mut script, 10),
        Ok(phase(queued, Delivery::Confirmed))
    );
    assert_eq!(
        tick(&mut db, &mut script, 10),
        Ok(phase(ambiguous, Delivery::Uncertain))
    );
    assert_eq!(
        tick(&mut db, &mut script, 10),
        Ok(phase(independent, Delivery::Confirmed))
    );
    assert_eq!(script.remaining(), 0);
    drop(db);

    let mut db = Store::open(&primary).unwrap();
    let mut unused_ack = FixtureSink::new(&[FixtureStep::Accept]);
    assert_eq!(tick(&mut db, &mut unused_ack, 60_000), Ok(Tick::Idle));
    assert_eq!(unused_ack.remaining(), 1);
    assert_eq!(
        db.page(A, None, 20)
            .unwrap()
            .iter()
            .map(|row| (row.id, row.delivery))
            .collect::<Vec<_>>(),
        [
            (blocked, Delivery::Queued),
            (ambiguous, Delivery::Uncertain),
            (queued, Delivery::Confirmed)
        ]
    );

    // Inbound quotes exist in the same durable timeline without entering
    // the outbox, and resubmission preserves the original message and cursor.
    let incoming = InboundText {
        stream_key: "fixture-stream",
        sequence: 1,
        event_key: "receive",
        conversation: A,
        text: REPLY,
        reply_to: Some(queued),
        created_ms: 1,
    };
    let InboundReceipt::Applied(received) = db.ingest_text(incoming).unwrap() else {
        panic!("first normalized event should create a receipt");
    };
    assert_eq!(tick(&mut db, &mut unused_ack, 70_000), Ok(Tick::Idle));
    assert_eq!(unused_ack.remaining(), 1);
    assert_eq!(
        db.fixture_receipts(scope(A, received)),
        Err(FixtureReceiptError::NotOutgoing)
    );

    let recipients = [
        FixtureRecipientId::new(11).unwrap(),
        FixtureRecipientId::new(29).unwrap(),
    ];
    let confirmed = scope(A, queued);
    assert_eq!(
        db.fixture_receipts(confirmed),
        Ok(FixtureReceiptView::Untracked)
    );
    assert_eq!(
        db.enroll_receipt_roster(confirmed, &recipients),
        Ok(FixtureEnrollment::Created)
    );
    assert_eq!(
        db.record_fixture_receipt(confirmed, recipients[0], FixtureObservation::Delivered),
        Ok(FixtureUpdate::Advanced)
    );
    assert_eq!(
        db.record_fixture_receipt(confirmed, recipients[1], FixtureObservation::Read),
        Ok(FixtureUpdate::Advanced)
    );
    assert_eq!(
        db.record_fixture_receipt(confirmed, recipients[1], FixtureObservation::Delivered),
        Ok(FixtureUpdate::Stale)
    );
    assert_eq!(
        db.record_fixture_receipt(confirmed, recipients[1], FixtureObservation::Read),
        Ok(FixtureUpdate::Duplicate)
    );
    assert_eq!(
        db.fixture_receipts(scope(B, queued)),
        Err(FixtureReceiptError::MissingMessage)
    );
    assert_eq!(
        db.fixture_receipts(scope(B, independent)),
        Ok(FixtureReceiptView::Untracked)
    );
    drop(db);

    // Reopen both read paths. Enough newer rows push the exact search hit out
    // of even the maximum latest page. Search tokens never affect ID ordering.
    let actor = LocalApplication::start(primary.clone()).unwrap();
    let mut following = None;
    for index in 0..202 {
        let id = actor
            .stage_text(compose(
                A,
                &format!("newer-{index}"),
                "Fictitious newer row",
            ))
            .unwrap()
            .wait()
            .unwrap();
        following.get_or_insert(id);
    }
    assert!(
        !actor
            .page(A, None, 200)
            .unwrap()
            .wait()
            .unwrap()
            .iter()
            .any(|row| row.id == received)
    );
    let global = actor
        .search_messages(search(None, None))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(global.rows[0].id, received);
    // Global search continues into the other chat; the same anchor with an
    // explicit A filter skips that row and finds only A's earlier match.
    let global_older = actor
        .search_messages(search(None, global.next_before))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(global_older.rows[0].id, independent);
    let first_a = actor
        .search_messages(search(Some(A), None))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(first_a.rows[0].id, received);
    assert_eq!(first_a.rows[0].delivery, Delivery::Received);
    assert_eq!(first_a.rows[0].reply_to, Some(queued));
    let older_a = actor
        .search_messages(search(Some(A), first_a.next_before))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(older_a.rows[0].id, queued);
    assert_eq!(older_a.rows[0].delivery, Delivery::Confirmed);
    assert_eq!(older_a.next_before, None);
    let exact = actor
        .context_around(A, received, 1)
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(exact.anchor, received);
    assert_eq!(
        exact.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [blocked, received, following.unwrap()]
    );
    assert!(!format!("{exact:?}").contains(REPLY));
    assert!(matches!(
        actor.context_around(B, received, 1).unwrap().wait(),
        Err(WorkerError::Local(Error::MissingReference))
    ));
    actor.close().unwrap();

    let mut db = Store::open(&primary).unwrap();
    assert_eq!(
        db.ingest_text(incoming).unwrap(),
        InboundReceipt::Replayed(received)
    );
    assert_eq!(db.inbound_cursor(incoming.stream_key).unwrap(), 1);
    assert_eq!(
        db.fixture_receipts(confirmed).unwrap().counts(),
        Some(FixtureReceiptCounts {
            pending: 0,
            delivered_only: 1,
            read: 1,
        })
    );
    assert_eq!(tick(&mut db, &mut unused_ack, 80_000), Ok(Tick::Idle));
    assert_eq!(unused_ack.remaining(), 1);

    // Same local message ID, conversation, and request key in a different
    // profile must not carry over search, receipts, or the inbound cursor.
    let independent_actor = LocalApplication::start(secondary.clone()).unwrap();
    independent_actor
        .track_conversation(A, "Another fictional A")
        .unwrap()
        .wait()
        .unwrap();
    let repeated_id = independent_actor
        .stage_text(compose(A, "send", "Other sandbox profile"))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(repeated_id, queued);
    assert!(
        independent_actor
            .search_messages(search(None, None))
            .unwrap()
            .wait()
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(matches!(
        independent_actor
            .context_around(A, received, 1)
            .unwrap()
            .wait(),
        Err(WorkerError::Local(Error::MissingReference))
    ));
    independent_actor.close().unwrap();
    let mut isolated = Store::open(&secondary).unwrap();
    assert_eq!(isolated.inbound_cursor(incoming.stream_key).unwrap(), 0);
    assert_eq!(
        tick(&mut isolated, &mut unused_ack, 10),
        Ok(phase(repeated_id, Delivery::Confirmed))
    );
    assert_eq!(
        isolated.fixture_receipts(confirmed),
        Ok(FixtureReceiptView::Untracked)
    );
    assert_eq!(
        db.fixture_receipts(confirmed)
            .unwrap()
            .counts()
            .unwrap()
            .read,
        1
    );
}

#[test]
#[ignore = "launched with a private synthetic profile by the offline acceptance test"]
fn local_workflow_fixture_child() {
    let root = env::current_dir().unwrap();
    assert_eq!(
        env::var_os("WASABI_LOCAL_WORKFLOW_CHILD").as_deref(),
        Some(std::ffi::OsStr::new("1"))
    );
    assert_eq!(
        fs::read(root.join("permit-fixture")).unwrap(),
        b"public API test fixture"
    );
    run_fixture(&root);
}

#[test]
fn local_workflow_reopens_and_only_uses_its_explicit_synthetic_profiles() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    fs::write(root.join("permit-fixture"), b"public API test fixture").unwrap();
    let synthetic_home = root.join("home");
    let sentinel = synthetic_home.join(".local/share/wasabi/incumbent.sqlite3");
    fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
    fs::write(&sentinel, b"untouched synthetic incumbent").unwrap();
    let (data, config, cache) = (root.join("data"), root.join("config"), root.join("cache"));
    for directory in [&data, &config, &cache] {
        fs::create_dir(directory).unwrap();
    }
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "local_workflow_fixture_child",
            "--ignored",
            "--nocapture",
        ])
        .env_clear()
        .env("WASABI_LOCAL_WORKFLOW_CHILD", "1")
        .env("HOME", &synthetic_home)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_CACHE_HOME", &cache)
        .env("TMPDIR", root)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains(BODY));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(REPLY));
    assert_eq!(
        fs::read(&sentinel).unwrap(),
        b"untouched synthetic incumbent"
    );
    for directory in [&data, &config, &cache] {
        assert!(fs::read_dir(directory).unwrap().next().is_none());
    }
    for (directory, only) in [
        (synthetic_home.clone(), ".local"),
        (synthetic_home.join(".local"), "share"),
        (synthetic_home.join(".local/share"), "wasabi"),
        (
            synthetic_home.join(".local/share/wasabi"),
            "incumbent.sqlite3",
        ),
    ] {
        let files = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(files, [only]);
    }
    let mut entries = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    entries.sort();
    assert_eq!(
        entries,
        [
            "cache",
            "config",
            "data",
            "home",
            "permit-fixture",
            "primary",
            "secondary"
        ]
    );
    for directory in [root.join("primary"), root.join("secondary")] {
        let entries = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect::<Vec<_>>();
        assert!(
            entries
                .iter()
                .any(|entry| entry.file_name() == "wasabi-backend.sqlite3")
        );
        for entry in entries {
            assert!(matches!(
                entry.file_name().to_str(),
                Some(
                    "wasabi-backend.sqlite3"
                        | "wasabi-backend.sqlite3-wal"
                        | "wasabi-backend.sqlite3-shm"
                )
            ));
            assert!(entry.file_type().unwrap().is_file());
        }
    }
}
