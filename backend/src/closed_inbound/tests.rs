use super::*;
use crate::{
    Delivery, SearchText, SendText, groups::FixtureActorId, local_chat_names::RenameLocalChat,
    local_chats::CreateLocalChat,
};

fn direct(store: &mut Store, key: u8, label: &str) -> ConversationId {
    store
        .create_local_chat(CreateLocalChat {
            request_key: [key; 16],
            label,
        })
        .unwrap()
        .id
}

fn count(store: &Store, sql: &str) -> i64 {
    store.conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn applied(receipt: InboundReceipt) -> MessageId {
    let InboundReceipt::Applied(id) = receipt else {
        panic!("expected first application of fixture step");
    };
    id
}

#[test]
fn original_and_cold_readback_use_exact_ids_order_and_no_extra_outbox() {
    use ClosedFixtureStep::{First, Second};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("fixture-workspace");
    let mut store = Store::open(&path).unwrap();
    let chat = direct(&mut store, 1, "Exactly this synthetic Direct");
    let other = direct(&mut store, 2, "Another synthetic Direct");
    let text = store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: "synthetic-outgoing",
            text: "Previous outgoing text",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap();
    let baseline_prefs = store.conversation_preferences(chat).unwrap();
    let baseline_draft = store
        .save_draft(
            store.draft(chat).unwrap().version,
            "Keep this draft",
            Some(text),
        )
        .unwrap();
    let baseline_reading = store.reading_position(chat).unwrap();

    let route = store.closed_inbound_route(chat).unwrap();
    assert_eq!(route.conversation(), chat);
    assert_eq!(store.closed_inbound_cursor(route).unwrap(), 0);
    let before = count(&store, "SELECT total_changes()");
    assert_eq!(
        store.closed_inbound_receipt(route, First).unwrap(),
        ClosedInboundReceipt::Missing
    );
    assert!(matches!(
        store.closed_inbound_receipt(route, Second),
        Err(Error::InboundGap {
            expected: 1,
            found: 2
        })
    ));
    assert!(matches!(
        store.apply_closed_inbound(route, Second),
        Err(Error::InboundGap {
            expected: 1,
            found: 2
        })
    ));
    assert_eq!(count(&store, "SELECT total_changes()"), before);
    let first = applied(store.apply_closed_inbound(route, First).unwrap());
    assert_eq!(
        store.apply_closed_inbound(route, First).unwrap(),
        InboundReceipt::Replayed(first)
    );
    assert_eq!(
        store.closed_inbound_receipt(route, Second).unwrap(),
        ClosedInboundReceipt::Missing
    );
    assert_eq!(store.closed_inbound_cursor(route).unwrap(), 1);
    let second = applied(store.apply_closed_inbound(route, Second).unwrap());
    assert!(second > first);
    let rows = store.page(chat, None, 3).unwrap();
    assert_eq!(
        rows.iter().map(|r| r.id).collect::<Vec<_>>(),
        [second, first, text]
    );
    assert_eq!(rows[0].body, Second.text());
    assert_eq!(rows[1].body, First.text());
    assert!(rows[0].created_ms < rows[1].created_ms);
    assert!(
        rows[..2]
            .iter()
            .all(|r| r.delivery == Delivery::Received && r.reply_to.is_none())
    );
    assert_eq!(count(&store, "SELECT count(*) FROM outbox"), 1);
    assert_eq!(store.conversation_summary(chat).unwrap().unread, 2);
    assert!(store.page(other, None, 3).unwrap().is_empty());
    drop(store);

    let mut cold = Store::open(&path).unwrap();
    let fresh = cold.closed_inbound_route(chat).unwrap();
    assert_eq!(fresh, route);
    let mut seen = cold
        .search_messages(SearchText {
            query: "intake",
            conversation: Some(chat),
            before: None,
            limit: 6,
        })
        .unwrap()
        .rows;
    assert_eq!(seen.remove(0).id, second);
    assert_eq!(seen.remove(0).id, first);
    assert!(seen.is_empty());
    let no_writes = count(&cold, "SELECT total_changes()");
    assert_eq!(cold.closed_inbound_cursor(fresh).unwrap(), 2);
    for (step, message) in [(First, first), (Second, second)] {
        assert_eq!(
            cold.closed_inbound_receipt(fresh, step).unwrap(),
            ClosedInboundReceipt::Stored(message)
        );
        assert_eq!(
            cold.apply_closed_inbound(fresh, step).unwrap(),
            InboundReceipt::Replayed(message)
        );
    }
    assert_eq!(count(&cold, "SELECT total_changes()"), no_writes);
    assert_eq!(cold.conversation_preferences(chat).unwrap(), baseline_prefs);
    assert_eq!(cold.draft(chat).unwrap(), baseline_draft);
    assert_eq!(cold.reading_position(chat).unwrap(), baseline_reading);
    let claim = cold.claim_next(2, 3).unwrap().unwrap();
    assert_eq!(claim.message.id, text);
    cold.finish(claim.token, crate::Outcome::Confirmed, 3)
        .unwrap();
    assert!(cold.claim_next(3, 5).unwrap().is_none());
}

#[test]
fn refuse_unowned_targets_cross_profile_numeric_alias_and_replaced_origin_but_not_rename() {
    use ClosedFixtureStep::First;
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("original")).unwrap();
    let mut foreign = Store::open(&root.path().join("foreign")).unwrap();
    let chat = direct(&mut store, 4, "Original");
    let alias = direct(&mut foreign, 4, "Identical local label");
    let replacement = direct(&mut store, 6, "For replacement test");
    assert_eq!(chat, alias);
    store.put_conversation(7, "Ordinary tracked chat").unwrap();
    let group = store
        .create_allocated_fixture_group(
            "Group is not this Direct diagnostic",
            FixtureActorId::new(1).unwrap(),
        )
        .unwrap()
        .conversation();
    for missing in [7, group, i64::MAX] {
        assert!(matches!(
            store.closed_inbound_route(missing),
            Err(Error::MissingReference)
        ));
    }
    assert!(matches!(
        store.closed_inbound_route(0),
        Err(Error::Invalid("closed inbound chat"))
    ));
    let route = store.closed_inbound_route(chat).unwrap();
    assert!(matches!(
        foreign.apply_closed_inbound(route, First),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        foreign.closed_inbound_receipt(route, First),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        foreign.closed_inbound_cursor(route),
        Err(Error::MissingReference)
    ));
    assert_eq!(count(&foreign, "SELECT count(*) FROM messages"), 0);

    let title = store.local_chat_name(chat).unwrap().unwrap();
    store
        .rename_local_chat(RenameLocalChat {
            expected: title.version,
            label: "Same origin after rename",
        })
        .unwrap();
    assert_eq!(store.closed_inbound_route(chat).unwrap(), route);
    let first = applied(store.apply_closed_inbound(route, First).unwrap());
    assert_eq!(
        store.closed_inbound_receipt(route, First).unwrap(),
        ClosedInboundReceipt::Stored(first)
    );

    // No supported API replaces a Direct identity. Simulate storage damage
    // after a held route, changing the creation origin and poisoning its title.
    let old = store.closed_inbound_route(replacement).unwrap();
    store
        .conn
        .execute(
            "UPDATE local_chat_creations SET request_key=?2 WHERE conversation_id=?1",
            rusqlite::params![replacement, [99_u8; 16]],
        )
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE conversations SET label='  ' WHERE id=?1",
            [replacement],
        )
        .unwrap();
    assert!(matches!(
        store.closed_inbound_route(replacement),
        Err(Error::Invalid("stored local chat name"))
    ));
    assert!(matches!(
        store.apply_closed_inbound(old, First),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        store.closed_inbound_receipt(old, First),
        Err(Error::MissingReference)
    ));
    assert!(store.page(replacement, None, 2).unwrap().is_empty());
}

#[test]
fn private_keys_raw_legacy_unchanged_and_corrupt_closed_receipt_never_missing() {
    use ClosedFixtureStep::{First, Second};
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("scope")).unwrap();
    let chat = direct(&mut store, 1, "Synthetic Direct");
    let route = store.closed_inbound_route(chat).unwrap();
    let private = route.stream();
    assert!(matches!(
        store.ingest_text(First.input(route, &private)),
        Err(Error::Invalid("inbound stream key"))
    ));
    assert!(matches!(
        store.inbound_cursor(&private),
        Err(Error::Invalid("inbound stream key"))
    ));
    let legacy = InboundText {
        stream_key: "ordinary-raw-fixture",
        ..First.input(route, &private)
    };
    let prior = applied(store.ingest_text(legacy).unwrap());
    assert_eq!(store.inbound_cursor(legacy.stream_key).unwrap(), 1);
    assert_eq!(store.closed_inbound_cursor(route).unwrap(), 0);

    let closed = applied(store.apply_closed_inbound(route, First).unwrap());
    assert_ne!(closed, prior);
    store
        .conn
        .execute(
            "UPDATE messages SET body='corrupted synthetic input' WHERE id=?1",
            [closed],
        )
        .unwrap();
    let before = count(&store, "SELECT total_changes()");
    assert!(matches!(
        store.closed_inbound_receipt(route, First),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        store.closed_inbound_receipt(route, Second),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        store.closed_inbound_cursor(route),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        store.apply_closed_inbound(route, Second),
        Err(Error::Conflict)
    ));
    assert_eq!(count(&store, "SELECT total_changes()"), before);
    assert_eq!(read_cursor(&store.conn, &private).unwrap(), 1);
    assert_eq!(count(&store, "SELECT count(*) FROM messages"), 2);
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM message_fts WHERE message_fts MATCH 'intake'"
        ),
        2
    );
    assert_eq!(count(&store, "SELECT count(*) FROM outbox"), 0);
}

#[test]
fn failed_cursor_update_rolls_back_message_fts_stream_and_receipt() {
    use ClosedFixtureStep::First;
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("rollback")).unwrap();
    let chat = direct(&mut store, 1, "Rollback synthetic Direct");
    let route = store.closed_inbound_route(chat).unwrap();
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_closed_fixture BEFORE UPDATE ON inbound_streams
         BEGIN SELECT RAISE(ABORT,'synthetic cursor failure'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.apply_closed_inbound(route, First),
        Err(Error::Sql(_))
    ));
    for sql in [
        "SELECT count(*) FROM messages",
        "SELECT count(*) FROM outbox",
        "SELECT count(*) FROM inbound_streams",
        "SELECT count(*) FROM inbound_events",
        "SELECT count(*) FROM message_fts WHERE message_fts MATCH 'intake'",
    ] {
        assert_eq!(count(&store, sql), 0);
    }
    assert_eq!(store.closed_inbound_cursor(route).unwrap(), 0);
    assert_eq!(
        store.closed_inbound_receipt(route, First).unwrap(),
        ClosedInboundReceipt::Missing
    );
    store
        .conn
        .execute_batch("DROP TRIGGER fail_closed_fixture")
        .unwrap();
    let received = applied(store.apply_closed_inbound(route, First).unwrap());
    assert_eq!(
        store.closed_inbound_receipt(route, First).unwrap(),
        ClosedInboundReceipt::Stored(received)
    );
}
