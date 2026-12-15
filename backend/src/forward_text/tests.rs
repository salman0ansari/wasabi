use super::*;
use crate::{
    Delivery, InboundReceipt, InboundText, SearchText,
    drafts::{DraftError, EnqueueDraft},
    inbox_state::Change,
};

const COPY: &str = "  synthetic candlelight café  ";

fn setup() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("profile")).unwrap();
    for chat in 1..=3 {
        store.put_conversation(chat, "Synthetic").unwrap();
    }
    (root, store)
}

fn add(store: &mut Store, chat: ConversationId, key: &str, body: &str) -> MessageId {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text: body,
            reply_to: None,
            now_ms: 7,
        })
        .unwrap()
}

fn request<'a>(store: &Store, source: MessageId, key: &'a str) -> ForwardText<'a> {
    ForwardText {
        source: store.forward_source(1, source).unwrap(),
        destination: store.forward_destination(2).unwrap(),
        request_key: key,
        now_ms: 7,
    }
}

fn queued(outcome: ForwardOutcome) -> MessageId {
    let ForwardOutcome::QueuedLocally { message } = outcome else {
        panic!("expected the first local commit");
    };
    message
}

fn count(store: &Store, sql: &str) -> i64 {
    store.conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn search(store: &Store, chat: ConversationId, query: &str) -> Vec<crate::Message> {
    store
        .search_messages(SearchText {
            query,
            conversation: Some(chat),
            before: None,
            limit: 8,
        })
        .unwrap()
        .rows
}

#[test]
fn copies_exact_incoming_body_and_only_destination_marker() {
    let (root, mut store) = setup();
    let source_quote = add(&mut store, 1, "private-quote", "Unrelated canaryquote");
    let InboundReceipt::Applied(source) = store
        .ingest_text(InboundText {
            stream_key: "test-only",
            sequence: 1,
            event_key: "fixture-inbound",
            conversation: 1,
            text: COPY,
            reply_to: Some(source_quote),
            created_ms: 2,
        })
        .unwrap()
    else {
        panic!("expected the fixture inbound row");
    };
    let target_quote = add(&mut store, 2, "target-quote", "Destination seed");
    let source_draft = store
        .save_draft(store.draft(1).unwrap().version, "keep source", Some(source))
        .unwrap();
    let target_draft = store
        .save_draft(
            store.draft(2).unwrap().version,
            "keep target",
            Some(target_quote),
        )
        .unwrap();
    let old = store.page(1, None, 8).unwrap();
    let cmd = request(&store, source, "forward-quoted-inbound");
    let forwarded = queued(store.enqueue_forward_text(cmd).unwrap());
    let current = &store.page(2, None, 8).unwrap()[0];
    assert_eq!((current.id, current.conversation), (forwarded, 2));
    assert_eq!(current.body.as_bytes(), COPY.as_bytes());
    assert_eq!(current.reply_to, None);
    assert_eq!(current.delivery, Delivery::Queued);
    assert!(current.forwarded_locally);
    #[cfg(target_os = "linux")]
    assert!(current.image.is_none());
    assert!(!old[0].forwarded_locally);
    assert_eq!(store.page(1, None, 8).unwrap(), old);
    assert_eq!(store.draft(1).unwrap(), source_draft);
    assert_eq!(store.draft(2).unwrap(), target_draft);
    assert!(search(&store, 2, "canaryquote").is_empty());
    assert_eq!(
        search(&store, 2, "candlelight"),
        std::slice::from_ref(current)
    );
    let scoped = store
        .search_visible_messages(crate::VisibleSearchText {
            query: "candlelight",
            visibility: crate::SearchVisibility::Inbox,
            conversation: Some(2),
            before: None,
            limit: 8,
        })
        .unwrap();
    assert_eq!(scoped.rows, std::slice::from_ref(current));
    assert_eq!(
        store.context_around(2, forwarded, 0).unwrap().rows,
        std::slice::from_ref(current)
    );
    assert!(!format!("{:?}", cmd.source).contains("profile"));
    assert!(!format!("{:?}", cmd.destination).contains("conversation"));
    drop(store);

    let store = Store::open(&root.path().join("profile")).unwrap();
    assert!(store.page(2, None, 8).unwrap()[0].forwarded_locally);
    assert_eq!(store.draft(1).unwrap(), source_draft);
    assert_eq!(store.draft(2).unwrap(), target_draft);
}

#[test]
fn exact_replay_after_source_delete_is_inert_and_changes_are_conflicts() {
    let (root, mut store) = setup();
    let original = add(&mut store, 1, "original", COPY);
    let different = add(&mut store, 1, "different", COPY);
    let cmd = request(&store, original, "lost-ack-forward");
    let different = request(&store, different, cmd.request_key).source;
    let other_dest = store.forward_destination(3).unwrap();
    let forwarded = queued(store.enqueue_forward_text(cmd).unwrap());
    // Synthetic ordinary deletion; deliberately neither new receipt nor
    // destination body has a reference to the source row.
    store
        .conn
        .execute(
            "INSERT INTO message_fts(message_fts,rowid,body,chat_scope)
             VALUES('delete',?1,?2,'c1')",
            params![original, COPY],
        )
        .unwrap();
    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [original])
        .unwrap();
    store
        .conn
        .execute("DELETE FROM messages WHERE id=?1", [original])
        .unwrap();
    store
        .update_conversation(2, 0, Change::Archive(true))
        .unwrap();
    drop(store);

    let mut store = Store::open(&root.path().join("profile")).unwrap();
    assert_eq!(
        store.enqueue_forward_text(cmd).unwrap(),
        ForwardOutcome::AlreadyStored { message: forwarded }
    );
    assert_eq!(
        store.forward_receipt(cmd).unwrap(),
        ForwardReceipt::Stored { message: forwarded }
    );

    for changed in [
        ForwardText {
            source: different,
            ..cmd
        },
        ForwardText {
            destination: other_dest,
            ..cmd
        },
        ForwardText {
            now_ms: cmd.now_ms + 1,
            ..cmd
        },
    ] {
        assert!(matches!(
            store.enqueue_forward_text(changed),
            Err(Error::Conflict)
        ));
    }
    assert!(matches!(
        store.enqueue_forward_text(ForwardText {
            request_key: "new-key-no-source",
            destination: other_dest,
            ..cmd
        }),
        Err(Error::MissingReference)
    ));
    assert_eq!(store.page(2, None, 3).unwrap().len(), 1);
    assert_eq!(
        count(&store, "SELECT count(*) FROM forward_text_enqueues"),
        1
    );
}

#[test]
fn plain_and_draft_cannot_impersonate_a_forward_in_either_direction() {
    let (_root, mut store) = setup();
    let source = add(&mut store, 1, "ordinary-source", "same");
    let cmd = request(&store, source, "forward-first");
    queued(store.enqueue_forward_text(cmd).unwrap());
    let direct = SendText {
        conversation: 2,
        request_key: cmd.request_key,
        text: "same",
        reply_to: None,
        now_ms: cmd.now_ms,
    };
    assert!(matches!(store.enqueue_text(direct), Err(Error::Conflict)));
    store
        .enqueue_text(SendText {
            request_key: "ordinary-first",
            ..direct
        })
        .unwrap();
    assert!(matches!(
        store.enqueue_forward_text(ForwardText {
            request_key: "ordinary-first",
            ..cmd
        }),
        Err(Error::Conflict)
    ));

    let draft = store
        .save_draft(store.draft(2).unwrap().version, "same", None)
        .unwrap();
    let command = EnqueueDraft {
        version: draft.version,
        request_key: cmd.request_key,
        now_ms: cmd.now_ms,
    };
    assert!(matches!(
        store.enqueue_draft(command),
        Err(DraftError::Store(Error::Conflict))
    ));
    assert_eq!(store.draft(2).unwrap(), draft);
    store
        .enqueue_draft(EnqueueDraft {
            request_key: "draft-first",
            ..command
        })
        .unwrap();
    assert!(matches!(
        store.enqueue_forward_text(ForwardText {
            request_key: "draft-first",
            ..cmd
        }),
        Err(Error::Conflict)
    ));
    assert_eq!(
        count(&store, "SELECT count(*) FROM forward_text_enqueues"),
        1
    );
}

#[cfg(target_os = "linux")]
#[test]
fn png_caption_is_not_plain_source_and_image_keys_do_not_alias() {
    use crate::image_message::SendImage;
    let (_root, mut store) = setup();
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[17, 32, 49, 255]).unwrap();
    writer.finish().unwrap();
    let png = store.stage_image(&bytes[..], bytes.len() as u64).unwrap();
    let command = SendImage {
        conversation: 2,
        request_key: "image-first",
        caption: "caption",
        reply_to: None,
        now_ms: 7,
        image: png.id,
    };
    let id = store.enqueue_image(command).unwrap();
    assert!(matches!(
        store.forward_source(2, id),
        Err(Error::MissingReference)
    ));

    let source = add(&mut store, 1, "caption-as-text", "caption");
    let cmd = request(&store, source, command.request_key);
    assert!(matches!(
        store.enqueue_forward_text(cmd),
        Err(Error::Conflict)
    ));
    queued(
        store
            .enqueue_forward_text(ForwardText {
                request_key: "forward-not-image",
                ..cmd
            })
            .unwrap(),
    );
    assert!(matches!(
        store.enqueue_image(SendImage {
            request_key: "forward-not-image",
            ..command
        }),
        Err(Error::Conflict)
    ));
}

#[test]
fn wrong_profile_wrong_chat_changed_text_and_changed_destinations_are_rejected() {
    let (root, mut store) = setup();
    let source = add(&mut store, 1, "source", COPY);
    let cmd = request(&store, source, "guarded");
    assert!(matches!(
        store.forward_source(2, source),
        Err(Error::MissingReference)
    ));
    let mut other = Store::open(&root.path().join("other")).unwrap();
    other.put_conversation(1, "Same ID").unwrap();
    other.put_conversation(2, "Same ID").unwrap();
    let other_source = add(&mut other, 1, "source", COPY);
    assert_eq!(other_source, source);
    assert!(matches!(
        other.enqueue_forward_text(cmd),
        Err(Error::Invalid("forward scope"))
    ));
    assert!(matches!(
        store.enqueue_forward_text(ForwardText {
            destination: other.forward_destination(2).unwrap(),
            ..cmd
        }),
        Err(Error::Invalid("forward scope"))
    ));
    assert!(other.page(2, None, 1).unwrap().is_empty());

    let deleted = store.forward_destination(3).unwrap();
    store
        .conn
        .execute("DELETE FROM conversations WHERE id=3", [])
        .unwrap();
    assert!(matches!(
        store.enqueue_forward_text(ForwardText {
            destination: deleted,
            ..cmd
        }),
        Err(Error::MissingReference)
    ));
    let archived = store
        .update_conversation(2, 0, Change::Archive(true))
        .unwrap();
    assert!(matches!(
        store.enqueue_forward_text(cmd),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        store.forward_destination(2),
        Err(Error::MissingReference)
    ));
    store
        .update_conversation(2, archived.revision, Change::Archive(false))
        .unwrap();

    store
        .conn
        .execute("UPDATE messages SET body='different' WHERE id=?1", [source])
        .unwrap();
    assert!(matches!(
        store.enqueue_forward_text(cmd),
        Err(Error::Conflict)
    ));
    assert!(store.page(2, None, 8).unwrap().is_empty());
}

#[test]
fn capacity_and_rollback_do_not_leave_an_index_or_message_without_receipt() {
    let (_root, mut store) = setup();
    let source = add(&mut store, 1, "fixture-source", COPY);
    let cmd = request(&store, source, "receipt-write");
    let oversized_key = "a".repeat(97);
    assert!(matches!(
        store.enqueue_forward_text(ForwardText {
            request_key: &oversized_key,
            ..cmd
        }),
        Err(Error::Invalid("request key"))
    ));
    // Intentionally exceed byte size without exceeding the old SQL character
    // check; capability creation must not authorize it or load its text.
    let too_large: String = "é".repeat(8_193);
    store
        .conn
        .execute(
            "INSERT INTO messages(conversation_id,request_key,body,created_ms)
         VALUES (1,'oversized',?1,7)",
            [&too_large],
        )
        .unwrap();
    let bad = store.conn.last_insert_rowid();
    store
        .conn
        .execute(
            "INSERT INTO outbox(message_id,phase,ready_ms) VALUES (?1,0,7)",
            [bad],
        )
        .unwrap();
    assert!(matches!(
        store.forward_source(1, bad),
        Err(Error::MissingReference)
    ));

    store
        .conn
        .execute_batch(
            "CREATE TRIGGER deny_forward BEFORE INSERT ON forward_text_enqueues
         BEGIN SELECT RAISE(ABORT, 'synthetic receipt failure'); END;",
        )
        .unwrap();
    let before = count(&store, "SELECT count(*) FROM outbox");
    assert!(matches!(
        store.enqueue_forward_text(cmd),
        Err(Error::Sql(_))
    ));
    assert_eq!(count(&store, "SELECT count(*) FROM outbox"), before);
    assert_eq!(
        count(&store, "SELECT count(*) FROM forward_text_enqueues"),
        0
    );
    assert!(search(&store, 2, "candlelight").is_empty());
    assert!(store.page(2, None, 8).unwrap().is_empty());
    store
        .conn
        .execute_batch("DROP TRIGGER deny_forward")
        .unwrap();
    queued(store.enqueue_forward_text(cmd).unwrap());
    assert_eq!(search(&store, 2, "candlelight").len(), 1);
}

#[test]
fn actor_dropped_ack_and_normal_close_commit_once() {
    use crate::application::LocalApplication;
    let (root, mut store) = setup();
    let source = add(&mut store, 1, "actor-source", COPY);
    drop(store);
    let path = root.path().join("profile");
    let app = LocalApplication::start(path.clone()).unwrap();
    let cmd = ForwardText {
        source: app.forward_source(1, source).unwrap().wait().unwrap(),
        destination: app.forward_destination(2).unwrap().wait().unwrap(),
        request_key: "actor-forward",
        now_ms: 7,
    };
    // The read-only request is behind the accepted enqueue on the same
    // actor, even though the result receiver was deliberately dropped.
    assert_eq!(
        app.forward_receipt(cmd).unwrap().wait().unwrap(),
        ForwardReceipt::Missing
    );
    drop(app.enqueue_forward_text(cmd).unwrap());
    let ForwardReceipt::Stored {
        message: acknowledged,
    } = app.forward_receipt(cmd).unwrap().wait().unwrap()
    else {
        panic!("queued request must be visible to ordered receipt read");
    };

    app.close().unwrap();
    let reopened = LocalApplication::start(path).unwrap();
    let rows = reopened.page(2, None, 3).unwrap().wait().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, acknowledged);
    assert!(rows[0].forwarded_locally);
    assert_eq!(
        reopened.enqueue_forward_text(cmd).unwrap().wait().unwrap(),
        ForwardOutcome::AlreadyStored {
            message: rows[0].id
        }
    );
    reopened.close().unwrap();
}

#[test]
fn competing_writers_commit_the_same_operation_once() {
    use std::sync::{Arc, Barrier};
    use std::thread;
    let (root, mut store) = setup();
    let source = add(&mut store, 1, "race-source", COPY);
    let cmd = request(&store, source, "race-forward");
    let path = root.path().join("profile");
    drop(store);

    let barrier = Arc::new(Barrier::new(2));
    let writers = [Store::open(&path).unwrap(), Store::open(&path).unwrap()];
    let workers = writers
        .into_iter()
        .map(|mut writer| {
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                writer.enqueue_forward_text(cmd).unwrap()
            })
        })
        .collect::<Vec<_>>();
    let [first, second]: [ForwardOutcome; 2] = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    match (first, second) {
        (
            ForwardOutcome::QueuedLocally { message: inserted },
            ForwardOutcome::AlreadyStored { message: replayed },
        )
        | (
            ForwardOutcome::AlreadyStored { message: replayed },
            ForwardOutcome::QueuedLocally { message: inserted },
        ) => assert_eq!(inserted, replayed),
        other => panic!("exactly one operation must be queued: {other:?}"),
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(
        count(&store, "SELECT count(*) FROM forward_text_enqueues"),
        1
    );
    assert_eq!(search(&store, 2, "candlelight").len(), 1);
}

#[test]
fn receipt_is_read_only_and_conflict_is_not_missing() {
    let (_root, mut store) = setup();
    let source = add(&mut store, 1, "receipt-source", COPY);
    let request = request(&store, source, "read-only-proof");
    let ordinary = add(&mut store, 2, "ordinary-conflicting-key", COPY);
    let before = store.conn.total_changes();
    assert_eq!(
        store.forward_receipt(request).unwrap(),
        ForwardReceipt::Missing
    );
    assert!(matches!(
        store.forward_receipt(ForwardText {
            request_key: "ordinary-conflicting-key",
            ..request
        }),
        Err(Error::Conflict)
    ));
    assert_eq!(store.conn.total_changes(), before);
    assert_eq!(store.page(2, None, 3).unwrap()[0].id, ordinary);

    let stored = queued(store.enqueue_forward_text(request).unwrap());
    let after = store.conn.total_changes();
    assert_eq!(
        store.forward_receipt(request).unwrap(),
        ForwardReceipt::Stored { message: stored }
    );
    assert!(matches!(
        store.forward_receipt(ForwardText {
            now_ms: request.now_ms + 1,
            ..request
        }),
        Err(Error::Conflict)
    ));
    assert_eq!(store.conn.total_changes(), after);
}

fn native_v15(path: &std::path::Path) -> Store {
    let conn = Connection::open(crate::private_profile(path).unwrap()).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.pragma_update(None, "trusted_schema", false).unwrap();
    for migration in [
        crate::INITIAL,
        crate::INBOUND,
        crate::FIXTURE_RECEIPTS,
        crate::search::MIGRATION,
        crate::inbox_state::MIGRATION,
        crate::FIXTURE_GROUPS,
        crate::IMAGE_MESSAGES,
        crate::FIXTURE_GROUP_POLLS,
        crate::drafts::MIGRATION,
        crate::FIXTURE_POLL_DISCOVERY,
        crate::desktop_preferences::MIGRATION,
        crate::reading_positions::MIGRATION,
        crate::local_chats::MIGRATION,
        crate::message_stars::MIGRATION,
        crate::inbox_state::FAVOURITES_MIGRATION,
    ] {
        conn.execute_batch(migration).unwrap();
    }
    conn.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 15).unwrap();
    let profile = conn
        .query_row("SELECT token_scope FROM profile", [], |r| r.get(0))
        .unwrap();
    Store {
        conn,
        profile,
        #[cfg(target_os = "linux")]
        attachment_profile: None,
    }
}

fn schema(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
}

#[test]
fn genuine_v15_reopen_preserves_prior_keys_favourites_stars_drafts_and_index() {
    use super::fixtures as pre_forward;
    use crate::{inbox_state::Filter, message_stars::StarOutcome};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("native-v15");
    let mut old = native_v15(&path);
    old.put_conversation(1, "Original fixture").unwrap();
    old.put_conversation(2, "Destination fixture").unwrap();
    let previous_source = SendText {
        conversation: 1,
        request_key: "prior-source",
        text: COPY,
        reply_to: None,
        now_ms: 4,
    };
    let original = pre_forward::seed_outgoing(&mut old, previous_source);
    let previous_dest = SendText {
        conversation: 2,
        request_key: "prior-dest",
        text: COPY,
        reply_to: None,
        now_ms: 7,
    };
    let destination = pre_forward::seed_outgoing(&mut old, previous_dest);
    let favourited = old
        .update_conversation(1, 0, Change::Favourite(true))
        .unwrap();
    let muted = old.update_conversation(2, 0, Change::Mute(true)).unwrap();
    let StarOutcome::Applied(starred) = old
        .set_message_star(old.message_star(1, original).unwrap().version, true)
        .unwrap()
    else {
        panic!("expected the v15 star");
    };
    let source_draft = old
        .save_draft(old.draft(1).unwrap().version, "Old source", Some(original))
        .unwrap();
    let dest_draft = old
        .save_draft(
            old.draft(2).unwrap().version,
            "Old destination",
            Some(destination),
        )
        .unwrap();
    let lookup = SearchText {
        query: "candlelight",
        conversation: Some(2),
        before: None,
        limit: 8,
    };
    let old_history = pre_forward::page(&old, 2, 8);
    let old_index = pre_forward::search(&old, lookup);
    let old_favourites = old
        .list_conversations(Filter::Favourites, None, 10)
        .unwrap();
    let old_source_summary = old.conversation_summary(1).unwrap();
    let old_cursor_scope = old.profile;
    assert_eq!(schema(&old.conn), 15);
    assert!(
        old.conn
            .prepare("SELECT * FROM forward_text_enqueues")
            .is_err()
    );
    drop(old);

    let mut store = Store::open(&path).unwrap();
    assert_eq!(schema(&store.conn), crate::SCHEMA);
    assert_eq!(store.profile, old_cursor_scope);
    assert_eq!(store.conversation_preferences(1).unwrap(), favourited);
    assert_eq!(store.conversation_preferences(2).unwrap(), muted);
    assert_eq!(store.conversation_summary(1).unwrap(), old_source_summary);
    assert_eq!(
        store
            .list_conversations(Filter::Favourites, None, 10)
            .unwrap(),
        old_favourites
    );
    assert_eq!(store.message_star(1, original).unwrap(), starred);
    assert_eq!(store.draft(1).unwrap(), source_draft);
    assert_eq!(store.draft(2).unwrap(), dest_draft);
    assert_eq!(store.page(2, None, 8).unwrap(), old_history);
    assert_eq!(store.search_messages(lookup).unwrap(), old_index);
    assert!(!store.page(1, None, 8).unwrap()[0].forwarded_locally);
    assert!(!store.page(2, None, 8).unwrap()[0].forwarded_locally);
    assert_eq!(store.enqueue_text(previous_source).unwrap(), original);
    assert_eq!(store.enqueue_text(previous_dest).unwrap(), destination);

    let occupied = request(&store, original, previous_dest.request_key);
    assert!(matches!(
        store.forward_receipt(occupied),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        store.enqueue_forward_text(occupied),
        Err(Error::Conflict)
    ));
    let fresh = ForwardText {
        request_key: "first-after-upgrade",
        ..occupied
    };
    let forwarded = queued(store.enqueue_forward_text(fresh).unwrap());
    assert_eq!(store.page(2, None, 8).unwrap()[0].id, forwarded);
    assert!(store.page(2, None, 8).unwrap()[0].forwarded_locally);
    assert_eq!(store.draft(1).unwrap(), source_draft);
    assert_eq!(store.draft(2).unwrap(), dest_draft);
}

#[test]
fn migration_collision_leaves_v15_marker_and_exact_database_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("v15-collision");
    let mut old = native_v15(&path);
    old.put_conversation(1, "Preserved local fixture").unwrap();
    old.update_conversation(1, 0, Change::Favourite(true))
        .unwrap();
    super::fixtures::seed_outgoing(
        &mut old,
        SendText {
            conversation: 1,
            request_key: "previous-ordinary",
            text: "Pre-migration canary",
            reply_to: None,
            now_ms: 2,
        },
    );
    old.conn
        .execute_batch(
            "CREATE TABLE forward_text_enqueues(existing TEXT NOT NULL) STRICT;
         INSERT INTO forward_text_enqueues VALUES('unrelated table');",
        )
        .unwrap();
    drop(old);
    let file = path.join(crate::NAME);
    let original = std::fs::read(&file).unwrap();
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    assert_eq!(std::fs::read(&file).unwrap(), original);
    let old = Connection::open(&file).unwrap();
    assert_eq!(schema(&old), 15);
    let collision: String = old
        .query_row("SELECT existing FROM forward_text_enqueues", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(collision, "unrelated table");
    let favourite: bool = old
        .query_row("SELECT favourite FROM conversation_preferences", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(favourite);
}

#[test]
fn forwarded_marker_is_just_local_provenance_on_all_message_projections() {
    let (_root, mut store) = setup();
    let InboundReceipt::Applied(source) = store
        .ingest_text(InboundText {
            stream_key: "projection-only",
            sequence: 1,
            event_key: "fixture",
            conversation: 1,
            text: COPY,
            reply_to: None,
            created_ms: 2,
        })
        .unwrap()
    else {
        panic!("expected source row");
    };
    let cmd = request(&store, source, "projection-forward");
    let id = queued(store.enqueue_forward_text(cmd).unwrap());
    assert_eq!(
        store.forward_receipt(cmd).unwrap(),
        ForwardReceipt::Stored { message: id }
    );
    let pending = &store.page(2, None, 1).unwrap()[0];
    assert!(pending.forwarded_locally);
    assert_eq!(pending.delivery, Delivery::Queued);

    // This is the existing bounded SQLite claim primitive, not transport.
    let claimed = store.claim_next(7, 10).unwrap().unwrap();
    assert_eq!(claimed.message.id, id);
    assert_eq!(claimed.message.delivery, Delivery::Leased);
    assert!(claimed.message.forwarded_locally);
    assert_eq!(claimed.message.reply_to, None);
    assert_eq!(
        store.forward_receipt(cmd).unwrap(),
        ForwardReceipt::Stored { message: id }
    );
}
