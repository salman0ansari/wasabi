//! Power cuts, full disks and lost connections: nothing half done may be
//! left, and nothing may go out twice.
use super::tests::{A, msg};
use super::*;
use crate::chance::Dice;

/// All that is in the tables that matter here.
fn seen(s: &Store) -> Vec<String> {
    let mut all = Vec::new();
    for sql in [
        "SELECT msg_id || kind || COALESCE(body, '') || status FROM messages ORDER BY row",
        "SELECT jid || unread || last_ts FROM chats ORDER BY jid",
        "SELECT msg_id || emoji FROM reactions ORDER BY msg_id",
        "SELECT row || ':' || attempted FROM outbox ORDER BY row",
    ] {
        let mut read = s.conn.prepare(sql).unwrap();
        let rows = read.query_map([], |r| r.get(0)).unwrap();
        all.extend(rows.map(|r| r.unwrap()));
    }
    all
}

fn sound(s: &Store) {
    let ok: String = s
        .conn
        .one("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
    s.conn
        .execute_batch(
            "INSERT INTO messages_fts (messages_fts, rank) VALUES ('integrity-check', 1)",
        )
        .unwrap();
}

/// A few things that go together, saved in one go.
fn something(s: &mut Store, n: i64, dice: &mut Dice) -> Result<()> {
    let id = format!("m{n}");
    let size = dice.below(400);
    s.write(|w| {
        let body = format!("hello {n} {}", "x".repeat(size));
        w.insert_message(&msg(A, A, &id, n, &body))?;
        w.react(A, &id, ME, true, "👍", n)?;
        w.queue_text(A, &format!("ours{n}"), "back", n, None)?;
        if n % 3 == 0 {
            w.revoke(A, A, false, &format!("m{}", n - 1))?;
        }
        Ok(())
    })
}

#[test]
fn a_power_cut_loses_at_most_the_newest_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    let wal = dir.path().join("app.db-wal");
    let mut dice = Dice::new(7);
    let mut s = Store::open(&path).unwrap();
    s.conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint = 0")
        .unwrap();
    let (mut after, mut sizes) = (vec![seen(&s)], vec![0]);
    for n in 1..=30 {
        something(&mut s, n, &mut dice).unwrap();
        after.push(seen(&s));
        sizes.push(std::fs::metadata(&wal).unwrap().len() as usize);
    }
    let old = std::fs::read(&path).unwrap();
    let log = std::fs::read(&wal).unwrap();
    s.conn.execute_batch("PRAGMA wal_checkpoint(FULL)").unwrap();
    let new = std::fs::read(&path).unwrap();
    drop(s);

    let come_back = |db: &[u8], log: &[u8]| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        std::fs::write(&path, db).unwrap();
        std::fs::write(dir.path().join("app.db-wal"), log).unwrap();
        let s = Store::open(&path).unwrap();
        sound(&s);
        seen(&s)
    };
    for round in 0..60 {
        // Cut anywhere while writing the log, with rubbish after it or not.
        let cut = dice.below(log.len() + 1);
        let mut left = log[..cut].to_vec();
        if round % 2 == 0 {
            left.extend((0..dice.below(9000)).map(|_| dice.next() as u8));
        }
        let whole = sizes.iter().rposition(|&size| size <= cut).unwrap();
        assert!(
            come_back(&old, &left) == after[whole],
            "cut at {cut}, after change {whole}"
        );
    }
    for _ in 0..20 {
        // Or while the log goes into the database: some pages are there.
        let mut db = new.clone();
        for (at, page) in old.chunks(4096).enumerate() {
            if dice.one_in(2) {
                db[at * 4096..at * 4096 + page.len()].copy_from_slice(page);
            }
        }
        assert!(come_back(&db, &log) == after[30]);
    }
}

#[test]
fn a_full_disk_leaves_everything_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Store::open(&dir.path().join("app.db")).unwrap();
    let mut dice = Dice::new(9);
    let mut full = 0;
    s.room(40);
    for n in 1..=200 {
        let before = seen(&s);
        if something(&mut s, n, &mut dice).is_err() {
            assert_eq!(seen(&s), before);
            sound(&s);
            full += 1;
            // Room is made, and the same thing works.
            s.room(40);
            something(&mut s, n, &mut dice).unwrap();
        }
    }
    assert!(full > 1, "{full}");
    sound(&s);
    assert_eq!(s.messages(A, None, 999).unwrap().len(), 400);
}

// Messages written while the connection comes and goes and wasabi is killed
// at any moment.
parallel_cases!(no_message_is_lost_or_sent_twice, 0..60, check_seeds);

fn check_seeds(cases: impl Iterator<Item = u64>) {
    for seed in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let mut dice = Dice::new(seed);
        let mut s = Store::open(&path).unwrap();
        let mut sent: Vec<String> = Vec::new();
        let mut written = 0;
        for _ in 0..60 {
            match dice.below(6) {
                0 | 1 => {
                    let id = format!("o{written:03}");
                    s.write(|w| w.queue_text(A, &id, "hi", written, None))
                        .unwrap();
                    written += 1;
                }
                // Online: as `flush_outbox` does, marked before it goes.
                2 | 3 => {
                    for m in s.write(|w| w.outbox_pending()).unwrap() {
                        s.write(|w| w.mark_attempted(m.row)).unwrap();
                        if dice.one_in(4) {
                            // Gone in between: killed.
                            drop(s);
                            s = Store::open(&path).unwrap();
                            s.write(|w| w.recover_outbox()).unwrap();
                            break;
                        }
                        sent.push(m.msg_id);
                    }
                }
                4 => {
                    if let Some(id) = sent.last() {
                        s.write(|w| w.server_ack(id, true)).unwrap();
                    }
                }
                _ => {
                    drop(s);
                    s = Store::open(&path).unwrap();
                    s.write(|w| w.recover_outbox()).unwrap();
                }
            }
        }
        let mut once = sent.clone();
        once.dedup();
        assert_eq!(once, sent, "case {seed}: twice");
        assert!(sent.is_sorted(), "case {seed}: out of order");
        let waiting = s.write(|w| w.outbox_pending()).unwrap();
        for m in s.messages(A, None, 999).unwrap() {
            let waits = waiting.iter().any(|o| o.msg_id == m.msg_id);
            assert!(
                !(waits && sent.contains(&m.msg_id)),
                "case {seed}: would go twice"
            );
            // What neither went nor waits says that it is unknown.
            if !waits && !sent.contains(&m.msg_id) {
                assert_eq!(m.status, Status::Unknown, "case {seed}: lost unseen");
            }
        }
        assert_eq!(s.messages(A, None, 999).unwrap().len(), written as usize);
    }
}
