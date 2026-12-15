use std::{fs, path::Path};

use super::*;
use crate::APPLICATION_ID;

const PREDECESSOR: [&str; 17] = [
    include_str!("../../../migrations/0001-initial.sql"),
    include_str!("../../../migrations/0002-inbound.sql"),
    include_str!("../../../migrations/0003-fixture-receipts.sql"),
    include_str!("../../../migrations/0004-search.sql"),
    include_str!("../../../migrations/0005-inbox-state.sql"),
    include_str!("../../../migrations/0006-group-roster.sql"),
    include_str!("../../../migrations/0007-image-messages.sql"),
    include_str!("../../../migrations/0008-group-polls.sql"),
    include_str!("../../../migrations/0009-drafts.sql"),
    include_str!("../../../migrations/0010-fixture-poll-discovery.sql"),
    include_str!("../../../migrations/0011-desktop-preferences.sql"),
    include_str!("../../../migrations/0012-reading-position.sql"),
    include_str!("../../../migrations/0013-local-chat-creations.sql"),
    include_str!("../../../migrations/0014-message-stars.sql"),
    include_str!("../../../migrations/0015-conversation-favourites.sql"),
    include_str!("../../../migrations/0016-forward-text.sql"),
    include_str!("../../../migrations/0017-queued-text-edits.sql"),
];

fn version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn from_v17_sql(path: &Path) -> Store {
    // Build actual previous DDL, not a v18 schema with its PRAGMA relabeled.
    let file = crate::private_profile(path).unwrap();
    let mut conn = Connection::open(file).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.pragma_update(None, "trusted_schema", false).unwrap();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    for migration in PREDECESSOR {
        tx.execute_batch(migration).unwrap();
    }
    tx.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    tx.pragma_update(None, "user_version", 17).unwrap();
    tx.commit().unwrap();
    let profile = conn
        .query_row(
            "SELECT token_scope FROM profile WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    Store {
        conn,
        profile,
        #[cfg(target_os = "linux")]
        attachment_profile: None,
    }
}

#[test]
fn genuine_v17_reopens_edit_index_draft_provenance_outbox_lease_and_profile() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("version-17");
    let mut v17 = from_v17_sql(&path);
    v17.put_conversation(1, "Old profile excerpt").unwrap();
    v17.put_conversation(2, "Other offline chat").unwrap();
    let original = send(1, "before-v18", "pineoriginal");
    let id = v17.enqueue_text(original).unwrap();
    let saved = v17
        .save_draft(v17.draft(1).unwrap().version, "first draft", Some(id))
        .unwrap();
    let consume = EnqueueDraft {
        version: saved.version,
        request_key: "old-draft",
        now_ms: 7,
    };
    let draft_message = v17.enqueue_draft(consume).unwrap();
    let new_draft = v17
        .save_draft(v17.draft(1).unwrap().version, "leave this draft", None)
        .unwrap();
    let star = v17.message_star(1, id).unwrap();
    v17.set_message_star(star.version, true).unwrap();
    let star = v17.message_star(1, id).unwrap();
    let prefs = v17
        .update_conversation(1, 0, Change::Favourite(true))
        .unwrap();

    // Seed actual v17 edit/index and live lease layout without calling the
    // v18-aware read/claim paths on an intentionally older schema.
    let leased = v17
        .enqueue_text(send(2, "old-inflight", "old leased"))
        .unwrap();
    let tx = v17
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    tx.execute(
        "UPDATE outbox SET phase=1,attempt=1,leased_ms=8,deadline_ms=13 WHERE message_id=?1",
        [leased],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO message_fts(message_fts,rowid,body,chat_scope)
         VALUES('delete',?1,?2,'c1')",
        params![id, original.text],
    )
    .unwrap();
    crate::search::index_text(&tx, id, 1, "pinerevised").unwrap();
    tx.execute(
        "INSERT INTO message_text_edits(message_id,conversation_id,revision,body,edited_ms)
         VALUES(?1,1,1,'pinerevised',8)",
        [id],
    )
    .unwrap();
    tx.commit().unwrap();
    assert_eq!(version(&v17.conn), 17);
    assert!(
        v17.conn
            .prepare("SELECT canceled_local_ms FROM outbox")
            .is_err()
    );
    let scope = v17.profile;
    drop(v17);

    let mut reopened = Store::open(&path).unwrap();
    assert_eq!(version(&reopened.conn), crate::SCHEMA);
    assert_eq!(reopened.profile, scope);
    let null_markers = reopened
        .conn
        .query_row(
            "SELECT count(*) FROM outbox WHERE canceled_local_ms IS NULL",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(null_markers, 3);
    assert_eq!(reopened.draft(1).unwrap(), new_draft);
    assert_eq!(reopened.message_star(1, id).unwrap(), star);
    assert_eq!(reopened.conversation_preferences(1).unwrap(), prefs);
    let candidate = prepare(&reopened, 1, id);
    assert_eq!(candidate.text, "pinerevised");
    assert!(reopened.context_around(1, id, 0).unwrap().rows[0].edited_locally);
    assert_eq!(reopened.enqueue_text(original).unwrap(), id);
    assert_eq!(reopened.enqueue_draft(consume).unwrap(), draft_message);
    assert_eq!(reopened.draft(1).unwrap(), new_draft);
    assert_eq!(
        reopened.context_around(2, leased, 0).unwrap().rows[0].delivery,
        Delivery::Leased
    );
    assert_eq!(reopened.expire_leases(12).unwrap(), 0);
    assert_eq!(reopened.expire_leases(13).unwrap(), 1);
    assert_eq!(
        reopened.context_around(2, leased, 0).unwrap().rows[0].delivery,
        Delivery::Uncertain
    );
    assert!(
        reopened
            .prepare_queued_text_cancel(2, leased)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        reopened
            .cancel_queued_text(intent(candidate.version))
            .unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    assert!(matches!(
        reopened.reconcile(id, Reconciled::NonAcceptanceConfirmed, 13),
        Err(Error::NotUncertain)
    ));
    assert_eq!(
        reopened.claim_next(13, 5).unwrap().unwrap().message.id,
        draft_message
    );
    let violations = reopened
        .conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
    assert_eq!(violations, 0);
    drop(reopened);

    let reopened = Store::open(&path).unwrap();
    assert_eq!(version(&reopened.conn), crate::SCHEMA);
    assert_eq!(
        reopened.read_queued_text_cancel(candidate.version).unwrap(),
        CancelQueuedTextReadback::CanceledLocally
    );
    let indexed = reopened
        .search_messages(SearchText {
            query: "pinerevised",
            conversation: Some(1),
            before: None,
            limit: 10,
        })
        .unwrap();
    assert_eq!(indexed.rows.len(), 1);
    assert_eq!(indexed.rows[0].id, id);
    assert_eq!(indexed.rows[0].delivery, Delivery::CanceledLocally);
}

#[test]
fn either_v18_schema_collision_rolls_back_prior_ddl_and_leaves_v17_bytes() {
    for (fixture_sql, preexisting_marker) in [
        (
            "CREATE TRIGGER outbox_canceled_local_once BEFORE UPDATE ON outbox
             BEGIN SELECT 1; END;",
            false,
        ),
        (
            "ALTER TABLE outbox ADD COLUMN canceled_local_ms INTEGER;
             UPDATE outbox SET canceled_local_ms=101;",
            true,
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("collision");
        let mut v17 = from_v17_sql(&path);
        v17.put_conversation(1, "Migration collision fixture")
            .unwrap();
        let message = v17.enqueue_text(send(1, "keep", "keepme")).unwrap();
        v17.conn.execute_batch(fixture_sql).unwrap();
        drop(v17);

        let file = path.join(crate::NAME);
        let before = fs::read(&file).unwrap();
        assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
        assert_eq!(fs::read(&file).unwrap(), before);

        let inspect = Connection::open(&file).unwrap();
        assert_eq!(version(&inspect), 17);
        assert_eq!(inspect.query_row(
            "SELECT count(*) FROM pragma_table_info('outbox') WHERE name='canceled_local_ms'",
            [], |r| r.get::<_, i64>(0)
        ).unwrap(), i64::from(preexisting_marker));
        if preexisting_marker {
            assert_eq!(
                inspect
                    .query_row(
                        "SELECT canceled_local_ms FROM outbox WHERE message_id=?1",
                        [message],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                101
            );
        }
        assert_eq!(inspect.query_row(
            "SELECT rowid FROM message_fts WHERE message_fts MATCH 'body:keepme AND chat_scope:c1'",
            [], |r| r.get::<_, i64>(0)
        ).unwrap(), message);
    }
}
