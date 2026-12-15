use super::*;
use crate::{Delivery, SearchText};
use std::sync::{Arc, Barrier};

fn fixture() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("draft-profile")).unwrap();
    store.put_conversation(1, "Fixture chat A").unwrap();
    store.put_conversation(2, "Fixture chat B").unwrap();
    (root, store)
}
fn direct(store: &mut Store, key: &str) -> MessageId {
    store
        .enqueue_text(SendText {
            conversation: 1,
            request_key: key,
            text: "Direct fixture text",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap()
}
fn search(store: &Store, phrase: &str) -> Vec<crate::Message> {
    store
        .search_messages(SearchText {
            query: phrase,
            conversation: Some(1),
            before: None,
            limit: 5,
        })
        .unwrap()
        .rows
}

#[test]
fn revision_zero_is_virtual_and_clear_tombstone_survives_reopen() {
    let (root, mut store) = fixture();
    let empty = store.draft(1).unwrap();
    assert_eq!(
        (empty.version.conversation(), empty.version.revision()),
        (1, 0)
    );
    assert!(empty.text.is_empty() && empty.reply_to.is_none());
    let saved = store
        .save_draft(empty.version, "  multiple\nlines  ", None)
        .unwrap();
    assert_eq!(saved.text, "  multiple\nlines  ");
    let cleared = store.save_draft(saved.version, "", None).unwrap();
    assert_eq!(cleared.version.revision(), 2);
    drop(store);
    let mut store = Store::open(&root.path().join("draft-profile")).unwrap();
    assert_eq!(store.draft(1).unwrap(), cleared);
    for stale in [empty.version, saved.version] {
        assert!(matches!(store.save_draft(stale, "stale", None),
            Err(DraftError::Stale { current }) if current == cleared));
    }
    let again = store.save_draft(cleared.version, "", None).unwrap();
    assert_eq!(again.version.revision(), 3);
    assert_eq!(store.draft(2).unwrap().version.revision(), 0);
}

#[test]
fn simultaneous_cas_edits_from_one_revision_have_one_winner() {
    let (root, left) = fixture();
    let right = Store::open(&root.path().join("draft-profile")).unwrap();
    let expected = left.draft(1).unwrap().version;
    let barrier = Arc::new(Barrier::new(3));
    let outcomes = std::thread::scope(|scope| {
        let writers = [(left, "first"), (right, "second")].map(|(mut store, body)| {
            let barrier = Arc::clone(&barrier);
            scope.spawn(move || {
                barrier.wait();
                store.save_draft(expected, body, None)
            })
        });
        barrier.wait();
        writers.map(|writer| writer.join().unwrap())
    });
    let (winner, stale) = match outcomes {
        [Ok(value), Err(DraftError::Stale { current })]
        | [Err(DraftError::Stale { current }), Ok(value)] => (value, current),
        values => panic!("expected a winner and a stale writer: {values:?}"),
    };
    assert_eq!(winner, stale);
    assert_eq!(winner.version.revision(), 1);
    assert_eq!(
        Store::open(&root.path().join("draft-profile"))
            .unwrap()
            .draft(1)
            .unwrap(),
        winner
    );
}

#[test]
fn rejects_cross_profile_tokens_and_cross_chat_quotes_without_mutation() {
    let (_root, mut store) = fixture();
    let (_other_root, mut other) = fixture();
    let quote = direct(&mut store, "local-quote");
    let a = store.draft(1).unwrap();
    let b = store.draft(2).unwrap();
    assert!(matches!(
        other.save_draft(a.version, "wrong profile", None),
        Err(DraftError::Store(Error::Invalid("draft version")))
    ));
    assert!(matches!(
        store.save_draft(b.version, "wrong chat", Some(quote)),
        Err(DraftError::Store(Error::MissingReference))
    ));
    assert_eq!(store.draft(2).unwrap(), b);
    let quote_only = store.save_draft(a.version, "", Some(quote)).unwrap();
    let cmd = EnqueueDraft {
        version: quote_only.version,
        request_key: "quote-only",
        now_ms: 2,
    };
    assert!(matches!(
        other.enqueue_draft(cmd),
        Err(DraftError::Store(Error::Invalid("draft version")))
    ));
    assert!(matches!(
        store.enqueue_draft(cmd),
        Err(DraftError::Store(Error::Invalid("message text")))
    ));
    assert_eq!(store.draft(1).unwrap(), quote_only);
    assert!(matches!(store.draft(91), Err(Error::MissingReference)));
}

#[test]
fn consume_indexes_quoted_text_once_and_exact_replay_never_touches_later_draft() {
    let (root, mut store) = fixture();
    let quote = direct(&mut store, "fixture-quoted");
    let draft = store
        .save_draft(
            store.draft(1).unwrap().version,
            "  Fixture violet\nsample  ",
            Some(quote),
        )
        .unwrap();
    let cmd = EnqueueDraft {
        version: draft.version,
        request_key: "consume-once",
        now_ms: 10,
    };
    let id = store.enqueue_draft(cmd).unwrap();
    let after = store.draft(1).unwrap();
    assert!(after.text.is_empty() && after.reply_to.is_none());
    assert_eq!(after.version.revision(), draft.version.revision() + 1);
    let rows = store.page(1, None, 10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].body, "Fixture violet\nsample");
    assert_eq!(
        (rows[0].id, rows[0].reply_to, rows[0].delivery),
        (id, Some(quote), Delivery::Queued)
    );
    assert_eq!(search(&store, "violet")[0].id, id);
    let later = store.save_draft(after.version, "new draft", None).unwrap();
    drop(store);
    let mut store = Store::open(&root.path().join("draft-profile")).unwrap();
    assert_eq!(store.enqueue_draft(cmd).unwrap(), id);
    assert_eq!(store.draft(1).unwrap(), later);
    for nonexact in [
        EnqueueDraft {
            version: later.version,
            ..cmd
        },
        EnqueueDraft { now_ms: 11, ..cmd },
        EnqueueDraft {
            version: store.draft(2).unwrap().version,
            ..cmd
        },
    ] {
        assert!(matches!(
            store.enqueue_draft(nonexact),
            Err(DraftError::Store(Error::Conflict))
        ));
    }
    assert!(
        matches!(store.enqueue_draft(EnqueueDraft { request_key: "different-key", ..cmd }),
        Err(DraftError::Stale { current }) if current == later)
    );
    assert_eq!(store.page(1, None, 10).unwrap().len(), 2);
}

#[test]
fn identical_direct_key_cannot_clear_a_draft_or_claim_its_receipt() {
    let (_root, mut store) = fixture();
    direct(&mut store, "already-used");
    let draft = store
        .save_draft(store.draft(1).unwrap().version, "Direct fixture text", None)
        .unwrap();
    assert!(matches!(
        store.enqueue_draft(EnqueueDraft {
            version: draft.version,
            request_key: "already-used",
            now_ms: 1
        }),
        Err(DraftError::Store(Error::Conflict))
    ));
    assert_eq!(store.page(1, None, 10).unwrap().len(), 1);
    assert_eq!(store.draft(1).unwrap(), draft);
    assert_eq!(
        store
            .conn
            .query_row("SELECT COUNT(*) FROM draft_enqueues", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn cancellation_at_clear_rolls_back_row_index_outbox_and_receipt() {
    let (_root, mut store) = fixture();
    let draft = store
        .save_draft(store.draft(1).unwrap().version, "fixture periwinkle", None)
        .unwrap();
    let cmd = EnqueueDraft {
        version: draft.version,
        request_key: "txn-test",
        now_ms: 73,
    };
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_clear BEFORE UPDATE ON conversation_drafts
         WHEN NEW.body='' BEGIN SELECT RAISE(ABORT, 'fixture fault'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.enqueue_draft(cmd),
        Err(DraftError::Store(Error::Sql(_)))
    ));
    assert_eq!(store.draft(1).unwrap(), draft);
    for table in ["messages", "outbox", "draft_enqueues"] {
        assert_eq!(
            store
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    assert!(search(&store, "periwinkle").is_empty());
    store.conn.execute_batch("DROP TRIGGER fail_clear").unwrap();
    assert!(store.enqueue_draft(cmd).is_ok());
}

#[test]
fn rejects_oversize_nul_and_revision_exhaustion_without_leaking_draft_debug() {
    let (_root, mut store) = fixture();
    let initial = store.draft(1).unwrap().version;
    for bad in ["\0".to_owned(), "🙂".repeat(4097)] {
        assert!(matches!(
            store.save_draft(initial, &bad, None),
            Err(DraftError::Store(Error::Invalid("draft text or quote")))
        ));
    }
    let at_limit = store.save_draft(initial, &"🙂".repeat(4096), None).unwrap();
    let secret = "private local fixture sentinel";
    let saved = store.save_draft(at_limit.version, secret, None).unwrap();
    let stale = store.save_draft(initial, "stale", None).unwrap_err();
    for description in [
        format!("{saved:?}"),
        format!("{stale:?}"),
        stale.to_string(),
    ] {
        assert!(!description.contains(secret));
        assert!(!description.contains("profile:"));
    }
    store
        .conn
        .execute("UPDATE conversation_drafts SET revision=?1", [i64::MAX])
        .unwrap();
    let max = store.draft(1).unwrap();
    assert!(matches!(
        store.save_draft(max.version, "", None),
        Err(DraftError::Store(Error::Invalid("draft revision")))
    ));
    assert!(matches!(
        store.enqueue_draft(EnqueueDraft {
            version: max.version,
            request_key: "exhausted",
            now_ms: 2
        }),
        Err(DraftError::Store(Error::Invalid("draft revision")))
    ));
    assert_eq!(store.draft(1).unwrap(), max);
    assert!(store.page(1, None, 10).unwrap().is_empty());
}

fn native_v8(root: &tempfile::TempDir, collide: bool) -> (std::path::PathBuf, [u8; 16]) {
    let path = root.path().join("native-v8-fixture");
    let conn = Connection::open(crate::private_profile(&path).unwrap()).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.execute_batch(crate::INITIAL).unwrap();
    conn.execute_batch(
        "INSERT INTO conversations(id,label) VALUES(1,'Existing fixture');
         INSERT INTO messages(id,conversation_id,request_key,body,created_ms) VALUES(5,1,'old-v8','Earlier caption fixture',7);
         INSERT INTO outbox(message_id,phase,ready_ms) VALUES(5,4,7);",
    ).unwrap();
    for sql in [
        crate::INBOUND,
        crate::FIXTURE_RECEIPTS,
        crate::search::MIGRATION,
        crate::inbox_state::MIGRATION,
        crate::FIXTURE_GROUPS,
        include_str!("../../migrations/0007-image-messages.sql"),
        include_str!("../../migrations/0008-group-polls.sql"),
    ] {
        conn.execute_batch(sql).unwrap();
    }
    conn.execute_batch(
        "INSERT INTO fixture_groups(conversation_id,revision) VALUES(1,1);
         INSERT INTO fixture_group_members(conversation_id,actor,role) VALUES(1,1,2);
         INSERT INTO fixture_group_polls(id,conversation_id,question,mode,created_ms,cutoff_ms,observed_ms)
             VALUES(17,1,'Earlier poll fixture',0,1,20,3);
         INSERT INTO fixture_poll_options(poll_id,ordinal,label) VALUES(17,1,'One'),(17,2,'Two');
         INSERT INTO fixture_poll_ballots(poll_id,conversation_id,voter,revision) VALUES(17,1,1,2);
         INSERT INTO fixture_poll_choices(poll_id,voter,ordinal) VALUES(17,1,2);",
    ).unwrap();
    conn.execute(
        "INSERT INTO message_images(message_id,digest,kind,byte_size) VALUES(5,?1,'image/png',500)",
        ["b".repeat(64)],
    )
    .unwrap();
    conn.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 8).unwrap();
    if collide {
        conn.execute_batch("CREATE TABLE draft_enqueues (sentinel INTEGER); INSERT INTO draft_enqueues VALUES(92);").unwrap();
    }
    let token = conn
        .query_row(
            "SELECT token_scope FROM profile WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    (path, token)
}

#[test]
fn v8_upgrade_preserves_profile_media_poll_and_search_content() {
    let root = tempfile::tempdir().unwrap();
    let (path, token) = native_v8(&root, false);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(
        store
            .conn
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        crate::SCHEMA
    );
    let empty = store.draft(1).unwrap();
    assert_eq!(
        (empty.version.profile, empty.version.revision()),
        (token, 0)
    );
    assert_eq!(search(&store, "Earlier caption")[0].id, 5);
    assert_eq!(
        store.page(1, None, 5).unwrap()[0].delivery,
        Delivery::Confirmed
    );
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT digest FROM message_images WHERE message_id=5",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "b".repeat(64)
    );
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT ordinal FROM fixture_poll_choices WHERE poll_id=17 AND voter=1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );
    let draft = store
        .save_draft(empty.version, "after eight", Some(5))
        .unwrap();
    let id = store
        .enqueue_draft(EnqueueDraft {
            version: draft.version,
            request_key: "post-upgrade",
            now_ms: 80,
        })
        .unwrap();
    assert_eq!(
        (
            store.page(1, None, 10).unwrap()[0].id,
            store.page(1, None, 10).unwrap()[0].reply_to
        ),
        (id, Some(5))
    );
}

#[test]
fn v9_object_collision_rolls_back_ddl_and_leaves_v8_marker() {
    let root = tempfile::tempdir().unwrap();
    let (path, _) = native_v8(&root, true);
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    let db = Connection::open(path.join(crate::NAME)).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        8
    );
    assert_eq!(
        db.query_row("SELECT sentinel FROM draft_enqueues", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        92
    );
    assert!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='conversation_drafts')",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap()
    );
    assert_eq!(
        db.query_row(
            "SELECT ordinal FROM fixture_poll_choices WHERE poll_id=17 AND voter=1",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}

#[test]
fn a_direct_submit_cannot_reuse_a_successfully_consumed_draft_key() {
    let (_root, mut store) = fixture();
    let initial = store.draft(1).unwrap();
    let stored = store
        .save_draft(initial.version, "same bytes", None)
        .unwrap();
    let request = EnqueueDraft {
        version: stored.version,
        request_key: "bound-to-draft",
        now_ms: 42,
    };
    let id = store.enqueue_draft(request).unwrap();
    assert!(matches!(
        store.enqueue_text(SendText {
            conversation: 1,
            request_key: request.request_key,
            text: "same bytes",
            reply_to: None,
            now_ms: 42,
        }),
        Err(Error::Conflict)
    ));
    assert_eq!(store.enqueue_draft(request).unwrap(), id);
    assert_eq!(store.page(1, None, 20).unwrap().len(), 1);
}
