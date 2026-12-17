use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use wasabi_application::outbox::{Outbox, OutboxError};
use wasabi_domain::{
    AccountId, ChatId, ContentId, DirectText, Enqueue, LinkGeneration, Observation, OperationId,
    ProvenRefusal, Scope, State,
};
use wasabi_store::CipherStore;

const KEY: [u8; 32] = [9; 32];
const CANARY: &str = "WASABI_PRIVATE_M0_APP_STORE_ENCRYPTION_CANARY_ba325231bd10";

fn scope() -> Scope {
    Scope {
        account: AccountId::new([1; 16]).unwrap(),
        chat: ChatId::new([2; 16]).unwrap(),
        generation: LinkGeneration::new(1).unwrap(),
    }
}

fn op(n: u8) -> OperationId {
    OperationId::new([n; 16]).unwrap()
}

fn content(n: u8) -> ContentId {
    ContentId::new([n; 16]).unwrap()
}

fn body(value: &str) -> DirectText {
    DirectText::new(value.into()).unwrap()
}

fn private_home() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn create(path: &Path) -> Outbox<CipherStore> {
    let scope = scope();
    Outbox::new(CipherStore::create(path, &KEY, scope.account, scope.generation).unwrap())
}

fn open(path: &Path) -> Outbox<CipherStore> {
    Outbox::new(CipherStore::open(path, &KEY, scope().account).unwrap())
}

fn send(scope: Scope, operation: OperationId, value: &str) -> Enqueue {
    Enqueue {
        scope,
        operation,
        body: body(value),
        draft_revision: None,
    }
}

#[test]
fn requires_the_right_key_owner_private_path_and_exclusive_owner() {
    let dir = private_home();
    let db = dir.path().join("account.db");
    let scope = scope();
    assert!(matches!(
        CipherStore::open(&db, &KEY, scope.account),
        Err(OutboxError::CannotOpen)
    ));
    assert!(!db.exists());
    let mut local = create(&db);
    local.enqueue(send(scope, op(1), CANARY)).unwrap();
    assert!(matches!(
        CipherStore::open(&db, &KEY, scope.account),
        Err(OutboxError::Busy)
    ));
    // Check both the ordinary DB and live sidecars, then again after checkpoint
    // on close. Tests only inspect synthetic files in the private directory.
    check_encrypted_files(dir.path(), true);
    drop(local);
    check_encrypted_files(dir.path(), false);
    assert!(matches!(
        CipherStore::open(&db, &[7; 32], scope.account),
        Err(OutboxError::CannotOpen)
    ));
    assert!(matches!(
        CipherStore::open(&db, &KEY, AccountId::new([7; 16]).unwrap()),
        Err(OutboxError::CannotOpen)
    ));
    assert!(matches!(
        CipherStore::create(&db, &KEY, scope.account, scope.generation),
        Err(OutboxError::Busy)
    ));
    let mut local = open(&db);
    assert_eq!(local.snapshot(scope), Err(OutboxError::Unavailable));
    assert_eq!(local.recover_interrupted(), Ok(0));
    assert_eq!(
        local.snapshot(scope).unwrap().messages[0].body.as_str(),
        CANARY
    );
}

fn check_encrypted_files(root: &Path, expect_wal: bool) {
    let mut wal = false;
    for f in fs::read_dir(root).unwrap() {
        let f = f.unwrap();
        let bytes = fs::read(f.path()).unwrap();
        assert!(
            !bytes
                .windows(CANARY.len())
                .any(|window| window == CANARY.as_bytes())
        );
        if f.file_name() == "account.db" {
            assert!(!bytes.starts_with(b"SQLite format 3\0"));
            assert_eq!(f.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        if f.file_name() == "account.db-wal" {
            wal = true;
        }
    }
    if expect_wal {
        assert!(wal, "expected a live WAL to check");
    }
}

#[test]
fn at_most_one_intent_and_newer_draft_survives_duplicate_or_old_ui() {
    let dir = private_home();
    let scope = scope();
    let mut local = create(&dir.path().join("account.db"));
    let mut intent = send(scope, op(1), "same English हिन्दी text");
    let first = local.put_draft(scope, None, intent.body.clone()).unwrap();
    intent.draft_revision = Some(first);
    let saved = local.enqueue(intent.clone()).unwrap();
    assert!(saved.inserted && saved.draft_cleared);
    let cleared = local.snapshot(scope).unwrap().draft.unwrap();
    assert!(cleared.body.is_none());
    assert!(cleared.revision > first);

    let newer = body("newer draft survives");
    let latest = local
        .put_draft(scope, Some(cleared.revision), newer.clone())
        .unwrap();
    assert_eq!(
        local.put_draft(scope, Some(first), body("stale")),
        Err(OutboxError::StaleDraft)
    );
    let duplicate = local.enqueue(intent.clone()).unwrap();
    assert!(!duplicate.inserted && !duplicate.draft_cleared);

    let other_chat = Scope {
        chat: ChatId::new([3; 16]).unwrap(),
        ..scope
    };
    assert_eq!(
        local.enqueue(Enqueue {
            scope: other_chat,
            ..intent.clone()
        }),
        Err(OutboxError::Conflict)
    );
    assert_eq!(
        local.enqueue(Enqueue {
            body: body("different"),
            ..intent.clone()
        }),
        Err(OutboxError::Conflict)
    );
    let distinct_intent = local
        .enqueue(Enqueue {
            operation: op(2),
            ..intent
        })
        .unwrap();
    assert!(distinct_intent.inserted && !distinct_intent.draft_cleared);
    let snapshot = local.snapshot(scope).unwrap();
    assert_eq!(snapshot.messages.len(), 2);
    assert_eq!(snapshot.draft.unwrap().body, Some(newer));
    assert_eq!(local.snapshot(other_chat).unwrap().messages.len(), 0);
    assert_eq!(
        local
            .put_draft(scope, Some(latest), body("next"))
            .unwrap()
            .get(),
        latest.get() + 1
    );
}

#[test]
fn fifo_exact_evidence_explicit_refusal_and_cancellation_are_separate() {
    let dir = private_home();
    let scope = scope();
    let mut local = create(&dir.path().join("account.db"));
    let isolated = Scope {
        generation: LinkGeneration::new(2).unwrap(),
        ..scope
    };
    assert_eq!(
        local.enqueue(send(isolated, op(1), "wrong generation")),
        Err(OutboxError::StaleScope)
    );
    for n in [1, 2, 3, 4] {
        local.enqueue(send(scope, op(n), "same text")).unwrap();
    }
    local.cancel(scope, op(2)).unwrap();
    let first = local.claim_next(scope, content(10)).unwrap().unwrap();
    assert_eq!(first.key.operation, op(1));
    assert_eq!(first.key.content, content(10));
    assert!(local.claim_next(scope, content(11)).unwrap().is_none());
    assert_eq!(local.cancel(scope, op(1)), Err(OutboxError::NotCancellable));
    assert_eq!(
        local.observe(
            wasabi_domain::FixedDispatchKey {
                content: content(99),
                ..first.key
            },
            Observation::Accepted
        ),
        Err(OutboxError::Conflict)
    );
    assert_eq!(
        local.observe(first.key, Observation::HandedOff),
        Ok(State::AwaitingEvidence)
    );
    assert_eq!(
        local.observe(
            first.key,
            Observation::NotStarted(ProvenRefusal::PreHandoffUnavailable)
        ),
        Err(OutboxError::Conflict)
    );
    assert_eq!(
        local.observe(first.key, Observation::Unknown),
        Ok(State::Unknown)
    );
    assert_eq!(
        local.claim_next(scope, content(10)),
        Err(OutboxError::Conflict)
    );
    let third = local.claim_next(scope, content(11)).unwrap().unwrap();
    assert_eq!(third.key.operation, op(3));
    assert_eq!(
        local.observe(
            third.key,
            Observation::NotStarted(ProvenRefusal::TargetRefused)
        ),
        Ok(State::Failed(ProvenRefusal::TargetRefused))
    );
    let fourth = local.claim_next(scope, content(12)).unwrap().unwrap();
    assert_eq!(fourth.key.operation, op(4));
    assert_eq!(
        local.observe(first.key, Observation::Accepted),
        Ok(State::Confirmed)
    );
    assert_eq!(
        local.observe(first.key, Observation::Unknown),
        Ok(State::Confirmed)
    );
    assert_eq!(
        local.observe(fourth.key, Observation::Accepted),
        Ok(State::Confirmed)
    );
    assert_eq!(
        local
            .snapshot(scope)
            .unwrap()
            .messages
            .into_iter()
            .map(|m| m.state)
            .collect::<Vec<_>>(),
        [
            State::Confirmed,
            State::Cancelled,
            State::Failed(ProvenRefusal::TargetRefused),
            State::Confirmed
        ]
    );
    assert!(local.claim_next(scope, content(13)).unwrap().is_none());
}

#[test]
fn killed_owners_reopen_to_queued_unknown_or_confirmed_without_replay() {
    let cases = [
        ("draft", None, 0),
        ("queued", Some(State::Queued), 0),
        ("dispatching", Some(State::Unknown), 1),
        ("waiting", Some(State::Unknown), 1),
        ("confirmed", Some(State::Confirmed), 0),
    ];
    for (checkpoint, expected, repairs) in cases {
        let dir = private_home();
        let path = dir.path().join("account.db");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "crash_checkpoint_child",
                "--nocapture",
            ])
            .env("WASABI_CORE_TEST_DB", &path)
            .env("WASABI_CORE_TEST_POINT", checkpoint)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // Child fixture prints only a committed checkpoint, no values/paths.
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let reader = std::thread::spawn(move || {
            let reached = BufReader::new(stdout)
                .lines()
                .map_while(std::result::Result::ok)
                .any(|line| line == "WASABI_FIXTURE_COMMITTED");
            let _ = tx.send(reached);
        });
        let reached = rx.recv_timeout(Duration::from_secs(10));
        let killed = child.kill();
        let exit = child.wait().unwrap();
        reader.join().unwrap();
        assert!(killed.is_ok() && !exit.success());
        assert_eq!(reached, Ok(true));

        for pass in 0..2 {
            let mut local = open(&path);
            let scope = scope();
            assert_eq!(
                local.claim_next(scope, content(84)),
                Err(OutboxError::Unavailable)
            );
            assert_eq!(
                local.recover_interrupted(),
                Ok(if pass == 0 { repairs } else { 0 })
            );
            let snapshot = local.snapshot(scope).unwrap();
            let observed = snapshot.messages.first().map(|message| message.state);
            assert_eq!(observed, expected);
            assert_eq!(
                snapshot.draft.and_then(|draft| draft.body),
                (checkpoint == "draft").then(|| body("synthetic child"))
            );
            if expected != Some(State::Queued) {
                assert!(local.claim_next(scope, content(84)).unwrap().is_none());
            }
        }
    }
}

#[test]
#[ignore = "fixture child only; explicit command and private synthetic DB required"]
fn crash_checkpoint_child() {
    let path = PathBuf::from(std::env::var_os("WASABI_CORE_TEST_DB").unwrap());
    let checkpoint = std::env::var("WASABI_CORE_TEST_POINT").unwrap();
    let scope = scope();
    let mut local = create(&path);
    if checkpoint == "draft" {
        local
            .put_draft(scope, None, body("synthetic child"))
            .unwrap();
    } else {
        local
            .enqueue(send(scope, op(1), "synthetic child"))
            .unwrap();
    }
    if checkpoint != "draft" && checkpoint != "queued" {
        let key = local.claim_next(scope, content(1)).unwrap().unwrap().key;
        if checkpoint == "waiting" {
            local.observe(key, Observation::HandedOff).unwrap();
        }
        if checkpoint == "confirmed" {
            local.observe(key, Observation::Accepted).unwrap();
        }
    }
    println!("WASABI_FIXTURE_COMMITTED");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}
