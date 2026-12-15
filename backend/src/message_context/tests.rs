use super::*;
use crate::{Delivery, InboundReceipt, InboundText, SearchText, SendText};
use std::sync::mpsc::channel;

fn add(store: &mut Store, chat: ConversationId, key: &str, body: &str, now_ms: i64) -> MessageId {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text: body,
            reply_to: None,
            now_ms,
        })
        .unwrap()
}

fn fixture() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("profile")).unwrap();
    store.put_conversation(1, "Fictitious A").unwrap();
    store.put_conversation(2, "Fictitious B").unwrap();
    (root, store)
}

#[test]
fn search_hit_outside_latest_page_opens_its_exact_mixed_context_after_appends() {
    let (_root, mut store) = fixture();
    let older = add(&mut store, 1, "old-a", "Nearby old message", 50);
    add(
        &mut store,
        2,
        "other-old",
        "Never reveal from another chat",
        45,
    );
    let preceding = add(&mut store, 1, "old-b", "Immediately preceding", 30);
    let InboundReceipt::Applied(anchor) = store
        .ingest_text(InboundText {
            stream_key: "demo",
            sequence: 1,
            event_key: "demo-1",
            conversation: 1,
            text: "Café temporary beacon",
            reply_to: Some(preceding),
            created_ms: 1,
        })
        .unwrap()
    else {
        panic!("expected new arrival")
    };
    add(
        &mut store,
        2,
        "other-newer",
        "Never reveal after anchor either",
        1,
    );
    let following = add(&mut store, 1, "next-a", "Immediately following", 0);
    let next = add(&mut store, 1, "next-b", "Another neighbor", 100);
    for id in 0..205 {
        add(&mut store, 1, &format!("recent-{id}"), "Far newer row", id);
    }
    assert!(
        !store
            .page(1, None, 200)
            .unwrap()
            .iter()
            .any(|row| row.id == anchor)
    );
    let result = store
        .search_messages(SearchText {
            query: "CAFE beacon",
            conversation: Some(1),
            before: None,
            limit: 10,
        })
        .unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0].id, anchor);
    assert_eq!(result.rows[0].delivery, Delivery::Received);
    let context = store.context_around(1, result.rows[0].id, 2).unwrap();
    assert_eq!(context.anchor, anchor);
    assert_eq!(
        context.rows.iter().map(|r| r.id).collect::<Vec<_>>(),
        [older, preceding, anchor, following, next]
    );
    assert!(context.rows.iter().all(|m| m.conversation == 1));
    assert_eq!(context.rows[2].reply_to, Some(preceding));
    assert!(!format!("{context:?}").contains("Café"));
    add(&mut store, 1, "later-real", "Arrives after search", 0);
    assert_eq!(store.context_around(1, anchor, 2).unwrap(), context);
    let exact = store.context_around(1, anchor, 0).unwrap();
    assert_eq!(exact.rows, [result.rows[0].clone()]);
    let last = store.page(1, None, 1).unwrap()[0].id;
    let earliest_context = store.context_around(1, older, 100).unwrap();
    assert_eq!(earliest_context.rows.len(), 101);
    let last_context = store.context_around(1, last, 100).unwrap();
    assert_eq!(last_context.rows.len(), 101);
    assert_eq!(last_context.rows.last().unwrap().id, last);
}

#[test]
fn wrong_chat_missing_anchor_and_invalid_arguments_do_not_disclose_rows() {
    let (_root, mut store) = fixture();
    let anchor = add(&mut store, 1, "enrolled", "Do not disclose", 0);
    let other = add(&mut store, 2, "other", "Other message", 0);
    for (chat, id) in [(2, anchor), (1, other), (3, anchor), (1, i64::MAX)] {
        assert!(matches!(
            store.context_around(chat, id, 4),
            Err(Error::MissingReference)
        ));
    }
    for (chat, id, radius) in [(0, anchor, 4), (1, 0, 4), (1, -1, 4), (1, anchor, 101)] {
        assert!(matches!(
            store.context_around(chat, id, radius),
            Err(Error::Invalid(_))
        ));
    }
    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [anchor])
        .unwrap();
    store
        .conn
        .execute("DELETE FROM messages WHERE id=?1", [anchor])
        .unwrap();
    assert!(matches!(
        store.context_around(1, anchor, 1),
        Err(Error::MissingReference)
    ));
}

#[test]
fn invalid_delivery_on_anchor_or_neighbor_fails_closed_instead_of_returning_partial_context() {
    let (_root, mut store) = fixture();
    let anchor = add(&mut store, 1, "anchor", "Anchor", 0);
    let next = add(&mut store, 1, "next", "Neighbor", 0);
    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [next])
        .unwrap();
    assert!(matches!(
        store.context_around(1, next, 0),
        Err(Error::Sql(_))
    ));
    assert!(matches!(
        store.context_around(1, anchor, 1),
        Err(Error::Sql(_))
    ));
    assert_eq!(store.context_around(1, anchor, 0).unwrap().rows.len(), 1);
}

#[test]
fn context_views_never_expose_part_of_a_competing_commit() {
    let (root, mut reader) = fixture();
    let anchor = add(&mut reader, 1, "anchor", "Exact anchor", 1);
    let path = root.path().join("profile");
    let (staged, staged_rx) = channel();
    let (commit, commit_rx) = channel();
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let mut writer = Store::open(&path).unwrap();
            let tx = writer.conn.transaction().unwrap();
            for id in 0..25 {
                tx.execute(
                    "INSERT INTO messages(conversation_id,request_key,body,created_ms) VALUES (1,?1,'New row',1)",
                    [format!("batch-{id}")],
                ).unwrap();
                let message = tx.last_insert_rowid();
                crate::search::index_text(&tx,message,1,"New row").unwrap();
                tx.execute("INSERT INTO outbox(message_id,phase,ready_ms) VALUES (?1,0,1)",[message]).unwrap();
            }
            staged.send(()).unwrap();
            if commit_rx.recv_timeout(std::time::Duration::from_secs(3)).is_ok() {
                tx.commit().unwrap();
            }
        });
        staged_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        assert_eq!(reader.context_around(1, anchor, 25).unwrap().rows.len(), 1);
        commit.send(()).unwrap();
        for _ in 0..20 {
            let snapshot = reader.context_around(1, anchor, 25).unwrap();
            assert!(matches!(snapshot.rows.len(), 1 | 26));
            assert_eq!(snapshot.rows[0].id, anchor);
        }
        worker.join().unwrap();
        assert_eq!(reader.context_around(1, anchor, 25).unwrap().rows.len(), 26);
    });
}
