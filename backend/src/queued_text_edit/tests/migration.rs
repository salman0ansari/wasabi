use std::{fs, path::Path};

use super::*;
use crate::APPLICATION_ID;

const PREDECESSOR: [&str; 16] = [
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
];

fn schema(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn predecessor(path: &Path) -> Store {
    // Real v16 SQL, not a v17 schema with its version number relabelled.
    let file = crate::private_profile(path).unwrap();
    let mut conn = Connection::open(file).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.pragma_update(None, "trusted_schema", false).unwrap();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    for script in PREDECESSOR {
        tx.execute_batch(script).unwrap();
    }
    tx.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    tx.pragma_update(None, "user_version", 16).unwrap();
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

fn predecessor_forward(
    old: &mut Store,
    source: MessageId,
    body: &str,
    key: &str,
    now_ms: i64,
) -> MessageId {
    // Independently encode the exact original v16 receipt format. Do not
    // derive this value through the v17 source fingerprint or receipt helpers.
    let mut intent = Sha256::new();
    intent.update(b"wasabi/forward-text/receipt/v1\0");
    intent.update(old.profile);
    intent.update(1_i64.to_be_bytes());
    intent.update(source.to_be_bytes());
    intent.update(Sha256::digest(body.as_bytes()));
    intent.update(2_i64.to_be_bytes());
    intent.update(now_ms.to_be_bytes());
    let intent: [u8; 32] = intent.finalize().into();
    let tx = old
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let forwarded = crate::insert_text_outbox(
        &tx,
        SendText {
            conversation: 2,
            request_key: key,
            text: body,
            reply_to: None,
            now_ms,
        },
    )
    .unwrap();
    tx.execute(
        "INSERT INTO forward_text_enqueues(message_id,conversation_id,intent) VALUES(?1,?2,?3)",
        params![forwarded, 2, intent],
    )
    .unwrap();
    tx.commit().unwrap();
    forwarded
}

#[test]
fn genuine_v16_reopen_preserves_forward_receipt_original_payload_fts_and_profile() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("v16");
    let mut old = predecessor(&path);
    old.put_conversation(1, "Vintage source").unwrap();
    old.put_conversation(2, "Vintage destination").unwrap();
    let ordinary = send("v16-ordinary", "cinnamon");
    let id = old.enqueue_text(ordinary).unwrap();
    let forwarded = predecessor_forward(&mut old, id, ordinary.text, "v16-forward", 8);
    let saved_draft = old
        .save_draft(old.draft(1).unwrap().version, "v16 unsent text", Some(id))
        .unwrap();
    let prefs = old
        .update_conversation(1, 0, Change::Favourite(true))
        .unwrap();
    let star_token = old.message_star(1, id).unwrap().version;
    old.set_message_star(star_token, true).unwrap();
    let star = old.message_star(1, id).unwrap();
    let old_profile = old.profile;
    let older_posting: i64 = old.conn.query_row(
        "SELECT rowid FROM message_fts WHERE message_fts MATCH 'body:cinnamon AND chat_scope:c1'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(older_posting, id);
    assert_eq!(schema(&old.conn), 16);
    assert!(
        old.conn
            .prepare("SELECT * FROM message_text_edits")
            .is_err()
    );
    drop(old);

    let mut store = Store::open(&path).unwrap();
    assert_eq!(schema(&store.conn), crate::SCHEMA);
    assert_eq!(store.profile, old_profile);
    assert_eq!(
        store
            .conn
            .query_row("SELECT COUNT(*) FROM message_text_edits", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(fts(&store, "cinnamon", Some(1)), [id]);
    assert_eq!(fts(&store, "cinnamon", Some(2)), [forwarded]);
    let unedited = store.context_around(1, id, 0).unwrap();
    assert!(!unedited.rows[0].edited_locally);
    assert_eq!(unedited.rows[0].body, ordinary.text);
    assert_eq!(store.enqueue_text(ordinary).unwrap(), id);
    assert_eq!(store.conversation_preferences(1).unwrap(), prefs);
    assert_eq!(store.draft(1).unwrap(), saved_draft);
    assert_eq!(store.message_star(1, id).unwrap(), star);

    let request = ForwardText {
        source: store.forward_source(1, id).unwrap(),
        destination: store.forward_destination(2).unwrap(),
        request_key: "v16-forward",
        now_ms: 8,
    };
    assert_eq!(
        store.forward_receipt(request).unwrap(),
        ForwardReceipt::Stored { message: forwarded }
    );
    let initial = current(&store, id);
    assert!(matches!(
        edit(&mut store, initial.version, "cardamom"),
        EditQueuedTextOutcome::Applied(_)
    ));
    drop(store);

    let mut reopened = Store::open(&path).unwrap();
    assert_eq!(
        reopened.enqueue_forward_text(request).unwrap(),
        ForwardOutcome::AlreadyStored { message: forwarded }
    );
    assert_eq!(reopened.enqueue_text(ordinary).unwrap(), id);
    assert!(matches!(
        reopened.enqueue_text(SendText {
            text: "cardamom",
            ..ordinary
        }),
        Err(Error::Conflict)
    ));
    assert_eq!(reopened.draft(1).unwrap(), saved_draft);
    assert_eq!(fts(&reopened, "cardamom", Some(1)), [id]);
    assert!(fts(&reopened, "cinnamon", Some(1)).is_empty());
    assert_eq!(fts(&reopened, "cinnamon", Some(2)), [forwarded]);
}

#[test]
fn v17_creation_collision_preserves_exact_v16_bytes_and_canonical_posting() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("collision");
    let mut old = predecessor(&path);
    old.put_conversation(1, "Vintage isolated fixture").unwrap();
    let id = old
        .enqueue_text(send("collision-text", "poppyseed"))
        .unwrap();
    old.conn
        .execute_batch(
            "CREATE TABLE message_text_edits(sentinel TEXT NOT NULL);
         INSERT INTO message_text_edits VALUES('private old table');",
        )
        .unwrap();
    drop(old);
    let file = path.join(crate::NAME);
    let before = fs::read(&file).unwrap();
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    assert_eq!(fs::read(&file).unwrap(), before);
    let verified = Connection::open(&file).unwrap();
    assert_eq!(schema(&verified), 16);
    assert_eq!(
        verified
            .query_row("SELECT sentinel FROM message_text_edits", [], |row| row
                .get::<_, String>(
                0
            ))
            .unwrap(),
        "private old table"
    );
    assert_eq!(
        verified
            .query_row("SELECT body FROM messages WHERE id=?1", [id], |row| row
                .get::<_, String>(
                0
            ))
            .unwrap(),
        "poppyseed"
    );
    assert_eq!(verified.query_row(
        "SELECT rowid FROM message_fts WHERE message_fts MATCH 'body:poppyseed AND chat_scope:c1'", [], |row| row.get::<_, i64>(0),
    ).unwrap(), id);
}
