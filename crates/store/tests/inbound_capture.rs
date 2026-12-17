use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use wasabi_application::{
    inbound::{CaptureError, Committed, capture, read_current},
    outbox::OutboxStore,
    session::{LinkOwner, ReconnectTicket, SessionGate},
};
use wasabi_domain::{
    AccountId, ChatId, DirectText, LinkGeneration, Scope,
    inbound::{AuthorId, DirectRoute, OriginalKey, ReceivedDirectText, RemoteMessageId},
};
use wasabi_store::CipherStore;

const KEY: [u8; 32] = [13; 32];

fn owner() -> LinkOwner {
    LinkOwner {
        account: AccountId::new([1; 16]).unwrap(),
        generation: LinkGeneration::new(2).unwrap(),
    }
}

fn route(chat: u8, peer: u8) -> DirectRoute {
    let LinkOwner {
        account,
        generation,
    } = owner();
    DirectRoute::new(
        Scope {
            account,
            generation,
            chat: ChatId::new([chat; 16]).unwrap(),
        },
        AuthorId::new([1; 16]).unwrap(),
        AuthorId::new([peer; 16]).unwrap(),
    )
    .unwrap()
}

fn seed(route: DirectRoute, id: u8, created_ms: i64, body: &str) -> ReceivedDirectText {
    let key = OriginalKey {
        scope: route.scope(),
        sender: route.peer(),
        recipient: route.local(),
        message: RemoteMessageId::new([id; 16]).unwrap(),
    };
    ReceivedDirectText::new_primary_ordinary(key, DirectText::new(body.into()).unwrap(), created_ms)
        .unwrap()
}

fn open_session(owner: LinkOwner) -> (SessionGate, ReconnectTicket) {
    let mut session = SessionGate::new(owner);
    session.unlock();
    let ticket = session.begin_reconnect().unwrap();
    assert!(session.observe_authenticated(&ticket, owner));
    (session, ticket)
}

fn private_db() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let db = dir.path().join("app.db");
    (dir, db)
}

fn create(path: &Path) -> CipherStore {
    let who = owner();
    CipherStore::create(path, &KEY, who.account, who.generation).unwrap()
}

fn open(path: &Path) -> CipherStore {
    let mut db = CipherStore::open(path, &KEY, owner().account).unwrap();
    db.recover_interrupted().unwrap();
    db
}

#[test]
fn exact_original_replays_once_and_conflicting_or_wrong_route_callbacks_do_not_commit() {
    let (_dir, path) = private_db();
    let mut db = create(&path);
    let (mut session, ticket) = open_session(owner());
    let primary = route(3, 4);
    let other_chat = route(5, 4);
    let other_peer = route(3, 5);
    let payload = seed(primary, 7, 100, "नमस्ते 👩🏽‍💻");
    let proof = capture(&mut db, &session, &ticket, primary, payload.clone()).unwrap();
    assert!(proof.matches(payload.key()));
    let Committed::Stored(first) = proof.committed() else {
        panic!("expected a newly inserted row")
    };
    let replay = capture(&mut db, &session, &ticket, primary, payload.clone()).unwrap();
    assert_eq!(replay.committed(), Committed::Replay(first));
    assert!(!replay.matches(seed(other_chat, 7, 100, "नमस्ते 👩🏽‍💻").key()));
    assert!(matches!(
        capture(
            &mut db,
            &session,
            &ticket,
            primary,
            seed(primary, 7, 100, "different")
        ),
        Err(CaptureError::Conflict)
    ));
    assert!(matches!(
        capture(
            &mut db,
            &session,
            &ticket,
            primary,
            seed(primary, 7, 101, "नमस्ते 👩🏽‍💻")
        ),
        Err(CaptureError::Conflict)
    ));
    assert!(matches!(
        capture(
            &mut db,
            &session,
            &ticket,
            primary,
            seed(other_chat, 7, 100, "wrong route")
        ),
        Err(CaptureError::StaleAuthority)
    ));
    assert!(matches!(
        capture(
            &mut db,
            &session,
            &ticket,
            other_peer,
            seed(other_peer, 7, 100, "wrong peer")
        ),
        Err(CaptureError::StaleAuthority)
    ));
    assert!(matches!(
        read_current(&mut db, &session, &ticket, other_peer, None),
        Err(CaptureError::StaleAuthority)
    ));
    assert!(matches!(
        capture(
            &mut db,
            &session,
            &ticket,
            other_chat,
            seed(other_chat, 7, 100, "same ID different chat")
        )
        .unwrap()
        .committed(),
        Committed::Stored(_)
    ));

    session.pause();
    let fresh = session.begin_reconnect().unwrap();
    assert!(session.observe_authenticated(&fresh, owner()));
    assert!(matches!(
        capture(
            &mut db,
            &session,
            &ticket,
            primary,
            seed(primary, 8, 101, "stale epoch")
        ),
        Err(CaptureError::StaleAuthority)
    ));
    assert!(matches!(
        read_current(&mut db, &session, &ticket, primary, None),
        Err(CaptureError::StaleAuthority)
    ));
    let primary_rows = read_current(&mut db, &session, &fresh, primary, None)
        .unwrap()
        .rows;
    assert_eq!(primary_rows.len(), 1);
    assert_eq!(primary_rows[0].id, first);
    assert_eq!(primary_rows[0].body.as_str(), "नमस्ते 👩🏽‍💻");
    session.lock();
    assert!(matches!(
        read_current(&mut db, &session, &fresh, primary, None),
        Err(CaptureError::StaleAuthority)
    ));
}

#[test]
fn frozen_keyset_window_excludes_late_rows_even_with_older_timestamp_and_exact_ties() {
    let (_dir, path) = private_db();
    let mut db = create(&path);
    let (session, ticket) = open_session(owner());
    let route = route(4, 5);
    for i in 1..=70 {
        capture(
            &mut db,
            &session,
            &ticket,
            route,
            seed(route, i, 1000, &format!("fixture {i}")),
        )
        .unwrap();
    }
    let head = read_current(&mut db, &session, &ticket, route, None).unwrap();
    assert_eq!(head.rows.len(), 64);
    assert_eq!(head.rows.first().unwrap().body.as_str(), "fixture 7");
    assert_eq!(head.rows.last().unwrap().body.as_str(), "fixture 70");
    let cursor = head.older.unwrap();
    capture(
        &mut db,
        &session,
        &ticket,
        route,
        seed(route, 90, 200, "late old message"),
    )
    .unwrap();
    let older = read_current(&mut db, &session, &ticket, route, Some(cursor)).unwrap();
    assert_eq!(older.rows.len(), 6);
    assert!(older.older.is_none());
    assert_eq!(older.rows.first().unwrap().body.as_str(), "fixture 1");
    assert!(older.rows.iter().all(|row| row.created_ms == 1000));
    let wrong = DirectRoute::new(
        Scope {
            chat: ChatId::new([9; 16]).unwrap(),
            ..route.scope()
        },
        route.local(),
        route.peer(),
    )
    .unwrap();
    assert!(matches!(
        read_current(&mut db, &session, &ticket, wrong, Some(cursor)),
        Err(CaptureError::StaleAuthority)
    ));
    let new = read_current(&mut db, &session, &ticket, route, None).unwrap();
    assert_eq!(
        read_current(&mut db, &session, &ticket, route, new.older)
            .unwrap()
            .rows[0]
            .body
            .as_str(),
        "late old message"
    );
}

#[test]
fn killed_after_commit_before_external_ack_replays_original_once_after_reopen() {
    let (_dir, path) = private_db();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "inbound_checkpoint_child",
            "--nocapture",
        ])
        .env("WASABI_INBOUND_TEST_DB", &path)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let reader = std::thread::spawn(move || {
        let observed = BufReader::new(stdout)
            .lines()
            .map_while(std::result::Result::ok)
            .any(|line| line == "WASABI_INBOUND_COMMITTED");
        let _ = tx.send(observed);
    });
    let reached = rx.recv_timeout(Duration::from_secs(10));
    let killed = child.kill();
    let exit = child.wait().unwrap();
    reader.join().unwrap();
    assert!(killed.is_ok() && !exit.success());
    assert_eq!(reached, Ok(true));
    let route = route(3, 4);
    let mut first = None;
    for _ in 0..2 {
        let (session, ticket) = open_session(owner());
        let mut db = open(&path);
        let proof = capture(
            &mut db,
            &session,
            &ticket,
            route,
            seed(route, 7, 200, "owned child fixture"),
        )
        .unwrap();
        let Committed::Replay(id) = proof.committed() else {
            panic!("expected persisted replay")
        };
        assert_eq!(*first.get_or_insert(id), id);
        let page = read_current(&mut db, &session, &ticket, route, None).unwrap();
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].id, id);
    }
}

#[test]
#[ignore = "private process fixture using only an explicit owned database"]
fn inbound_checkpoint_child() {
    let path = PathBuf::from(std::env::var_os("WASABI_INBOUND_TEST_DB").unwrap());
    let (session, ticket) = open_session(owner());
    let route = route(3, 4);
    let mut db = create(&path);
    let proof = capture(
        &mut db,
        &session,
        &ticket,
        route,
        seed(route, 7, 200, "owned child fixture"),
    )
    .unwrap();
    // Emitting this local redacted checkpoint explicitly does not send an ACK.
    assert!(matches!(proof.committed(), Committed::Stored(_)));
    println!("WASABI_INBOUND_COMMITTED");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}
