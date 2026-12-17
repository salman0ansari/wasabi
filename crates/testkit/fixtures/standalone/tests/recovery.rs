//! An independent SQLite model to exercise crash windows with synthetic records.
//! The child exits without destructors. The parent then opens both stores afresh.
use rusqlite::{Connection, OptionalExtension};
use std::{path::Path, process::Command};

fn open(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")
        .unwrap();
    db
}

fn stop_at(wanted: &str, point: &str) {
    if wanted == point {
        std::process::exit(77)
    }
}
fn write_until_crash(point: &str) -> ! {
    let mut client = open(Path::new("client.db"));
    let server = open(Path::new("recipient.db"));
    let tx = client.transaction().unwrap();
    tx.execute_batch("INSERT INTO outbox VALUES(101, 'queued'); DELETE FROM drafts;")
        .unwrap();
    stop_at(point, "before_commit");
    tx.commit().unwrap();
    stop_at(point, "queued");
    client
        .execute_batch("UPDATE outbox SET state='dispatching' WHERE id=101")
        .unwrap();
    stop_at(point, "claimed");
    // No uniqueness constraint on the recipient. A duplicate would be counted.
    server
        .execute_batch("INSERT INTO deliveries VALUES(101)")
        .unwrap();
    stop_at(point, "accepted");
    client
        .execute_batch("UPDATE outbox SET state='confirmed' WHERE id=101")
        .unwrap();
    stop_at(point, "confirmed");
    panic!("invalid interruption point")
}

fn restart(client: &Connection, server: &Connection) {
    // A missing acknowledgement is not grounds to repeat the delivery.
    client
        .execute_batch("UPDATE outbox SET state='unknown' WHERE state='dispatching'")
        .unwrap();
    let echo: bool = server
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries WHERE id=101)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    if echo {
        client
            .execute_batch("UPDATE outbox SET state='confirmed' WHERE id=101 AND state='unknown'")
            .unwrap();
    }
    let claimed = client
        .execute(
            "UPDATE outbox SET state='dispatching' WHERE id=101 AND state='queued'",
            [],
        )
        .unwrap();
    if claimed == 1 {
        server
            .execute_batch("INSERT INTO deliveries VALUES(101)")
            .unwrap();
        client
            .execute_batch("UPDATE outbox SET state='confirmed' WHERE id=101")
            .unwrap();
    }
}

#[test]
fn restart_never_blindly_resends() {
    if let Ok(point) = std::env::var("WASABI_TESTKIT_CHILD_STOP") {
        write_until_crash(&point);
    }
    for (point, expected, drafts, deliveries) in [
        ("before_commit", None, 1, 0),
        ("queued", Some("confirmed"), 0, 1),
        ("claimed", Some("unknown"), 0, 0),
        ("accepted", Some("confirmed"), 0, 1),
        ("confirmed", Some("confirmed"), 0, 1),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("client.db");
        let remote = dir.path().join("recipient.db");
        open(&local)
            .execute_batch(
                "CREATE TABLE drafts(text TEXT); INSERT INTO drafts VALUES('hello');
          CREATE TABLE outbox(id INTEGER PRIMARY KEY,state TEXT);",
            )
            .unwrap();
        open(&remote)
            .execute_batch("CREATE TABLE deliveries(id INTEGER)")
            .unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path())
            .args(["--exact", "restart_never_blindly_resends", "--quiet"])
            .env("WASABI_TESTKIT_CHILD_STOP", point)
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(77), "{point}: {child:?}");
        for _ in 0..2 {
            let db = open(&local);
            let server = open(&remote);
            restart(&db, &server);
            let state: Option<String> = db
                .query_row("SELECT state FROM outbox WHERE id=101", [], |r| r.get(0))
                .optional()
                .unwrap();
            let saved: i64 = db
                .query_row("SELECT count(*) FROM drafts", [], |r| r.get(0))
                .unwrap();
            let total: i64 = server
                .query_row("SELECT count(*) FROM deliveries", [], |r| r.get(0))
                .unwrap();
            assert_eq!(
                (state.as_deref(), saved, total),
                (expected, drafts, deliveries),
                "{point}"
            );
        }
    }
}
