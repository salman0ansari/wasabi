use super::*;
use crate::{
    APPLICATION_ID, Delivery, FIXTURE_RECEIPTS, INBOUND, INITIAL, InboundReceipt, InboundText,
    SendText, private_profile,
};
use tempfile::TempDir;

fn fixture() -> (TempDir, Store) {
    let scratch = tempfile::tempdir().unwrap();
    let mut store = Store::open(&scratch.path().join("fixture")).unwrap();
    store.put_conversation(1, "Fictitious chat 1").unwrap();
    store.put_conversation(2, "Fictitious chat 2").unwrap();
    (scratch, store)
}

fn outbound<'a>(chat: ConversationId, key: &'a str, body: &'a str) -> SendText<'a> {
    SendText {
        conversation: chat,
        request_key: key,
        text: body,
        reply_to: None,
        now_ms: 1,
    }
}

fn incoming<'a>(chat: ConversationId, body: &'a str) -> InboundText<'a> {
    InboundText {
        conversation: chat,
        stream_key: "sample-stream",
        event_key: "sample-event",
        sequence: 1,
        reply_to: None,
        text: body,
        created_ms: 0,
    }
}

fn query(query: &str) -> SearchText<'_> {
    SearchText {
        query,
        conversation: None,
        before: None,
        limit: 20,
    }
}

fn ids(page: &SearchPage) -> Vec<MessageId> {
    page.rows.iter().map(|message| message.id).collect()
}

#[test]
fn bundled_fts_works_with_trusted_schema_off_and_literal_and_terms() {
    let (_scratch, mut store) = fixture();
    let enabled: bool = store
        .conn
        .query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(enabled);
    let trusted: bool = store
        .conn
        .pragma_query_value(None, "trusted_schema", |r| r.get(0))
        .unwrap();
    assert!(!trusted);
    let both = store
        .enqueue_text(outbound(1, "one", "COFFEE, then chai or cocoa."))
        .unwrap();
    store
        .enqueue_text(outbound(1, "two", "Cocoa and coffee."))
        .unwrap();
    store
        .enqueue_text(outbound(1, "three", "Coffee only."))
        .unwrap();
    let phrase = store
        .enqueue_text(outbound(2, "four", "Near the blue-green bridge."))
        .unwrap();

    assert_eq!(
        ids(&store.search_messages(query("COCOA OR Coffee")).unwrap()),
        [both]
    );
    assert_eq!(
        ids(&store
            .search_messages(query("\"COCOA\" \"OR\" Coffee"))
            .unwrap()),
        [both]
    );
    assert!(
        store
            .search_messages(query("Coffee NOT Cocoa"))
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        store
            .search_messages(query("cof*"))
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        store
            .search_messages(query("chat_scope:c2"))
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(
        ids(&store.search_messages(query("blue-green")).unwrap()),
        [phrase]
    );
    assert!(
        store
            .search_messages(query("green-blue"))
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(
        ids(&store.search_messages(query("! bridge")).unwrap()),
        [phrase]
    );
    assert!(
        store
            .search_messages(query("... -- ***"))
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        store
            .search_messages(query("\n  \t"))
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn unicode_cases_diacritics_and_exact_cjk_token_without_segmentation_claims() {
    let (_scratch, mut store) = fixture();
    let accented = store
        .enqueue_text(outbound(1, "a", "Café Ångström ṩand. ПРИВЕТ"))
        .unwrap();
    let decomposed = store.enqueue_text(outbound(1, "b", "Cafe\u{301}")).unwrap();
    let east = store.enqueue_text(outbound(2, "c", "東京 京都")).unwrap();
    assert_eq!(
        ids(&store.search_messages(query("CAFE")).unwrap()),
        [decomposed, accented]
    );
    assert_eq!(
        ids(&store
            .search_messages(query("angstrom sand привет"))
            .unwrap()),
        [accented]
    );
    assert_eq!(ids(&store.search_messages(query("東京")).unwrap()), [east]);
    assert!(store.search_messages(query("京")).unwrap().rows.is_empty());
}

#[test]
fn validates_limits_byte_bounds_and_scope_before_querying() {
    let (_scratch, store) = fixture();
    let too_long = "ĝ".repeat(MAX_QUERY_BYTES / 2 + 1);
    let too_many = "x ".repeat(MAX_TERMS + 1);
    for bad in [
        query(&too_long),
        query(&too_many),
        query("nul\0value"),
        query("bell\x07value"),
        SearchText {
            conversation: Some(0),
            ..query("hello")
        },
        SearchText {
            conversation: Some(-1),
            ..query("hello")
        },
        SearchText {
            before: Some(0),
            ..query("hello")
        },
        SearchText {
            before: Some(-1),
            ..query("hello")
        },
        SearchText {
            limit: 0,
            ..query("hello")
        },
        SearchText {
            limit: MAX_RESULTS + 1,
            ..query("hello")
        },
    ] {
        assert!(matches!(store.search_messages(bad), Err(Error::Invalid(_))));
    }
    assert!(
        store
            .search_messages(query(&"x".repeat(MAX_QUERY_BYTES)))
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn both_directions_index_once_and_scoped_keyset_is_stable_on_append() {
    let (scratch, mut store) = fixture();
    let earliest = store
        .enqueue_text(outbound(1, "a", "Hiking roster"))
        .unwrap();
    let other_chat = store
        .enqueue_text(outbound(2, "b", "Hiking meetup"))
        .unwrap();
    let inbound = InboundText {
        reply_to: Some(earliest),
        ..incoming(1, "Hiking path")
    };
    let InboundReceipt::Applied(received) = store.ingest_text(inbound).unwrap() else {
        panic!()
    };
    let latest = store.enqueue_text(outbound(1, "d", "Hiking gear")).unwrap();
    let scoped = SearchText {
        conversation: Some(1),
        limit: 2,
        ..query("hiking")
    };
    let page = store.search_messages(scoped).unwrap();
    assert_eq!(ids(&page), [latest, received]);
    assert_eq!(page.next_before, Some(received));
    assert_eq!(page.rows[1].delivery, Delivery::Received);
    assert_eq!(page.rows[1].reply_to, Some(earliest));
    let after_anchor = store
        .enqueue_text(outbound(1, "new", "Hiking news"))
        .unwrap();
    assert_eq!(
        ids(&store.search_messages(query("hiking")).unwrap()),
        [after_anchor, latest, received, other_chat, earliest]
    );
    let older = store
        .search_messages(SearchText {
            before: page.next_before,
            ..scoped
        })
        .unwrap();
    assert_eq!(ids(&older), [earliest]);
    assert_eq!(older.next_before, None);
    assert!(
        store
            .search_messages(SearchText {
                conversation: Some(999),
                ..scoped
            })
            .unwrap()
            .rows
            .is_empty()
    );
    drop(store);

    let mut reopened = Store::open(&scratch.path().join("fixture")).unwrap();
    assert_eq!(
        reopened.ingest_text(inbound).unwrap(),
        InboundReceipt::Replayed(received)
    );
    assert_eq!(
        reopened
            .enqueue_text(outbound(1, "a", "Hiking roster"))
            .unwrap(),
        earliest
    );
    assert_eq!(
        ids(&reopened
            .search_messages(SearchText { limit: 4, ..scoped })
            .unwrap()),
        [after_anchor, latest, received, earliest]
    );
    assert_eq!(
        reopened
            .search_messages(SearchText { limit: 4, ..scoped })
            .unwrap()
            .next_before,
        None
    );
    let fts_records: i64 = reopened
        .conn
        .query_row("SELECT count(*) FROM message_fts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(fts_records, 5);
}

#[test]
fn insertion_and_index_roll_back_together_for_both_directions() {
    let (_scratch, mut store) = fixture();
    for table in ["outbox", "inbound_events"] {
        store
            .conn
            .execute_batch(&format!(
                "CREATE TEMP TRIGGER fail BEFORE INSERT ON {table}
             BEGIN SELECT RAISE(ABORT,'synthetic late write failure'); END;"
            ))
            .unwrap();
        let result = if table == "outbox" {
            store
                .enqueue_text(outbound(1, "out", "phantom result"))
                .map(|_| ())
        } else {
            store.ingest_text(incoming(1, "phantom result")).map(|_| ())
        };
        assert!(matches!(result, Err(Error::Sql(_))));
        assert!(
            store
                .search_messages(query("phantom"))
                .unwrap()
                .rows
                .is_empty()
        );
        assert!(store.page(1, None, 20).unwrap().is_empty());
        assert_eq!(store.inbound_cursor("sample-stream").unwrap(), 0);
        store.conn.execute_batch("DROP TRIGGER fail").unwrap();
    }

    store.conn.execute_batch("DROP TABLE message_fts").unwrap();
    assert!(matches!(
        store.enqueue_text(outbound(1, "out", "lost index")),
        Err(Error::Sql(_))
    ));
    assert!(matches!(
        store.ingest_text(incoming(1, "lost index")),
        Err(Error::Sql(_))
    ));
    assert!(store.page(1, None, 20).unwrap().is_empty());
    assert_eq!(store.inbound_cursor("sample-stream").unwrap(), 0);
}

fn v2_fixture(directory: &std::path::Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(private_profile(directory).unwrap()).unwrap();
    conn.execute_batch(INITIAL).unwrap();
    conn.execute_batch(INBOUND).unwrap();
    conn.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 2).unwrap();
    conn
}

#[test]
fn migration_backfills_predecessor_inbound_and_outbound_without_changing_ids() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("snapshot");
    let old = v2_fixture(&path);
    old.execute_batch(FIXTURE_RECEIPTS).unwrap();
    old.pragma_update(None, "user_version", 3).unwrap();
    old.execute_batch(
        "INSERT INTO conversations VALUES (1,'Fictitious predecessor');
         INSERT INTO messages VALUES (15,1,'prior-write','older star',NULL,1000),
                                     (31,1,'/inbound/sample-stream/1','incoming star',15,0);
         INSERT INTO outbox(message_id,phase,ready_ms) VALUES (15,4,1);
         INSERT INTO fixture_receipt_rosters VALUES (15,1);
         INSERT INTO fixture_receipt_members VALUES (15,8,2);
         INSERT INTO inbound_streams VALUES ('sample-stream',1);
         INSERT INTO inbound_events VALUES ('sample-stream',1,'sample-event',31);",
    )
    .unwrap();
    drop(old);
    let mut store = Store::open(&path).unwrap();
    let rows = store.search_messages(query("STAR")).unwrap().rows;
    assert_eq!(
        rows.iter().map(|m| (m.id, m.delivery)).collect::<Vec<_>>(),
        [(31, Delivery::Received), (15, Delivery::Confirmed)]
    );
    assert_eq!(
        store
            .ingest_text(InboundText {
                reply_to: Some(15),
                ..incoming(1, "incoming star")
            })
            .unwrap(),
        InboundReceipt::Replayed(31)
    );
    assert_eq!(store.inbound_cursor("sample-stream").unwrap(), 1);
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT progress FROM fixture_receipt_members WHERE message_id=15 AND recipient=8",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );
    let version: i64 = store
        .conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, crate::SCHEMA);
}

#[test]
fn large_fixture_scoped_tail_and_global_pages_have_no_duplicates() {
    const TOTAL: i64 = 24_000;
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("large");
    let old = v2_fixture(&path);
    old.execute_batch("INSERT INTO conversations VALUES (1,'One'),(2,'Two');")
        .unwrap();
    old.execute_batch(&format!(
        "BEGIN;
         WITH RECURSIVE fixture(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM fixture WHERE i<{TOTAL})
         INSERT INTO messages(id,conversation_id,request_key,body,created_ms)
             SELECT i,(i % 2)+1,'fixture-' || i,'common fixture word ' || i,i FROM fixture;
         INSERT INTO outbox(message_id,phase,ready_ms) SELECT id,4,0 FROM messages;
         COMMIT;"
    ))
    .unwrap();
    drop(old);
    let first = std::time::Instant::now();
    let store = Store::open(&path).unwrap();
    let migrate = first.elapsed();
    let first = std::time::Instant::now();
    let mut rows = Vec::new();
    let mut tail = Some(300);
    for _ in 0..3 {
        let page = store
            .search_messages(SearchText {
                conversation: Some(1),
                before: tail,
                limit: 50,
                ..query("fixture")
            })
            .unwrap();
        rows.extend(ids(&page));
        tail = page.next_before;
    }
    assert_eq!(
        rows,
        (1..300).rev().filter(|id| id % 2 == 0).collect::<Vec<_>>()
    );
    assert_eq!(tail, None);
    let elapsed = first.elapsed();
    let latest = store
        .search_messages(SearchText {
            limit: 100,
            ..query("common")
        })
        .unwrap();
    assert_eq!(ids(&latest), (TOTAL - 99..=TOTAL).rev().collect::<Vec<_>>());
    assert_eq!(latest.next_before, Some(TOTAL - 99));
    println!(
        "synthetic {TOTAL} rows: indexing migration {:?}, 3 scoped old pages {:?}",
        migrate, elapsed
    );
}

#[test]
fn search_does_not_silently_guess_delivery_or_ignore_an_orphaned_posting() {
    let (_root, mut store) = fixture();
    let id = store
        .enqueue_text(outbound(1, "candidate", "fixture"))
        .unwrap();
    store
        .conn
        .execute_batch("PRAGMA ignore_check_constraints = true")
        .unwrap();
    store
        .conn
        .execute("UPDATE outbox SET phase=6 WHERE message_id=?1", [id])
        .unwrap();
    assert!(matches!(
        store.search_messages(query("fixture")),
        Err(Error::Sql(_))
    ));
    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [id])
        .unwrap();
    assert!(matches!(
        store.search_messages(query("fixture")),
        Err(Error::Sql(_))
    ));
    store
        .conn
        .execute("DELETE FROM messages WHERE id=?1", [id])
        .unwrap();
    assert!(matches!(
        store.search_messages(query("fixture")),
        Err(Error::Sql(_))
    ));
}

#[test]
fn colliding_index_schema_refuses_the_upgrade_and_keeps_the_v3_marker() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("collision");
    let old = v2_fixture(&path);
    old.execute_batch(FIXTURE_RECEIPTS).unwrap();
    old.pragma_update(None, "user_version", 3).unwrap();
    old.execute_batch("CREATE TABLE message_fts (placeholder TEXT); INSERT INTO message_fts VALUES ('prior table');").unwrap();
    drop(old);
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    let db = rusqlite::Connection::open(path.join(crate::NAME)).unwrap();
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 3);
    let existing: String = db
        .query_row("SELECT placeholder FROM message_fts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(existing, "prior table");
}
