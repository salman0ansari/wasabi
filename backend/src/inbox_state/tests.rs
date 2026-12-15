use super::*;
use crate::{InboundReceipt, InboundText, SendText};
use tempfile::TempDir;

fn demo() -> (TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("demo")).unwrap();
    for chat in 1..=4 {
        store
            .put_conversation(chat, &format!("Fixture {chat}"))
            .unwrap();
    }
    (root, store)
}

fn receive(store: &mut Store, seq: i64, chat: ConversationId) -> MessageId {
    let InboundReceipt::Applied(id) = store
        .ingest_text(InboundText {
            stream_key: "fixture",
            sequence: seq,
            event_key: &format!("event-{seq}"),
            conversation: chat,
            text: "input",
            reply_to: None,
            created_ms: seq,
        })
        .unwrap()
    else {
        panic!("expected new input");
    };
    id
}

fn rows(store: &Store, filter: Filter) -> Vec<ChatSummary> {
    store.list_conversations(filter, None, 100).unwrap().rows
}

#[test]
fn exact_summary_reaches_past_first_hundred_counts_only_inbound_and_stays_in_profile() {
    let (root, mut store) = demo();
    let seen = receive(&mut store, 1, 1);
    receive(&mut store, 2, 1);
    let outgoing = store
        .enqueue_text(SendText {
            conversation: 1,
            request_key: "mixed-outgoing",
            text: "does not count",
            reply_to: None,
            now_ms: 3,
        })
        .unwrap();
    store
        .update_conversation(1, 0, Change::ReadThrough(seen))
        .unwrap();
    for id in 5..=105 {
        store
            .put_conversation(id, &format!("Fixture {id}"))
            .unwrap();
        receive(&mut store, id - 2, id);
    }
    assert!(
        !rows(&store, Filter::Inbox)
            .iter()
            .any(|snapshot| snapshot.id == 1)
    );
    let exact = store.conversation_summary(1).unwrap();
    assert_eq!((exact.unread, exact.latest), (1, Some(outgoing)));
    let archived = store
        .update_conversation(1, exact.preferences.revision, Change::Archive(true))
        .unwrap();
    let exact = store.conversation_summary(1).unwrap();
    assert_eq!(exact.preferences, archived);
    assert_eq!((exact.unread, exact.latest), (1, Some(outgoing)));
    assert_eq!(rows(&store, Filter::Archived), vec![exact.clone()]);
    assert!(
        !rows(&store, Filter::Unread)
            .iter()
            .any(|snapshot| snapshot.id == 1)
    );
    let app = crate::application::LocalApplication::start(root.path().join("demo")).unwrap();
    assert_eq!(app.conversation_summary(1).unwrap().wait().unwrap(), exact);
    app.close().unwrap();

    let mut other = Store::open(&root.path().join("isolated")).unwrap();
    other.put_conversation(1, "Different local chat").unwrap();
    let isolated = other.conversation_summary(1).unwrap();
    assert_eq!((isolated.unread, isolated.latest), (0, None));
    assert!(matches!(
        other.conversation_summary(105),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        other.conversation_summary(0),
        Err(Error::Invalid("conversation"))
    ));
}

#[test]
fn marks_only_seen_inbound_messages_and_protects_later_arrivals() {
    let (_root, mut store) = demo();
    let earlier = receive(&mut store, 1, 1);
    let later = receive(&mut store, 2, 1);
    store
        .enqueue_text(SendText {
            conversation: 1,
            request_key: "output",
            text: "out",
            reply_to: None,
            now_ms: 3,
        })
        .unwrap();
    let unrelated = receive(&mut store, 3, 2);
    assert!(matches!(
        store.update_conversation(1, 0, Change::ReadThrough(unrelated)),
        Err(UpdateError::Store(Error::MissingReference))
    ));
    assert_eq!(
        rows(&store, Filter::Unread)
            .iter()
            .find(|c| c.id == 1)
            .unwrap()
            .unread,
        2
    );
    let prefs = store
        .update_conversation(1, 0, Change::ReadThrough(earlier))
        .unwrap();
    assert_eq!(prefs.read_through, earlier);
    assert_eq!(
        rows(&store, Filter::Unread)
            .iter()
            .find(|c| c.id == 1)
            .unwrap()
            .unread,
        1
    );
    let prefs = store
        .update_conversation(1, prefs.revision, Change::ReadThrough(later))
        .unwrap();
    assert_eq!(prefs.read_through, later);
    assert!(!rows(&store, Filter::Unread).iter().any(|c| c.id == 1));
    assert_eq!(
        store
            .update_conversation(1, prefs.revision, Change::ReadThrough(earlier))
            .unwrap(),
        prefs
    );
    receive(&mut store, 4, 1);
    assert_eq!(
        rows(&store, Filter::Unread)
            .iter()
            .find(|c| c.id == 1)
            .unwrap()
            .unread,
        1
    );
}

#[test]
fn manual_unread_is_not_an_invented_message_count_and_preferences_persist() {
    let (root, mut store) = demo();
    let pin = store.update_conversation(1, 0, Change::Pin(true)).unwrap();
    let mute = store
        .update_conversation(1, pin.revision, Change::Mute(true))
        .unwrap();
    assert!(
        matches!(store.update_conversation(1,pin.revision,Change::Archive(true)), Err(UpdateError::Stale { current }) if current == mute)
    );
    let prefs = store
        .update_conversation(1, mute.revision, Change::MarkUnread(true))
        .unwrap();
    assert_eq!(
        store
            .update_conversation(1, prefs.revision, Change::Mute(true))
            .unwrap(),
        prefs
    );
    assert_eq!(rows(&store, Filter::Unread)[0].unread, 0);
    drop(store);
    let store = Store::open(&root.path().join("demo")).unwrap();
    assert_eq!(store.conversation_preferences(1).unwrap(), prefs);
    assert_eq!(rows(&store, Filter::Unread)[0].id, 1);
}

#[test]
fn pinned_archive_and_empty_chats_paginate_with_no_duplicates() {
    let (_root, mut store) = demo();
    receive(&mut store, 1, 3);
    receive(&mut store, 2, 4);
    store.update_conversation(2, 0, Change::Pin(true)).unwrap();
    store
        .update_conversation(4, 0, Change::Archive(true))
        .unwrap();
    let first = store.list_conversations(Filter::Inbox, None, 2).unwrap();
    assert!(matches!(
        store.list_conversations(Filter::Archived, first.next, 2),
        Err(Error::Invalid(_))
    ));
    let next = store
        .list_conversations(Filter::Inbox, first.next, 2)
        .unwrap();
    assert_eq!(first.rows.iter().map(|c| c.id).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(next.rows.iter().map(|c| c.id).collect::<Vec<_>>(), [1]);
    assert!(next.next.is_none());
    assert_eq!(rows(&store, Filter::Archived)[0].id, 4);
    assert!(!rows(&store, Filter::Unread).iter().any(|c| c.id == 4));
}

#[test]
fn competing_revisions_cannot_erase_each_others_updates() {
    let (root, mut alice) = demo();
    let mut bob = Store::open(&root.path().join("demo")).unwrap();
    let first = alice.update_conversation(1, 0, Change::Mute(true)).unwrap();
    assert!(
        matches!(bob.update_conversation(1,0,Change::Pin(true)),Err(UpdateError::Stale { current }) if current==first)
    );
    let resolved = bob
        .update_conversation(1, first.revision, Change::Pin(true))
        .unwrap();
    assert!(resolved.muted && resolved.pinned);
    assert_eq!(alice.conversation_preferences(1).unwrap(), resolved);
}

#[test]
fn schema_four_preserves_timeline_and_refuses_migration_collision() {
    use crate::{APPLICATION_ID, FIXTURE_RECEIPTS, INBOUND, INITIAL, private_profile};
    use rusqlite::Connection;
    let root = tempfile::tempdir().unwrap();
    for collision in [false, true] {
        let path = root.path().join(format!("v4-{collision}"));
        let database = private_profile(&path).unwrap();
        let old = Connection::open(&database).unwrap();
        old.execute_batch(INITIAL).unwrap();
        old.execute_batch(INBOUND).unwrap();
        old.execute_batch(FIXTURE_RECEIPTS).unwrap();
        old.execute_batch(
            "INSERT INTO conversations(id,label) VALUES(1,'Fixture');
             INSERT INTO messages(id,conversation_id,request_key,body,created_ms)
                  VALUES(2,1,'/inbound/f/1','previous incoming',0);
             INSERT INTO inbound_streams VALUES('f',1);
             INSERT INTO inbound_events VALUES('f',1,'event-1',2);",
        )
        .unwrap();
        old.execute_batch(crate::search::MIGRATION).unwrap();
        old.pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        old.pragma_update(None, "user_version", 4).unwrap();
        if collision {
            old.execute("CREATE TABLE conversation_preferences (untouched TEXT)", [])
                .unwrap();
            drop(old);
            assert!(Store::open(&path).is_err());
            let original = Connection::open(&database).unwrap();
            assert_eq!(
                original
                    .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                    .unwrap(),
                4
            );
            assert_eq!(
                original
                    .query_row("SELECT body FROM messages WHERE id=2", [], |r| r
                        .get::<_, String>(0))
                    .unwrap(),
                "previous incoming"
            );
        } else {
            drop(old);
            let mut store = Store::open(&path).unwrap();
            assert_eq!(store.inbound_cursor("f").unwrap(), 1);
            assert_eq!(store.page(1, None, 4).unwrap()[0].id, 2);
            let unseen = rows(&store, Filter::Unread);
            assert_eq!((unseen[0].id, unseen[0].unread), (1, 1));
            assert!(!format!("{:?}", unseen[0]).contains("Fixture"));
            store
                .update_conversation(1, 0, Change::ReadThrough(2))
                .unwrap();
            assert!(rows(&store, Filter::Unread).is_empty());
        }
    }
}

#[test]
fn group_filter_uses_durable_roster_and_never_infers_from_label() {
    use crate::groups::FixtureActorId;
    let (root, mut store) = demo();
    store.put_conversation(10, "Group in name only").unwrap();
    let owner = FixtureActorId::new(1).unwrap();
    store
        .create_fixture_group(20, "A local group", owner)
        .unwrap();
    store
        .create_fixture_group(21, "Another local group", owner)
        .unwrap();
    store
        .update_conversation(21, 0, Change::Archive(true))
        .unwrap();
    let only = rows(&store, Filter::Groups);
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].id, 20);
    assert_eq!(only[0].kind, ConversationKind::FixtureGroup);
    assert_eq!(rows(&store, Filter::Archived)[0].id, 21);
    assert_eq!(
        rows(&store, Filter::Inbox)
            .into_iter()
            .find(|c| c.id == 10)
            .unwrap()
            .kind,
        ConversationKind::Direct
    );
    drop(store);
    let returned = Store::open(&root.path().join("demo")).unwrap();
    assert_eq!(rows(&returned, Filter::Groups), only);
}

mod favourites;
