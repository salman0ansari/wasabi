use super::{Outcome, name, origin, rename};
use crate::{
    Error, SearchText, SendText, Store,
    inbox_state::Change,
    reading_positions::{ReadingOffset, ReadingPosition},
};
use rusqlite::{Connection, params};
use std::{fs, path::Path};

const V18: [&str; 18] = [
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
    include_str!("../../../migrations/0018-queued-text-cancel.sql"),
];

fn previous(path: &Path, label: &str) -> Store {
    let file = crate::private_profile(path).unwrap();
    let mut conn = Connection::open(file).unwrap();
    conn.pragma_update(None, "trusted_schema", false).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    let tx = conn.transaction().unwrap();
    for sql in V18 {
        tx.execute_batch(sql).unwrap();
    }
    tx.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    tx.pragma_update(None, "user_version", 18).unwrap();
    // Historical receipt has no name metadata; never use the newer Store
    // creation wrapper to seed a preceding profile.
    tx.execute(
        "INSERT INTO conversations(id,label) VALUES(1024,?1)",
        [label],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO local_chat_creations(request_key,conversation_id) VALUES(?1,1024)",
        [[21_u8; 16]],
    )
    .unwrap();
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
fn genuine_v18_backfill_preserves_creation_bytes_old_queue_draft_search_and_reading() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("v18");
    let mut prior = previous(&dir, "Retained original title");
    assert!(
        prior
            .conn
            .prepare("SELECT * FROM local_chat_names")
            .is_err()
    );
    let original_profile = prior.profile;
    let quote = prior
        .enqueue_text(SendText {
            conversation: 1024,
            request_key: "predecessor-chat-body",
            text: "ambersearch original text",
            reply_to: None,
            now_ms: 2,
        })
        .unwrap();
    let subsequent = prior
        .enqueue_text(SendText {
            conversation: 1024,
            request_key: "predecessor-following",
            text: "Another quoted local row",
            reply_to: Some(quote),
            now_ms: 2,
        })
        .unwrap();
    let prefs = prior
        .update_conversation(1024, 0, Change::Favourite(true))
        .unwrap();
    let draft = prior
        .save_draft(
            prior.draft(1024).unwrap().version,
            "Quoted local draft",
            Some(quote),
        )
        .unwrap();
    prior
        .save_reading_position(
            prior.reading_position(1024).unwrap().version,
            ReadingPosition::Anchor {
                message: quote,
                offset: ReadingOffset::new(-5).unwrap(),
            },
        )
        .unwrap();
    let reading = prior.reading_position(1024).unwrap();
    let old_rows = prior.page(1024, None, 4).unwrap();
    drop(prior);

    let mut store = Store::open(&dir).unwrap();
    assert_eq!(store.profile, original_profile);
    let initial = name(&store, 1024);
    assert_eq!(initial.chat.label, "Retained original title");
    assert_eq!(
        store
            .create_local_chat(origin(21, "Retained original title"))
            .unwrap(),
        initial.chat
    );
    assert!(matches!(
        rename(&mut store, &initial, "Current title, history retained"),
        Outcome::Renamed(_)
    ));
    assert_eq!(
        store
            .create_local_chat(origin(21, "Retained original title"))
            .unwrap()
            .label,
        "Current title, history retained"
    );
    assert_eq!(store.draft(1024).unwrap(), draft);
    assert_eq!(store.reading_position(1024).unwrap(), reading);
    assert_eq!(store.conversation_preferences(1024).unwrap(), prefs);
    assert_eq!(store.page(1024, None, 4).unwrap(), old_rows);
    let scoped = store
        .search_messages(SearchText {
            query: "ambersearch",
            conversation: Some(1024),
            before: None,
            limit: 8,
        })
        .unwrap();
    assert_eq!(scoped.rows[0].id, quote);
    let first = store.claim_next(3, 10).unwrap().unwrap();
    assert_eq!(first.message.id, quote);
    store
        .finish(first.token, crate::Outcome::Confirmed, 4)
        .unwrap();
    assert_eq!(
        store.claim_next(4, 10).unwrap().unwrap().message.id,
        subsequent
    );
}

#[test]
fn v18_collision_or_malformed_original_label_leaves_exact_predecessor_bytes() {
    let root = tempfile::tempdir().unwrap();
    for (case, collision) in [
        (
            "created-table-collision",
            Some(
                "CREATE TABLE local_chat_names(sentinel TEXT); INSERT INTO local_chat_names VALUES('preserved');",
            ),
        ),
        (
            "trigger-collision-after-backfill",
            Some(
                "CREATE TRIGGER local_chat_name_revision_guard BEFORE UPDATE ON conversations BEGIN SELECT 1; END;",
            ),
        ),
        ("invalid-name", None),
    ] {
        let dir = root.path().join(case);
        let fixture = previous(
            &dir,
            if collision.is_some() {
                "Sound label"
            } else {
                " malformed predecessor "
            },
        );
        if let Some(ddl) = collision {
            fixture.conn.execute_batch(ddl).unwrap();
        }
        drop(fixture);
        let file = dir.join(crate::NAME);
        let bytes = fs::read(&file).unwrap();
        let failed = Store::open(&dir);
        if collision.is_some() {
            assert!(matches!(failed, Err(Error::Sql(_))));
        } else {
            assert!(matches!(
                failed,
                Err(Error::Invalid("stored local chat creation name"))
            ));
        }
        assert_eq!(fs::read(&file).unwrap(), bytes);
        let check = Connection::open(&file).unwrap();
        assert_eq!(
            check
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            18
        );
        assert_eq!(
            check
                .query_row(
                    "SELECT conversation_id FROM local_chat_creations WHERE request_key=?1",
                    params![[21_u8; 16]],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1024
        );
    }
}

#[test]
fn v18_backfill_rejects_a_zero_short_or_non_blob_creation_key() {
    let root = tempfile::tempdir().unwrap();
    for (case, key) in [
        ("zero", rusqlite::types::Value::Blob(vec![0; 16])),
        ("short", rusqlite::types::Value::Blob(vec![1; 15])),
        (
            "text",
            rusqlite::types::Value::Text("abcdefghijklmnop".into()),
        ),
    ] {
        let dir = root.path().join(case);
        let fixture = previous(&dir, "Canonical title");
        fixture.conn.execute_batch(
            "ALTER TABLE local_chat_creations RENAME TO fixture_old_receipts;
             CREATE TABLE local_chat_creations(
                 request_key PRIMARY KEY, conversation_id INTEGER NOT NULL UNIQUE REFERENCES conversations(id)
             );",
        ).unwrap();
        fixture
            .conn
            .execute(
                "INSERT INTO local_chat_creations(request_key,conversation_id) VALUES(?1,1024)",
                [key],
            )
            .unwrap();
        drop(fixture);
        let file = dir.join(crate::NAME);
        let bytes = fs::read(&file).unwrap();
        assert!(matches!(
            Store::open(&dir),
            Err(Error::Invalid("stored local chat creation name"))
        ));
        assert_eq!(fs::read(file).unwrap(), bytes);
    }
}
