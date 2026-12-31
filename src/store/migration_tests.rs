//! Upgrading a database from every version there has been.
use super::schema::MIGRATIONS;
use super::*;

const ANN: &str = "111@s.whatsapp.net";
const ANN_LID: &str = "999@lid";
const TRIP: &str = "123-456@g.us";

/// A database as this version of the schema left it, before anything newer
/// existed.
fn as_of(path: &Path, version: usize) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")
        .unwrap();
    for sql in &MIGRATIONS[..version] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", version as i64)
        .unwrap();
    conn
}

/// Everything the schema is made of, in words that can be compared.
fn shape(conn: &Connection) -> Vec<(String, String, String)> {
    let mut read = conn
        .prepare("SELECT type, name, COALESCE(sql, '') FROM sqlite_master ORDER BY type, name")
        .unwrap();
    let rows = read.query_map([], |r| {
        let sql: String = r.get(2)?;
        let words: Vec<&str> = sql.split_whitespace().collect();
        Ok((r.get(0)?, r.get(1)?, words.join(" ")))
    });
    rows.unwrap().map(Result::unwrap).collect()
}

/// Put in what every version could hold: a chat, a group and an alias.
fn fill(conn: &Connection, version: usize) {
    conn.execute_batch(&format!(
        "INSERT INTO chats (jid, name, last_ts, unread, pinned) VALUES
             ('{ANN}', 'Ann', 40, 2, 1), ('{TRIP}', 'Trip', 30, 0, 0);
         INSERT INTO contacts (jid, full_name) VALUES ('{ANN}', 'Ann');
         INSERT INTO aliases VALUES ('{ANN_LID}', '{ANN}');
         INSERT INTO messages (chat_jid, sender_jid, msg_id, from_me, ts, kind, body, status) VALUES
             ('{ANN}', '{ANN}', 'a', 0, 10, 'text', 'caf\u{e9} at noon', 2),
             ('{ANN}', 'me', 'b', 1, 20, 'text', 'see you', 3),
             ('{ANN}', '{ANN}', 'c', 0, 40, 'image', 'the view', 2),
             ('{TRIP}', '{ANN}', 'd', 0, 30, 'text', 'who drives', 2);
         INSERT INTO tombstones VALUES ('{ANN}', '{ANN}', 'gone');"
    ))
    .unwrap();
    if version >= 3 {
        conn.execute_batch(
            "INSERT INTO messages (chat_jid, sender_jid, msg_id, from_me, ts, kind, body, status)
                 VALUES ('111@s.whatsapp.net', 'me', 'unsent', 1, 35, 'text', 'on my way', 0);
             INSERT INTO outbox (row) SELECT row FROM messages WHERE msg_id = 'unsent';",
        )
        .unwrap();
    }
    if version >= 7 {
        conn.execute_batch(&format!(
            "INSERT INTO reactions VALUES ('{ANN}', 'b', '{ANN}', '\u{2764}', 21000);"
        ))
        .unwrap();
    }
    if version >= 8 {
        conn.execute_batch(&format!(
            "INSERT INTO hidden VALUES ('{ANN}', '{ANN}', 'hidden');"
        ))
        .unwrap();
    }
    if version >= 10 {
        conn.execute_batch(&format!(
            "UPDATE chats SET draft = 'half a tho' WHERE jid = '{TRIP}';"
        ))
        .unwrap();
    }
    if version >= 12 {
        conn.execute_batch(
            "INSERT INTO media_cache (row, used, data)
                 SELECT row, 1, X'0102030405' FROM messages WHERE msg_id = 'c';",
        )
        .unwrap();
    }
    if version >= 22 {
        conn.execute_batch(&format!("INSERT INTO stars VALUES ('{ANN}', 'a');"))
            .unwrap();
    }
}

parallel_cases!(
    every_version_upgrades_without_losing_anything,
    1..=MIGRATIONS.len(),
    check_versions
);

fn check_versions(cases: impl Iterator<Item = usize>) {
    let dir = tempfile::tempdir().unwrap();
    let fresh = Store::open(&dir.path().join("fresh.db")).unwrap();
    for version in cases {
        let path = dir.path().join(format!("{version}.db"));
        let old = as_of(&path, version);
        fill(&old, version);
        drop(old);

        let mut s = Store::open(&path).unwrap_or_else(|e| panic!("from {version}: {e:#}"));
        let at = |what: &str| format!("from version {version}: {what}");
        assert!(s.is_ready().unwrap());
        assert_eq!(shape(&s.conn), shape(&fresh.conn), "{}", at("the schema"));
        let sound: String = s
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sound, "ok", "{}", at("the file"));
        s.conn
            .execute_batch(
                "INSERT INTO messages_fts (messages_fts, rank) VALUES ('integrity-check', 1)",
            )
            .unwrap_or_else(|e| panic!("{}: {e}", at("the search index")));

        let chats = s.chats().unwrap();
        assert_eq!(chats.len(), 2, "{}", at("chats"));
        assert_eq!((&*chats[0].name, chats[0].unread), ("Ann", 2));
        assert!(chats[0].pinned);
        let ids: Vec<String> = s
            .messages(ANN, None, 50)
            .unwrap()
            .into_iter()
            .map(|m| m.msg_id)
            .collect();
        let mut wanted = vec!["a", "b", "c"];
        if version >= 3 {
            wanted.insert(2, "unsent");
        }
        assert_eq!(ids, wanted, "{}", at("messages, in order"));
        assert_eq!(s.search("cafe", None, None, 5).unwrap().len(), 1);
        let pending = s.write(|w| w.outbox_pending()).unwrap();
        assert_eq!(pending.len(), usize::from(version >= 3));
        assert_eq!(s.media_bytes().unwrap(), if version >= 12 { 5 } else { 0 });
        assert_eq!(s.starred(5).unwrap().len(), usize::from(version >= 22));
        assert_eq!(chats[1].draft.is_some(), version >= 10);

        // What was deleted stays so, and new things can be stored.
        let new = |id: &str| NewMessage {
            chat_jid: ANN_LID.into(),
            sender_jid: ANN_LID.into(),
            msg_id: id.into(),
            from_me: false,
            ts: 60,
            kind: Kind::Text,
            body: Some("new".into()),
            status: Status::Delivered,
            count_unread: true,
            raw: None,
            quote: None,
            forwarded: false,
        };
        assert!(!s.write(|w| w.insert_message(&new("gone"))).unwrap());
        if version >= 8 {
            assert!(!s.write(|w| w.insert_message(&new("hidden"))).unwrap());
        }
        assert!(s.write(|w| w.insert_message(&new("fresh"))).unwrap());
        assert_eq!(s.chats().unwrap()[0].jid, ANN);
        drop(s);
        // Opened again there is nothing left to do.
        Store::open(&path).unwrap();
    }
}

#[test]
fn an_upgrade_cut_short_goes_on_where_it_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let old = as_of(&path, 20);
    fill(&old, 20);
    // Something in the way of one of the later steps.
    old.execute_batch("CREATE TABLE security_changes (x)")
        .unwrap();
    drop(old);
    assert!(Store::open(&path).is_err());
    let stopped = Connection::open(&path).unwrap();
    let version: i64 = stopped
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 25, "the steps before it are kept, whole");
    stopped
        .execute_batch("DROP TABLE security_changes")
        .unwrap();
    drop(stopped);
    let s = Store::open(&path).unwrap();
    assert_eq!(s.messages(ANN, None, 50).unwrap().len(), 4);
}

/// Undo the newest steps, for tests that fill a database the usual way first.
pub(crate) fn rewind(conn: &Connection, to: i64) {
    for (version, undo) in [
        (36, "DROP TABLE edits;"),
        (35, "DROP INDEX calls_by_time;"),
        (
            34,
            "DROP INDEX messages_expiring; DROP TABLE kept;
             ALTER TABLE messages DROP COLUMN expires;",
        ),
        (
            33,
            "DROP INDEX hidden_by_sender; DROP INDEX tombstones_by_sender;",
        ),
        (32, "DROP INDEX status_by_sender;"),
        (
            31,
            "DROP TRIGGER media_added; DROP TRIGGER media_removed;
             DROP TRIGGER media_replaced; DROP TABLE media_usage;",
        ),
        (30, "ALTER TABLE chats DROP COLUMN background;"),
    ] {
        if version > to {
            conn.execute_batch(undo).unwrap();
        }
    }
    conn.pragma_update(None, "user_version", to.max(29))
        .unwrap();
}
