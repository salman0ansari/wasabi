use super::*;
use crate::{Delivery, InboundReceipt, InboundText, SendText, inbox_state::Change};

fn fixture() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("fixture")).unwrap();
    store
        .put_conversation(1, "First local conversation")
        .unwrap();
    store
        .put_conversation(2, "Second local conversation")
        .unwrap();
    (root, store)
}

fn set_archive(store: &mut Store, chat: ConversationId, archived: bool) {
    let version = store.conversation_preferences(chat).unwrap().revision;
    store
        .update_conversation(chat, version, Change::Archive(archived))
        .unwrap();
}

fn add(store: &mut Store, chat: ConversationId, key: &str, text: &str) -> MessageId {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text,
            reply_to: None,
            now_ms: 10,
        })
        .unwrap()
}

fn request(query: &str, visibility: SearchVisibility) -> VisibleSearchText<'_> {
    VisibleSearchText {
        query,
        visibility,
        conversation: None,
        before: None,
        limit: 2,
    }
}

fn ids(page: &VisibleSearchPage) -> Vec<MessageId> {
    page.rows.iter().map(|row| row.id).collect()
}

#[test]
fn inbox_archive_and_single_chat_use_authoritative_partition_before_limit() {
    let (_profile, mut store) = fixture();
    set_archive(&mut store, 2, true);
    store.put_conversation(3, "Explicit regular").unwrap();
    store.update_conversation(3, 0, Change::Mute(true)).unwrap();
    let a = add(&mut store, 1, "a", "café beacon");
    let b = add(&mut store, 2, "b", "cafe beacon");
    let c = add(&mut store, 3, "c", "café beacon");
    let InboundReceipt::Applied(incoming) = store
        .ingest_text(InboundText {
            conversation: 2,
            stream_key: "local-archive",
            event_key: "archived-input",
            sequence: 1,
            text: "CAFÉ beacon",
            reply_to: Some(b),
            created_ms: 0,
        })
        .unwrap()
    else {
        panic!("expected a received fixture");
    };
    let e = add(&mut store, 2, "e", "café beacon");
    for i in 0..32 {
        add(&mut store, 2, &format!("block-{i}"), "CAFÉ beacon");
    }
    assert!(store.conversation_preferences(2).unwrap().archived);
    let inbox = request("cafe BEACON", SearchVisibility::Inbox);
    let archived = request("cafe BEACON", SearchVisibility::Archived);
    let page = store.search_visible_messages(inbox).unwrap();
    assert_eq!(ids(&page), [c, a]);
    assert!(page.next.is_none());
    assert_eq!(
        ids(&store
            .search_visible_messages(VisibleSearchText {
                conversation: Some(1),
                ..inbox
            })
            .unwrap()),
        [a]
    );
    assert!(
        store
            .search_visible_messages(VisibleSearchText {
                conversation: Some(2),
                ..inbox
            })
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        store
            .search_visible_messages(VisibleSearchText {
                conversation: Some(1),
                ..archived
            })
            .unwrap()
            .rows
            .is_empty()
    );

    let archived_chat = VisibleSearchText {
        conversation: Some(2),
        limit: 20,
        ..archived
    };
    let first = store.search_visible_messages(archived_chat).unwrap();
    let second = store
        .search_visible_messages(VisibleSearchText {
            before: first.next,
            ..archived_chat
        })
        .unwrap();
    assert_eq!(second.rows.len(), 15);
    assert!(second.next.is_none());
    assert_eq!(second.rows[12].id, e);
    assert_eq!(second.rows[13].id, incoming);
    assert_eq!(second.rows[13].delivery, Delivery::Received);
    assert_eq!(second.rows[13].reply_to, Some(b));
    assert_eq!(second.rows[14].id, b);
    assert!(
        store
            .search_visible_messages(request("no matches", SearchVisibility::Archived))
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        store
            .search_visible_messages(request("-*", SearchVisibility::Inbox))
            .unwrap()
            .next
            .is_none()
    );
}

#[test]
fn keyset_identity_is_bound_to_profile_query_chat_and_partition_and_does_not_drift() {
    let (_profile, mut store) = fixture();
    let (_foreign, mut other) = fixture();
    for i in 1..=7 {
        add(&mut store, i % 2 + 1, &format!("key-{i}"), "Beacon fresh");
        add(&mut other, i % 2 + 1, &format!("key-{i}"), "Beacon foreign");
    }
    let request = request(" beacon ", SearchVisibility::Inbox);
    let first = store.search_visible_messages(request).unwrap();
    assert_eq!(ids(&first), [7, 6]);
    let next = first.next;
    assert!(!format!("{next:?}").contains("beacon"));
    for changed in [
        VisibleSearchText {
            visibility: SearchVisibility::Archived,
            before: next,
            ..request
        },
        VisibleSearchText {
            conversation: Some(1),
            before: next,
            ..request
        },
        VisibleSearchText {
            query: "fresh",
            before: next,
            ..request
        },
    ] {
        assert!(matches!(
            store.search_visible_messages(changed),
            Err(Error::Invalid("visible search cursor scope"))
        ));
    }
    assert!(matches!(
        other.search_visible_messages(VisibleSearchText {
            before: next,
            ..request
        }),
        Err(Error::Invalid("visible search cursor scope"))
    ));
    add(&mut store, 1, "append", "New matching beacon");
    let second = store
        .search_visible_messages(VisibleSearchText {
            query: "beacon",
            before: next,
            ..request
        })
        .unwrap();
    assert_eq!(ids(&second), [5, 4]);

    // A page always reads current membership, not the archive bit from the
    // first query. Returning to page one is how clients pick up newly
    // visible rows above an old upper bound.
    set_archive(&mut store, 2, true);
    let next = store
        .search_visible_messages(VisibleSearchText {
            before: second.next,
            ..request
        })
        .unwrap();
    assert_eq!(ids(&next), [2]);
    assert!(next.next.is_none());
    assert_eq!(
        ids(&store.search_visible_messages(request).unwrap()),
        [8, 6]
    );
    assert_eq!(
        ids(&store
            .search_visible_messages(VisibleSearchText {
                visibility: SearchVisibility::Archived,
                ..request
            })
            .unwrap()),
        [7, 5]
    );
    set_archive(&mut store, 2, false);
    assert_eq!(
        ids(&store.search_visible_messages(request).unwrap()),
        [8, 7]
    );
}

#[test]
fn scoped_search_keeps_fts_and_preference_pk_plan_without_false_exhaustion() {
    const TOTAL: i64 = 24_000;
    let (_profile, mut store) = fixture();
    set_archive(&mut store, 2, true);
    store
        .conn
        .execute_batch(&format!(
            "BEGIN;
         WITH RECURSIVE fixture(i) AS (
            VALUES(1) UNION ALL SELECT i+1 FROM fixture WHERE i<{TOTAL}
         )
         INSERT INTO messages(id,conversation_id,request_key,body,created_ms)
             SELECT i,CASE WHEN i <= 251 THEN 1 ELSE 2 END,'fixture-' || i,
                    'common fixture beacon ' || i,i FROM fixture;
         INSERT INTO outbox(message_id,phase,ready_ms) SELECT id,4,0 FROM messages;
         INSERT INTO message_fts(rowid,body,chat_scope)
             SELECT id,body,'c' || conversation_id FROM messages;
         COMMIT;"
        ))
        .unwrap();

    let mut explain = store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {VISIBLE_SQL}"))
        .unwrap();
    let plan = explain
        .query_map(params!["beacon", i64::MAX, None::<i64>, false, 80], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join("\n");
    assert!(plan.contains("message_fts VIRTUAL TABLE INDEX"), "{plan}");
    assert!(
        plan.contains("SEARCH p USING INTEGER PRIMARY KEY"),
        "{plan}"
    );
    assert!(!plan.contains("TEMP B-TREE FOR ORDER BY"), "{plan}");

    let mut request = VisibleSearchText {
        limit: 51,
        ..request("beacon", SearchVisibility::Inbox)
    };
    let start = std::time::Instant::now();
    let mut ids_seen = Vec::new();
    loop {
        let page = store.search_visible_messages(request).unwrap();
        ids_seen.extend(ids(&page));
        request.before = page.next;
        if request.before.is_none() {
            break;
        }
    }
    assert_eq!(ids_seen, (1..=251).rev().collect::<Vec<_>>());
    let elapsed = start.elapsed();
    let archived = store
        .search_visible_messages(VisibleSearchText {
            visibility: SearchVisibility::Archived,
            before: None,
            ..request
        })
        .unwrap();
    assert_eq!(
        ids(&archived),
        (TOTAL - 50..=TOTAL).rev().collect::<Vec<_>>()
    );
    assert!(archived.next.is_some());
    assert_eq!(
        store
            .search_messages(SearchText {
                query: "beacon",
                conversation: None,
                limit: 51,
                before: None,
            })
            .unwrap()
            .rows,
        archived.rows
    );
    println!("24k fixture, 5 inbox pages behind 23,749 archived hits: {elapsed:?}");
}

#[test]
fn invalid_delivery_missing_message_and_missing_conversation_fail_closed() {
    let (_profile, mut store) = fixture();
    set_archive(&mut store, 2, true);
    let id = add(&mut store, 2, "broken", "Unique");
    let inbox = request("Unique", SearchVisibility::Inbox);
    let archived = request("Unique", SearchVisibility::Archived);
    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [id])
        .unwrap();
    assert!(
        store
            .search_visible_messages(inbox)
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(matches!(
        store.search_visible_messages(archived),
        Err(Error::Sql(_))
    ));
    store
        .conn
        .execute("DELETE FROM messages WHERE id=?1", [id])
        .unwrap();
    assert!(matches!(
        store.search_visible_messages(inbox),
        Err(Error::Sql(_))
    ));
    assert!(matches!(
        store.search_visible_messages(archived),
        Err(Error::Sql(_))
    ));

    let orphan = add(&mut store, 1, "new-orphan", "Other orphan");
    store
        .conn
        .pragma_update(None, "foreign_keys", false)
        .unwrap();
    store
        .conn
        .execute("DELETE FROM conversations WHERE id=1", [])
        .unwrap();
    assert!(matches!(
        store.search_visible_messages(VisibleSearchText {
            query: "orphan",
            ..inbox
        }),
        Err(Error::Sql(_))
    ));
    assert!(matches!(
        store.search_visible_messages(VisibleSearchText {
            query: "orphan",
            ..archived
        }),
        Err(Error::Sql(_))
    ));
    assert!(
        store
            .page(1, None, 2)
            .unwrap()
            .iter()
            .any(|row| row.id == orphan)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn archived_caption_is_indexed_with_its_exact_image_metadata_and_quote() {
    use crate::image_message::SendImage;
    let (_profile, mut store) = fixture();
    let quote = add(&mut store, 2, "picture-quote", "Older text");
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[54, 80, 100]).unwrap();
        writer.finish().unwrap();
    }
    let image = store.stage_image(&bytes[..], bytes.len() as u64).unwrap();
    let id = store
        .enqueue_image(SendImage {
            conversation: 2,
            request_key: "visible-archived-png",
            caption: "Archived mountain view",
            reply_to: Some(quote),
            now_ms: 12,
            image: image.id,
        })
        .unwrap();
    set_archive(&mut store, 2, true);
    let query = VisibleSearchText {
        query: "mountain view",
        visibility: SearchVisibility::Archived,
        conversation: Some(2),
        before: None,
        limit: 10,
    };
    let archived = store.search_visible_messages(query).unwrap();
    assert_eq!(ids(&archived), [id]);
    assert_eq!(archived.rows[0].reply_to, Some(quote));
    assert_eq!(archived.rows[0].image, Some(image));
    assert_eq!(archived.rows[0].delivery, Delivery::Queued);
    assert!(
        store
            .search_visible_messages(VisibleSearchText {
                visibility: SearchVisibility::Inbox,
                ..query
            })
            .unwrap()
            .rows
            .is_empty()
    );
}
