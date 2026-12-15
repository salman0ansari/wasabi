use std::{
    path::Path,
    sync::{Arc, Barrier},
};
use tempfile::TempDir;

use super::*;
use crate::{APPLICATION_ID, Delivery, INITIAL, NAME, Outcome, SendText, private_profile};

fn fixture() -> (TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("fixture")).unwrap();
    store.put_conversation(1, "Fictitious one").unwrap();
    store.put_conversation(2, "Fictitious two").unwrap();
    (root, store)
}

fn event(sequence: i64, event_key: &str) -> InboundText<'_> {
    InboundText {
        stream_key: "demo-stream",
        sequence,
        event_key,
        conversation: 1,
        text: "Fictitious payload",
        reply_to: None,
        created_ms: 100,
    }
}

fn send<'a>(key: &'a str, text: &'a str) -> SendText<'a> {
    SendText {
        request_key: key,
        conversation: 1,
        text,
        reply_to: None,
        now_ms: 12,
    }
}

fn applied(receipt: InboundReceipt) -> MessageId {
    match receipt {
        InboundReceipt::Applied(id) => id,
        _ => panic!("must create a receipt"),
    }
}

fn count(store: &Store, table: &str) -> i64 {
    store
        .conn
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn replay_preserves_time_reference_and_identity_after_restart_and_cursor_progress() {
    let (root, mut store) = fixture();
    let outgoing = store.enqueue_text(send("key", "Question")).unwrap();
    let initial = InboundText {
        reply_to: Some(outgoing),
        text: " Réponse 🫛\n",
        ..event(1, "key")
    };
    assert_eq!(store.inbound_cursor(initial.stream_key).unwrap(), 0);
    let id = applied(store.ingest_text(initial).unwrap());
    assert!(id > outgoing);
    let other = InboundText {
        conversation: 2,
        ..event(2, "independent-event")
    };
    let other_id = applied(store.ingest_text(other).unwrap());
    let cross_stream = InboundText {
        stream_key: "other-stream",
        conversation: 2,
        ..event(1, "key")
    };
    let cross_id = applied(store.ingest_text(cross_stream).unwrap());
    assert_ne!(cross_id, id);
    assert_eq!(store.inbound_cursor(initial.stream_key).unwrap(), 2);
    assert_eq!(store.inbound_cursor(cross_stream.stream_key).unwrap(), 1);
    assert_eq!(count(&store, "outbox"), 1);
    drop(store);

    let mut store = Store::open(&root.path().join("fixture")).unwrap();
    assert_eq!(
        store.ingest_text(initial).unwrap(),
        InboundReceipt::Replayed(id)
    );
    assert_eq!(
        store.ingest_text(other).unwrap(),
        InboundReceipt::Replayed(other_id)
    );
    assert_eq!(
        store.ingest_text(cross_stream).unwrap(),
        InboundReceipt::Replayed(cross_id)
    );
    assert_eq!(store.inbound_cursor(initial.stream_key).unwrap(), 2);
    let timeline = store.page(1, None, 20).unwrap();
    assert_eq!(timeline.len(), 2);
    assert_eq!(timeline[0].delivery, Delivery::Received);
    assert_eq!(timeline[0].created_ms, initial.created_ms);
    assert_eq!(timeline[0].body, initial.text);
    assert_eq!(timeline[0].reply_to, Some(outgoing));
    assert_eq!(timeline[1].delivery, Delivery::Queued);
    assert!(!format!("{:?}", timeline[0]).contains("Réponse"));
    assert!(matches!(
        store.enqueue_text(send("/inbound/demo-stream/1", "collision")),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn conflicts_and_gaps_do_not_advance_a_stream_or_defer_unknown_quotes() {
    let (_root, mut store) = fixture();
    let base = event(1, "first");
    assert!(matches!(
        store.ingest_text(event(4, "later")),
        Err(Error::InboundGap {
            expected: 1,
            found: 4
        })
    ));
    assert_eq!(count(&store, "inbound_streams"), 0);
    let id = applied(store.ingest_text(base).unwrap());
    for changed in [
        InboundText {
            text: "different",
            ..base
        },
        InboundText {
            event_key: "different-key",
            ..base
        },
        InboundText {
            conversation: 2,
            ..base
        },
        InboundText {
            created_ms: 101,
            ..base
        },
        InboundText {
            reply_to: Some(id),
            ..base
        },
        InboundText {
            sequence: 2,
            ..base
        },
        InboundText {
            sequence: 100,
            ..base
        },
    ] {
        assert!(matches!(store.ingest_text(changed), Err(Error::Conflict)));
    }
    let second = event(2, "second");
    for bad in [
        InboundText {
            reply_to: Some(2),
            ..second
        }, // forward reference
        InboundText {
            reply_to: Some(id),
            conversation: 2,
            ..second
        }, // cross-chat
        InboundText {
            conversation: 3,
            ..second
        },
    ] {
        assert!(matches!(
            store.ingest_text(bad),
            Err(Error::MissingReference)
        ));
    }
    assert!(matches!(
        store.ingest_text(event(3, "third")),
        Err(Error::InboundGap {
            expected: 2,
            found: 3
        })
    ));
    assert_eq!(store.inbound_cursor(base.stream_key).unwrap(), 1);
    assert_eq!(count(&store, "messages"), 1);
    let valid = InboundText {
        reply_to: Some(id),
        ..second
    };
    let following = applied(store.ingest_text(valid).unwrap());
    assert_eq!(store.page(1, None, 10).unwrap()[0].reply_to, Some(id));
    assert_eq!(
        store.ingest_text(valid).unwrap(),
        InboundReceipt::Replayed(following)
    );
    assert_eq!(store.inbound_cursor(base.stream_key).unwrap(), 2);
}

#[test]
fn invalid_input_does_not_leave_any_rows() {
    let (_root, mut store) = fixture();
    let base = event(1, "good");
    let long = "x".repeat(16_385);
    let long_key = "x".repeat(97);
    for bad in [
        InboundText {
            sequence: 0,
            ..base
        },
        InboundText {
            sequence: -1,
            ..base
        },
        InboundText {
            stream_key: "",
            ..base
        },
        InboundText {
            stream_key: "one/two",
            ..base
        },
        InboundText {
            stream_key: &long_key,
            ..base
        },
        InboundText {
            event_key: "é",
            ..base
        },
        InboundText {
            event_key: &long_key,
            ..base
        },
        InboundText {
            created_ms: -1,
            ..base
        },
        InboundText {
            conversation: 0,
            ..base
        },
        InboundText {
            reply_to: Some(0),
            ..base
        },
        InboundText {
            text: "\0oops",
            ..base
        },
        InboundText {
            text: "   \n ",
            ..base
        },
        InboundText {
            text: &long,
            ..base
        },
    ] {
        assert!(matches!(store.ingest_text(bad), Err(Error::Invalid(_))));
    }
    assert!(matches!(
        store.inbound_cursor("invalid/key"),
        Err(Error::Invalid(_))
    ));
    for table in ["messages", "inbound_events", "inbound_streams", "outbox"] {
        assert_eq!(count(&store, table), 0);
    }
}

#[test]
fn failure_during_receipt_or_cursor_update_rolls_back_everything() {
    let (_root, mut store) = fixture();
    for statement in [
        "CREATE TEMP TRIGGER fail BEFORE INSERT ON inbound_events",
        "CREATE TEMP TRIGGER fail BEFORE UPDATE ON inbound_streams",
    ] {
        store
            .conn
            .execute_batch(&format!(
                "{statement} BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;"
            ))
            .unwrap();
        assert!(matches!(
            store.ingest_text(event(1, "first")),
            Err(Error::Sql(_))
        ));
        assert_eq!(store.inbound_cursor("demo-stream").unwrap(), 0);
        assert_eq!(count(&store, "inbound_streams"), 0);
        assert_eq!(count(&store, "inbound_events"), 0);
        assert_eq!(count(&store, "messages"), 0);
        store.conn.execute_batch("DROP TRIGGER fail").unwrap();
    }
    let first = applied(store.ingest_text(event(1, "first")).unwrap());
    assert_eq!(store.inbound_cursor("demo-stream").unwrap(), 1);
    assert_eq!(count(&store, "messages"), 1);
    store.conn.execute_batch("CREATE TEMP TRIGGER fail BEFORE UPDATE ON inbound_streams BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;").unwrap();
    assert!(store.ingest_text(event(2, "second")).is_err());
    assert_eq!(store.inbound_cursor("demo-stream").unwrap(), 1);
    assert_eq!(store.page(1, None, 20).unwrap()[0].id, first);
    assert_eq!(count(&store, "inbound_events"), 1);
    store.conn.execute_batch("DROP TRIGGER fail").unwrap();
    assert!(matches!(
        store.ingest_text(event(2, "second")),
        Ok(InboundReceipt::Applied(_))
    ));
    assert_eq!(store.inbound_cursor("demo-stream").unwrap(), 2);
}

#[test]
fn independent_connections_serialize_exact_replay_and_competing_payload() {
    let (root, store) = fixture();
    let path = root.path().join("fixture");
    for (seq, key, texts) in [(1, "one", ["same", "same"]), (2, "two", ["left", "right"])] {
        let barrier = Arc::new(Barrier::new(2));
        let results = std::thread::scope(|scope| {
            let threads = texts.map(|text| {
                let barrier = Arc::clone(&barrier);
                let path = &path;
                scope.spawn(move || {
                    let mut session = Store::open(path).unwrap();
                    barrier.wait();
                    session.ingest_text(InboundText {
                        text,
                        ..event(seq, key)
                    })
                })
            });
            threads.map(|t| t.join().unwrap())
        });
        let accepted = results
            .iter()
            .find_map(|res| match res {
                Ok(InboundReceipt::Applied(id)) => Some(*id),
                _ => None,
            })
            .expect("one application");
        assert_eq!(
            results
                .iter()
                .filter(|res| matches!(res, Ok(InboundReceipt::Applied(_))))
                .count(),
            1
        );
        if seq == 1 {
            assert!(
                results
                    .iter()
                    .any(|res| matches!(res,Ok(InboundReceipt::Replayed(id)) if *id == accepted))
            );
        } else {
            assert!(
                results
                    .iter()
                    .any(|res| matches!(res, Err(Error::Conflict)))
            );
        }
        assert_eq!(store.inbound_cursor("demo-stream").unwrap(), seq);
        assert_eq!(count(&store, "messages"), seq);
    }
    assert_eq!(count(&store, "outbox"), 0);
}

#[test]
fn mixed_timeline_paginates_by_arrival_not_clock_and_keeps_outgoing_fifo() {
    let (_root, mut store) = fixture();
    let first = store.enqueue_text(send("one", "first")).unwrap();
    let older_clock = applied(
        store
            .ingest_text(InboundText {
                created_ms: 0,
                ..event(1, "incoming-a")
            })
            .unwrap(),
    );
    let second = store
        .enqueue_text(SendText {
            reply_to: Some(older_clock),
            ..send("two", "reply")
        })
        .unwrap();
    let newer_clock = applied(
        store
            .ingest_text(InboundText {
                created_ms: 999,
                reply_to: Some(second),
                ..event(2, "incoming-b")
            })
            .unwrap(),
    );
    let page = store.page(1, None, 2).unwrap();
    assert_eq!(
        page.iter().map(|m| (m.id, m.delivery)).collect::<Vec<_>>(),
        [
            (newer_clock, Delivery::Received),
            (second, Delivery::Queued)
        ]
    );
    let leased = store.claim_next(13, 100).unwrap().unwrap();
    assert_eq!(leased.message.id, first);
    assert!(store.claim_next(14, 100).unwrap().is_none());
    let new_latest = applied(store.ingest_text(event(3, "inbound-after-page")).unwrap());
    let older = store.page(1, Some(second), 2).unwrap();
    assert_eq!(
        older.iter().map(|m| m.id).collect::<Vec<_>>(),
        [older_clock, first]
    );
    assert!(new_latest > newer_clock);
    assert_eq!(store.page(1, None, 1).unwrap()[0].id, new_latest);
    store.finish(leased.token, Outcome::Confirmed, 15).unwrap();
    assert_eq!(
        store.claim_next(16, 100).unwrap().unwrap().message.id,
        second
    );
    assert_eq!(count(&store, "outbox"), 2);
    assert!(matches!(
        store.reconcile(new_latest, crate::Reconciled::AcceptanceConfirmed, 17),
        Err(Error::NotUncertain)
    ));
    assert!(
        store
            .conn
            .execute(
                "INSERT INTO outbox(message_id,phase,ready_ms) VALUES (?1,0,1)",
                [new_latest]
            )
            .is_err()
    );
    assert!(store.conn.execute(
        "INSERT INTO inbound_events(stream_key,sequence,event_key,message_id) VALUES ('demo-stream',4,'forged',?1)", [first]
    ).is_err());
}

#[test]
fn lost_receipt_and_unclassified_old_message_fail_closed() {
    let (_root, mut store) = fixture();
    let id = applied(store.ingest_text(event(1, "one")).unwrap());
    store
        .conn
        .execute("DELETE FROM inbound_events WHERE message_id=?1", [id])
        .unwrap();
    assert!(matches!(
        store.ingest_text(event(1, "one")),
        Err(Error::InboundLedger)
    ));
    assert_eq!(store.inbound_cursor("demo-stream").unwrap(), 1);
    assert!(matches!(store.page(1, None, 20), Err(Error::Sql(_))));
}

fn seed_0001(directory: &Path) -> Vec<u8> {
    let conn = rusqlite::Connection::open(private_profile(directory).unwrap()).unwrap();
    conn.execute_batch(INITIAL).unwrap();
    conn.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
    conn.execute_batch(
        "INSERT INTO conversations VALUES (1,'Fictitious prior chat');
         INSERT INTO messages(id,conversation_id,request_key,body,reply_message_id,created_ms)
            VALUES (12,1,'prior-a','one',NULL,1), (45,1,'prior-b','two',12,2);
         INSERT INTO outbox(message_id,phase,ready_ms) VALUES (12,4,1),(45,0,2);",
    )
    .unwrap();
    conn.query_row(
        "SELECT token_scope FROM profile WHERE singleton=1",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

#[test]
fn v1_migration_is_additive_preserves_profile_and_outbox_then_accepts_inbound() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("v1");
    let profile = seed_0001(&path);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.profile.as_slice(), profile);
    let v: i64 = store
        .conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(v, crate::SCHEMA);
    let page = store.page(1, None, 20).unwrap();
    assert_eq!(
        page.iter().map(|m| (m.id, m.delivery)).collect::<Vec<_>>(),
        [(45, Delivery::Queued), (12, Delivery::Confirmed)]
    );
    let received = applied(store.ingest_text(event(1, "from-v1")).unwrap());
    assert!(received > 45);
    assert_eq!(store.claim_next(12, 50).unwrap().unwrap().message.id, 45);
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.inbound_cursor("demo-stream").unwrap(), 1);
    let mixed = store.page(1, None, 20).unwrap();
    assert_eq!(
        mixed.iter().map(|m| (m.id, m.delivery)).collect::<Vec<_>>(),
        [
            (received, Delivery::Received),
            (45, Delivery::Leased),
            (12, Delivery::Confirmed)
        ]
    );
    assert_eq!(mixed[1].reply_to, Some(12));
}

#[test]
fn failed_migration_does_not_leave_partial_ddl_or_bump_version() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("v1");
    seed_0001(&path);
    let database = path.join(NAME);
    let conn = rusqlite::Connection::open(&database).unwrap();
    // Interfere with the last DDL statement so the new tables and triggers
    // have already run inside the transaction when the migration fails.
    conn.execute_batch("CREATE INDEX messages_conversation_timeline ON messages(id)")
        .unwrap();
    drop(conn);
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    let conn = rusqlite::Connection::open(database).unwrap();
    let found: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(found, 1);
    let added: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name LIKE 'inbound_%')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!added);
    let original: i64 = conn
        .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(original, 2);
}
