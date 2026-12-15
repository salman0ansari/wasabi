use super::*;
use std::{
    ffi::OsStr,
    os::unix::fs::symlink,
    process::Command,
    sync::{Arc, Barrier},
};
use tempfile::TempDir;

fn fixture() -> (TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut repo = Store::open(&root.path().join("fixture")).unwrap();
    repo.put_conversation(1, "One").unwrap();
    repo.put_conversation(2, "Two").unwrap();
    (root, repo)
}

fn cmd<'a>(key: &'a str, body: &'a str) -> SendText<'a> {
    SendText {
        conversation: 1,
        request_key: key,
        text: body,
        reply_to: None,
        now_ms: 1,
    }
}

#[test]
fn staged_message_and_outbox_share_one_transaction() {
    let (_profile, mut repo) = fixture();
    repo.conn
        .execute_batch(
            "CREATE TEMP TRIGGER fault BEFORE INSERT ON outbox
         BEGIN SELECT RAISE(ABORT,'synthetic staging failure'); END;",
        )
        .unwrap();
    assert!(repo.enqueue_text(cmd("test", "example")).is_err());
    assert_eq!(
        repo.conn
            .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    repo.conn.execute_batch("DROP TRIGGER fault").unwrap();
    let id = repo.enqueue_text(cmd("test", "example")).unwrap();
    let only = repo.page(1, None, 10).unwrap();
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].id, id);
    assert_eq!(only[0].delivery, Delivery::Queued);
}

#[test]
fn duplicate_submission_is_idempotent_across_reopen_and_outcomes() {
    let (root, mut repo) = fixture();
    let first = cmd("sequence-1", " café \nReply ");
    let id = repo.enqueue_text(first).unwrap();
    let claim = repo.claim_next(2, 5).unwrap().unwrap();
    repo.finish(claim.token, Outcome::Confirmed, 3).unwrap();
    drop(repo);
    let mut repo = Store::open(&root.path().join("fixture")).unwrap();
    assert_eq!(
        repo.enqueue_text(SendText { now_ms: 9, ..first }).unwrap(),
        id
    );
    assert!(matches!(
        repo.enqueue_text(cmd(first.request_key, "different")),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        repo.enqueue_text(SendText {
            conversation: 2,
            ..first
        }),
        Err(Error::Conflict)
    ));
    assert!(repo.claim_next(10, 10).unwrap().is_none());
    let only = repo.page(1, None, 10).unwrap();
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].delivery, Delivery::Confirmed);
    assert_eq!(only[0].body, first.text);
    assert!(!format!("{:?}", only[0]).contains("café"));
}

#[test]
fn references_are_conversation_scoped_and_pagination_is_stable() {
    let (_profile, mut repo) = fixture();
    let first = repo.enqueue_text(cmd("a", "a")).unwrap();
    let second = repo
        .enqueue_text(SendText {
            reply_to: Some(first),
            ..cmd("b", "a reply")
        })
        .unwrap();
    let third = repo.enqueue_text(cmd("c", "c")).unwrap();
    assert!(matches!(
        repo.enqueue_text(SendText {
            conversation: 2,
            reply_to: Some(first),
            ..cmd("d", "other chat")
        }),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        repo.enqueue_text(SendText {
            conversation: 3,
            ..cmd("e", "no chat")
        }),
        Err(Error::MissingReference)
    ));
    let latest = repo.page(1, None, 2).unwrap();
    assert_eq!(
        latest.iter().map(|m| m.id).collect::<Vec<_>>(),
        [third, second]
    );
    assert_eq!(latest[1].reply_to, Some(first));
    assert_eq!(repo.page(1, Some(second), 2).unwrap()[0].id, first);
    assert!(repo.page(2, None, 2).unwrap().is_empty());
    assert!(matches!(repo.page(1, None, 0), Err(Error::Invalid(_))));
    assert!(matches!(repo.page(1, None, 201), Err(Error::Invalid(_))));
}

#[test]
fn invalid_values_do_not_create_records() {
    let (_profile, mut repo) = fixture();
    for command in [
        cmd("", "valid"),
        cmd("space in key", "valid"),
        cmd("a", "\n "),
        cmd("nul", "do\0not truncate"),
        SendText {
            now_ms: -1,
            ..cmd("t", "valid")
        },
        SendText {
            reply_to: Some(0),
            ..cmd("z", "valid")
        },
    ] {
        assert!(matches!(repo.enqueue_text(command), Err(Error::Invalid(_))));
    }
    assert!(matches!(
        repo.enqueue_text(cmd("oversized", &"x".repeat(16_385))),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        repo.claim_next(i64::MAX, 1),
        Err(Error::Invalid(_))
    ));
    assert!(repo.page(1, None, 20).unwrap().is_empty());
}

#[test]
fn scheduled_retry_does_not_overtake_and_old_lease_cannot_finish() {
    let (_profile, mut repo) = fixture();
    let first = repo.enqueue_text(cmd("a", "1")).unwrap();
    let second = repo.enqueue_text(cmd("b", "2")).unwrap();
    let other = repo
        .enqueue_text(SendText {
            conversation: 2,
            ..cmd("c", "other")
        })
        .unwrap();
    let attempt = repo.claim_next(2, 20).unwrap().unwrap();
    assert_eq!(attempt.message.id, first);
    assert!(matches!(
        repo.finish(attempt.token, Outcome::Confirmed, 1),
        Err(Error::StaleLease)
    ));
    assert!(matches!(
        repo.finish(attempt.token, Outcome::NotSentRetryAt(3), 3),
        Err(Error::Invalid(_))
    ));
    repo.finish(attempt.token, Outcome::NotSentRetryAt(12), 3)
        .unwrap();
    let available = repo.claim_next(4, 5).unwrap().unwrap();
    assert_eq!(available.message.id, other);
    repo.finish(available.token, Outcome::Rejected, 5).unwrap();
    assert!(repo.claim_next(11, 5).unwrap().is_none());
    let retry = repo.claim_next(12, 5).unwrap().unwrap();
    assert_eq!(retry.message.id, first);
    assert!(matches!(
        repo.finish(attempt.token, Outcome::Confirmed, 13),
        Err(Error::StaleLease)
    ));
    repo.finish(retry.token, Outcome::Confirmed, 13).unwrap();
    assert_eq!(repo.claim_next(14, 5).unwrap().unwrap().message.id, second);
}

#[test]
fn timeout_is_ambiguous_and_requires_reconciliation_not_replay() {
    let (root, mut repo) = fixture();
    let first = repo.enqueue_text(cmd("a", "1")).unwrap();
    let second = repo.enqueue_text(cmd("b", "2")).unwrap();
    let lost = repo.claim_next(2, 8).unwrap().unwrap();
    drop(repo);
    let mut repo = Store::open(&root.path().join("fixture")).unwrap();
    assert!(matches!(
        repo.finish(lost.token, Outcome::Confirmed, 10),
        Err(Error::StaleLease)
    ));
    assert!(repo.claim_next(10, 8).unwrap().is_none());
    assert_eq!(
        repo.page(1, None, 2).unwrap()[1].delivery,
        Delivery::Uncertain
    );
    assert!(matches!(
        repo.reconcile(second, Reconciled::AcceptanceConfirmed, 11),
        Err(Error::NotUncertain)
    ));
    repo.reconcile(first, Reconciled::AcceptanceConfirmed, 12)
        .unwrap();
    assert_eq!(repo.claim_next(13, 8).unwrap().unwrap().message.id, second);
    assert_eq!(
        repo.page(1, None, 2).unwrap()[1].delivery,
        Delivery::Confirmed
    );
}

#[test]
fn ambiguous_result_needs_proven_non_acceptance_before_retry() {
    let (_profile, mut repo) = fixture();
    let id = repo.enqueue_text(cmd("a", "one")).unwrap();
    let lease = repo.claim_next(2, 10).unwrap().unwrap();
    repo.finish(lease.token, Outcome::Uncertain, 3).unwrap();
    assert!(repo.claim_next(4, 5).unwrap().is_none());
    repo.reconcile(id, Reconciled::NonAcceptanceConfirmed, 4)
        .unwrap();
    assert_eq!(repo.claim_next(4, 5).unwrap().unwrap().message.id, id);
    assert_eq!(repo.page(1, None, 10).unwrap().len(), 1);
}

#[test]
fn lease_token_is_not_valid_against_another_profile() {
    let (_left_path, mut left) = fixture();
    let (_right_path, mut right) = fixture();
    left.enqueue_text(cmd("key", "left")).unwrap();
    right.enqueue_text(cmd("key", "right")).unwrap();
    let l = left.claim_next(2, 10).unwrap().unwrap();
    let r = right.claim_next(2, 10).unwrap().unwrap();
    assert_eq!(l.message.id, r.message.id);
    assert!(matches!(
        right.finish(l.token, Outcome::Confirmed, 3),
        Err(Error::StaleLease)
    ));
    assert_eq!(
        right.page(1, None, 1).unwrap()[0].delivery,
        Delivery::Leased
    );
    right.finish(r.token, Outcome::Confirmed, 3).unwrap();
}

#[test]
fn competing_connections_stage_and_claim_exactly_once() {
    let (root, repo) = fixture();
    let profile = root.path().join("fixture");
    let barrier = Arc::new(Barrier::new(4));
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let barrier = Arc::clone(&barrier);
            let profile = profile.clone();
            std::thread::spawn(move || {
                let mut repo = Store::open(&profile).unwrap();
                barrier.wait();
                let id = repo.enqueue_text(cmd("same-key", "same body")).unwrap();
                let claim = repo.claim_next(2, 5).unwrap();
                (id, claim.map(|claim| claim.message.id))
            })
        })
        .collect();
    let calls: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert!(calls.iter().all(|(id, _)| *id == calls[0].0));
    assert_eq!(calls.iter().filter(|(_, lease)| lease.is_some()).count(), 1);
    assert_eq!(repo.page(1, None, 100).unwrap().len(), 1);
}

#[test]
fn unknown_version_and_other_databases_are_not_modified() {
    let (root, repo) = fixture();
    let profile = root.path().join("fixture");
    let path = profile.join(NAME);
    repo.conn.pragma_update(None, "user_version", 92).unwrap();
    drop(repo);
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        Store::open(&profile),
        Err(Error::UnsupportedVersion(92))
    ));
    assert_eq!(fs::read(&path).unwrap(), before);

    let other = root.path().join("other");
    let path = private_profile(&other).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute("CREATE TABLE unrelated(example TEXT)", [])
        .unwrap();
    drop(db);
    let before = fs::read(&path).unwrap();
    assert!(matches!(Store::open(&other), Err(Error::ForeignDatabase)));
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn world_readable_or_symlink_paths_refused() {
    let (root, repo) = fixture();
    let profile = root.path().join("fixture");
    let db = profile.join(NAME);
    drop(repo);
    assert_eq!(fs::metadata(&db).unwrap().permissions().mode() & 0o077, 0);
    fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();
    let before = fs::read(&db).unwrap();
    assert!(matches!(Store::open(&profile), Err(Error::Invalid(_))));
    let link = root.path().join("link");
    symlink(&profile, &link).unwrap();
    assert!(matches!(Store::open(&link), Err(Error::Invalid(_))));
    let other = root.path().join("other");
    DirBuilder::new().mode(0o700).create(&other).unwrap();
    symlink(&db, other.join(NAME)).unwrap();
    assert!(matches!(Store::open(&other), Err(Error::Invalid(_))));
    assert_eq!(fs::read(&db).unwrap(), before);
}

const CRASH: &str = "WASABI_ISOLATED_TEST_CRASH_PROFILE";

#[test]
fn abruptly_exited_writer_recovers_without_duplicates_or_replay() {
    let (root, mut repo) = fixture();
    let profile = root.path().join("fixture");
    let id = repo
        .enqueue_text(cmd("accepted-locally", "staged"))
        .unwrap();
    drop(repo);
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::crash_worker_process", "--ignored"])
        .env(CRASH, &profile)
        .output()
        .unwrap()
        .status;
    assert_eq!(status.code(), Some(73));
    let mut recovered = Store::open(&profile).unwrap();
    assert!(recovered.claim_next(49, 10).unwrap().is_none());
    assert!(recovered.claim_next(50, 10).unwrap().is_none());
    let timeline = recovered.page(1, None, 20).unwrap();
    assert_eq!(timeline.len(), 1);
    assert_eq!(timeline[0].id, id);
    assert_eq!(timeline[0].delivery, Delivery::Uncertain);
    assert_eq!(
        recovered
            .enqueue_text(cmd("accepted-locally", "staged"))
            .unwrap(),
        id
    );
}

#[test]
#[ignore = "invoked in an isolated child process by the abrupt-exit test"]
fn crash_worker_process() {
    let profile = std::env::var_os(CRASH).expect("isolated fixture");
    let profile = Path::new(&profile);
    assert_eq!(profile.file_name(), Some(OsStr::new("fixture")));
    let mut repo = Store::open(profile).unwrap();
    let claim = repo.claim_next(40, 10).unwrap().unwrap();
    let tx = repo
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    tx.execute(
        "UPDATE outbox SET phase=4,deadline_ms=NULL,leased_ms=NULL WHERE message_id=?1",
        [claim.message.id],
    )
    .unwrap();
    // The pending SQL transaction never commits and no destructors run.
    std::process::exit(73);
}
