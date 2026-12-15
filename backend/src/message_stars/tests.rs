use super::*;
use crate::{
    InboundReceipt, InboundText, SearchText, SendText, forward_text::fixtures as pre_forward,
    groups::FixtureActorId, local_chats::LocalChat,
};
use rusqlite::StatementStatus;
use std::{path::Path, sync::Barrier, thread};

fn open(path: &Path) -> Store {
    let mut store = Store::open(path).unwrap();
    for chat in [1, 2, 3] {
        store.put_conversation(chat, "Fixture chat").unwrap();
    }
    store
}

fn outbound(store: &mut Store, chat: ConversationId, key: &str) -> MessageId {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text: "Synthetic search canary",
            reply_to: None,
            now_ms: 2,
        })
        .unwrap()
}

fn received(store: &mut Store, chat: ConversationId, quote: MessageId) -> MessageId {
    let InboundReceipt::Applied(id) = store
        .ingest_text(InboundText {
            stream_key: "star-fixture",
            sequence: 1,
            event_key: "received",
            conversation: chat,
            text: "Synthetic received canary",
            reply_to: Some(quote),
            created_ms: 3,
        })
        .unwrap()
    else {
        panic!("first inbound fixture should be stored");
    };
    id
}

fn change(store: &mut Store, chat: ConversationId, id: MessageId, value: bool) -> StarState {
    let version = store.message_star(chat, id).unwrap().version;
    let StarOutcome::Applied(state) = store.set_message_star(version, value).unwrap() else {
        panic!("expected one new star transition");
    };
    assert_eq!(state.starred, value);
    state
}

fn ids(page: &StarPage) -> Vec<MessageId> {
    page.rows
        .iter()
        .map(|state| state.version.message())
        .collect()
}

#[test]
fn exact_cas_reopens_a_tombstone_and_never_treats_stale_same_value_as_applied() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let mut a = open(&profile);
    let id = outbound(&mut a, 1, "local");

    let unchanged = a.conn.total_changes();
    let original = a.message_star(1, id).unwrap();
    assert_eq!(original.version.conversation(), 1);
    assert_eq!(original.version.message(), id);
    assert_eq!(original.version.revision(), 0);
    assert!(!original.starred);
    assert_eq!(
        a.set_message_star(original.version, false).unwrap(),
        StarOutcome::Unchanged(original)
    );
    assert!(
        a.starred_messages(StarScope::All, None, 100)
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(a.conn.total_changes(), unchanged);

    let selected = change(&mut a, 1, id, true);
    assert_eq!(selected.version.revision(), 1);
    let unchanged = a.conn.total_changes();
    assert_eq!(
        a.set_message_star(original.version, true).unwrap(),
        StarOutcome::Refresh(selected)
    );
    assert_eq!(
        a.set_message_star(selected.version, true).unwrap(),
        StarOutcome::Unchanged(selected)
    );
    assert_eq!(a.conn.total_changes(), unchanged);
    let tombstone = change(&mut a, 1, id, false);
    assert_eq!(tombstone.version.revision(), 2);
    assert!(!tombstone.starred);
    drop(a);

    let mut reopened = Store::open(&profile).unwrap();
    assert_eq!(reopened.message_star(1, id).unwrap(), tombstone);
    let unchanged = reopened.conn.total_changes();
    assert_eq!(
        reopened.set_message_star(original.version, false).unwrap(),
        StarOutcome::Refresh(tombstone)
    );
    assert_eq!(reopened.conn.total_changes(), unchanged);
    assert_eq!(change(&mut reopened, 1, id, true).version.revision(), 3);
}

#[test]
fn references_and_tokens_are_scoped_even_with_identical_local_ids() {
    let root = tempfile::tempdir().unwrap();
    let mut a = open(&root.path().join("a"));
    let mut b = open(&root.path().join("b"));
    let old = outbound(&mut a, 1, "same-key");
    let mirrored = outbound(&mut b, 1, "same-key");
    let incoming = received(&mut a, 1, old);
    assert_eq!(old, mirrored);
    let one = change(&mut a, 1, old, true);
    let newest = change(&mut a, 1, incoming, true);
    let page = a
        .starred_messages(StarScope::Conversation(1), None, 1)
        .unwrap();
    assert_eq!(page.rows, [newest]);
    let cursor = page.next;
    assert!(cursor.is_some());
    assert!(matches!(
        b.starred_messages(StarScope::Conversation(1), cursor, 1),
        Err(Error::Invalid("message star cursor scope"))
    ));
    for scope in [StarScope::All, StarScope::Conversation(2)] {
        assert!(matches!(
            a.starred_messages(scope, cursor, 1),
            Err(Error::Invalid("message star cursor scope"))
        ));
    }
    assert!(matches!(
        a.starred_messages(StarScope::Conversation(0), None, 2),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        a.starred_messages(StarScope::Conversation(99), None, 2),
        Err(Error::MissingReference)
    ));
    for limit in [0, 101, usize::MAX] {
        assert!(matches!(
            a.starred_messages(StarScope::All, None, limit),
            Err(Error::Invalid(_))
        ));
    }
    assert!(matches!(
        a.message_star(2, old),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        a.message_star(2, i64::MAX),
        Err(Error::MissingReference)
    ));
    assert!(matches!(a.message_star(1, 0), Err(Error::Invalid(_))));
    let changes = b.conn.total_changes();
    assert!(matches!(
        b.set_message_star(one.version, true),
        Err(Error::Invalid("message star revision"))
    ));
    assert_eq!(b.conn.total_changes(), changes);
    assert!(!b.message_star(1, mirrored).unwrap().starred);
}

#[test]
fn keyset_is_exclusive_through_mutations_and_empty_chat_is_known() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = open(&temp.path().join("profile"));
    let low = outbound(&mut store, 1, "low");
    let newly_selectable = outbound(&mut store, 1, "gap");
    let other = outbound(&mut store, 2, "other");
    let high = outbound(&mut store, 1, "high");
    for (chat, id) in [(1, low), (2, other), (1, high)] {
        change(&mut store, chat, id, true);
    }

    let all = store.starred_messages(StarScope::All, None, 2).unwrap();
    assert_eq!(ids(&all), [high, other]);
    let pane = store
        .starred_messages(StarScope::Conversation(1), None, 1)
        .unwrap();
    assert_eq!(ids(&pane), [high]);
    let new_high = outbound(&mut store, 1, "new-high");
    change(&mut store, 1, new_high, true);
    change(&mut store, 1, newly_selectable, true);
    change(&mut store, 1, high, false);
    let next = store.starred_messages(StarScope::All, all.next, 2).unwrap();
    assert_eq!(ids(&next), [newly_selectable, low]);
    assert!(next.next.is_none());
    let next = store
        .starred_messages(StarScope::Conversation(1), pane.next, 9)
        .unwrap();
    assert_eq!(ids(&next), [newly_selectable, low]);
    assert!(next.next.is_none());
    assert_eq!(
        store
            .starred_messages(StarScope::Conversation(3), None, 5)
            .unwrap(),
        StarPage {
            rows: vec![],
            next: None
        }
    );
    assert_eq!(
        ids(&store.starred_messages(StarScope::All, None, 1).unwrap()),
        [new_high]
    );
}

#[test]
fn simultaneous_sqlite_writers_resolve_one_real_transition_no_automatic_replay() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let mut a = open(&path);
    let topic = outbound(&mut a, 1, "competing");
    let expected = a.message_star(1, topic).unwrap().version;
    let b = Store::open(&path).unwrap();
    let gate = Barrier::new(2);
    let outcomes = thread::scope(|scope| {
        let work = |mut store: Store| {
            gate.wait();
            store.set_message_star(expected, true).unwrap()
        };
        let a = scope.spawn(move || work(a));
        let b = scope.spawn(move || work(b));
        [a.join().unwrap(), b.join().unwrap()]
    });
    let persisted = Store::open(&path).unwrap().message_star(1, topic).unwrap();
    assert_eq!(persisted.version.revision(), 1);
    assert!(persisted.starred);
    assert!(
        matches!(outcomes, [StarOutcome::Applied(first), StarOutcome::Refresh(second)]
        | [StarOutcome::Refresh(first), StarOutcome::Applied(second)]
        if first == persisted && second == persisted)
    );
}

#[test]
fn exhausted_revision_and_corrupt_or_deleted_reference_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let mut store = open(&root.path().join("profile"));
    let active = outbound(&mut store, 1, "active");
    let obsolete = outbound(&mut store, 1, "tombstone");
    let remaining = outbound(&mut store, 2, "remain");
    change(&mut store, 1, active, true);
    change(&mut store, 1, obsolete, true);
    let tombstone = change(&mut store, 1, obsolete, false);
    change(&mut store, 2, remaining, true);

    store
        .conn
        .execute(
            "UPDATE message_star_state SET revision=?1 WHERE message_id=?2",
            params![i64::MAX, active],
        )
        .unwrap();
    let exhausted = store.message_star(1, active).unwrap();
    let before = store.conn.total_changes();
    assert!(matches!(
        store.set_message_star(exhausted.version, false),
        Err(Error::Invalid("message star revision exhausted"))
    ));
    assert_eq!(store.conn.total_changes(), before);
    assert_eq!(store.message_star(1, active).unwrap(), exhausted);

    // A different chat cannot claim this row even in direct SQL.
    assert!(
        store
            .conn
            .execute(
                "UPDATE message_star_state SET conversation_id=3 WHERE message_id=?1",
                [active]
            )
            .is_err()
    );
    for id in [active, obsolete] {
        store
            .conn
            .execute("DELETE FROM outbox WHERE message_id=?1", [id])
            .unwrap();
        store
            .conn
            .execute("DELETE FROM messages WHERE id=?1", [id])
            .unwrap();
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM message_star_state WHERE message_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }
    assert!(matches!(
        store.set_message_star(tombstone.version, true),
        Err(Error::MissingReference)
    ));
    assert_eq!(
        ids(&store.starred_messages(StarScope::All, None, 3).unwrap()),
        [remaining]
    );

    // Only manual foreign-key bypass can create this corruption; it isn't
    // mistaken for either an unstarred message or a valid page.
    store
        .conn
        .pragma_update(None, "foreign_keys", false)
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE message_star_state SET conversation_id=3 WHERE message_id=?1",
            [remaining],
        )
        .unwrap();
    store
        .conn
        .pragma_update(None, "foreign_keys", true)
        .unwrap();
    assert!(matches!(
        store.message_star(2, remaining),
        Err(Error::Invalid("stored message star"))
    ));
    assert!(matches!(
        store.starred_messages(StarScope::All, None, 3),
        Err(Error::Invalid("stored message star"))
    ));
}

fn exact_sql_steps<const N: usize>(
    conn: &Connection,
    sql: &str,
    bindings: [i64; N],
    index: &str,
) -> i32
where
    [i64; N]: rusqlite::Params,
{
    let explain = format!("EXPLAIN QUERY PLAN {sql}");
    let plan: Vec<String> = conn
        .prepare(&explain)
        .unwrap()
        .query_map(bindings, |row| row.get(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|line| line.contains(index) && line.contains("SEARCH")),
        "{plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|line| line.contains("TEMP B-TREE") || line.contains("SCAN")),
        "{plan:?}"
    );
    let mut stmt = conn.prepare(sql).unwrap();
    let fetched = stmt
        .query_map(bindings, |row| row.get::<_, MessageId>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(fetched.len(), 3);
    stmt.get_status(StatementStatus::VmStep)
}

#[test]
fn sparse_star_pages_seek_indexes_without_walking_history_or_other_chats() {
    let root = tempfile::tempdir().unwrap();
    let mut store = open(&root.path().join("profile"));
    for key in ["old-one", "old-two", "old-three"] {
        let id = outbound(&mut store, 1, key);
        change(&mut store, 1, id, true);
    }
    let all = || (PAGE_ALL, [i64::MAX, 3], "message_star_active_global");
    let chat = || {
        (
            PAGE_CHAT,
            [i64::MAX, 3, 1],
            "message_star_active_conversation",
        )
    };
    let (sql, bindings, index) = all();
    let old_global = exact_sql_steps(&store.conn, sql, bindings, index);
    let (sql, bindings, index) = chat();
    let old_chat = exact_sql_steps(&store.conn, sql, bindings, index);

    // Raw fixture bulk insert is not the user path. Materialize real messages,
    // delivery rows and sparse metadata (12k tombstones, then another 12k
    // active stars in an unrelated chat for the scoped bound).
    store
        .conn
        .execute_batch(
            "WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<12000)
         INSERT INTO messages(conversation_id,request_key,body,created_ms)
         SELECT 1+(i%2), 'sparse-'||i,'Synthetic history',i FROM seq;
         INSERT INTO outbox(message_id,phase,ready_ms)
         SELECT id,0,0 FROM messages WHERE id>3;
         INSERT INTO message_star_state(message_id,conversation_id,revision,starred)
         SELECT id,conversation_id,2,0 FROM messages WHERE id>3;",
        )
        .unwrap();
    let (sql, bindings, index) = all();
    let new_global = exact_sql_steps(&store.conn, sql, bindings, index);
    assert!(
        new_global <= old_global + 24,
        "{old_global} -> {new_global}"
    );

    store
        .conn
        .execute_batch(
            "WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<12000)
         INSERT INTO messages(conversation_id,request_key,body,created_ms)
         SELECT 2, 'other-active-'||i,'Synthetic other history',i FROM seq;
         INSERT INTO outbox(message_id,phase,ready_ms)
         SELECT id,0,0 FROM messages WHERE id>12003;
         INSERT INTO message_star_state(message_id,conversation_id,revision,starred)
         SELECT id,conversation_id,1,1 FROM messages WHERE id>12003;",
        )
        .unwrap();
    let (sql, bindings, index) = chat();
    let new_chat = exact_sql_steps(&store.conn, sql, bindings, index);
    assert!(new_chat <= old_chat + 24, "{old_chat} -> {new_chat}");
    println!(
        "sparse star SQL VM steps (baseline -> +12k irrelevant rows): global {old_global} -> {new_global}; scoped {old_chat} -> {new_chat}"
    );
    let page = store
        .starred_messages(StarScope::Conversation(1), None, 2)
        .unwrap();
    assert_eq!(ids(&page), [3, 2]);
    assert_eq!(
        ids(&store
            .starred_messages(StarScope::Conversation(1), page.next, 2)
            .unwrap()),
        [1]
    );
}

fn version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
}

fn native_v13(path: &Path) -> Store {
    let conn = Connection::open(crate::private_profile(path).unwrap()).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.pragma_update(None, "trusted_schema", false).unwrap();
    for sql in [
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
    ] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 13).unwrap();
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

#[test]
fn genuine_v13_upgrade_is_additive_for_prior_profile_projection() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("profile");
    let mut old = native_v13(&path);
    // This is a real v13 schema: seed its exact old key→conversation
    // receipt, not the current create method which also writes name metadata.
    let local = {
        let tx = old
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let id = crate::conversation_identity::next_allocated_conversation(&tx)
            .unwrap()
            .unwrap();
        let label = "Existing local chat";
        tx.execute(
            "INSERT INTO conversations(id,label) VALUES(?1,?2)",
            rusqlite::params![id, label],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO local_chat_creations(request_key,conversation_id) VALUES(?1,?2)",
            rusqlite::params![[9_u8; 16], id],
        )
        .unwrap();
        tx.commit().unwrap();
        LocalChat {
            id,
            label: label.to_owned(),
        }
    };
    let actor = FixtureActorId::new(11).unwrap();
    let group = old
        .create_allocated_fixture_group("Existing group", actor)
        .unwrap()
        .conversation();
    let roster = old.fixture_group(group, actor).unwrap();
    let poll = old
        .create_fixture_poll(
            actor,
            crate::group_polls::NewFixturePoll {
                conversation: group,
                question: "Fixture poll remains exact",
                options: &["Yes", "No"],
                mode: crate::group_polls::FixturePollMode::Single,
                now_ms: 12,
                cutoff_ms: 30,
            },
        )
        .unwrap();
    let prior_poll = old.fixture_poll(poll, actor, 13).unwrap();
    let outbound = pre_forward::seed_outgoing(
        &mut old,
        SendText {
            conversation: local.id,
            request_key: "upgrade",
            text: "Synthetic search canary",
            reply_to: None,
            now_ms: 2,
        },
    );
    let inbound = received(&mut old, local.id, outbound);
    let draft = old
        .save_draft(
            old.draft(local.id).unwrap().version,
            "Unsent fixture",
            Some(inbound),
        )
        .unwrap();
    let search = SearchText {
        query: "canary",
        conversation: Some(local.id),
        before: None,
        limit: 10,
    };
    let before_search = pre_forward::search(&old, search);
    let before_timeline = pre_forward::page(&old, local.id, 10);
    let profile = old.profile;
    assert_eq!(version(&old.conn), 13);
    assert_eq!(before_timeline.len(), 2);
    assert!(old.starred_messages(StarScope::All, None, 3).is_err());
    drop(old);

    let mut upgraded = Store::open(&path).unwrap();
    assert_eq!(version(&upgraded.conn), crate::SCHEMA);
    assert_eq!(upgraded.profile, profile);
    assert_eq!(upgraded.local_chat(local.id).unwrap(), Some(local.clone()));
    assert_eq!(upgraded.fixture_group(group, actor).unwrap(), roster);
    assert_eq!(upgraded.fixture_poll(poll, actor, 13).unwrap(), prior_poll);
    assert_eq!(upgraded.draft(local.id).unwrap(), draft);
    assert_eq!(upgraded.inbound_cursor("star-fixture").unwrap(), 1);
    assert_eq!(upgraded.search_messages(search).unwrap(), before_search);
    assert_eq!(upgraded.page(local.id, None, 10).unwrap(), before_timeline);
    assert_eq!(
        upgraded
            .message_star(local.id, outbound)
            .unwrap()
            .version
            .revision(),
        0
    );
    assert!(
        upgraded
            .starred_messages(StarScope::All, None, 3)
            .unwrap()
            .rows
            .is_empty()
    );
    let starred = change(&mut upgraded, local.id, inbound, true);
    assert_eq!(upgraded.search_messages(search).unwrap(), before_search);
    assert_eq!(upgraded.page(local.id, None, 10).unwrap(), before_timeline);
    assert_eq!(upgraded.draft(local.id).unwrap(), draft);
    drop(upgraded);

    let reopened = Store::open(&path).unwrap();
    assert_eq!(
        reopened
            .starred_messages(StarScope::All, None, 1)
            .unwrap()
            .rows,
        [starred]
    );
    assert_eq!(reopened.local_chat(local.id).unwrap(), Some(local));
}

#[test]
fn late_migration_collision_rolls_back_both_new_table_and_first_index() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("profile");
    let mut old = native_v13(&path);
    old.put_conversation(1, "Existing conversation").unwrap();
    let message = pre_forward::seed_outgoing(
        &mut old,
        SendText {
            conversation: 1,
            request_key: "preserve-collision",
            text: "Synthetic search canary",
            reply_to: None,
            now_ms: 2,
        },
    );
    old.conn
        .execute(
            "CREATE INDEX message_star_active_conversation ON messages(created_ms)",
            [],
        )
        .unwrap();
    let file = path.join(crate::NAME);
    drop(old);
    let bytes = std::fs::read(&file).unwrap();
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    let conn = Connection::open(file).unwrap();
    assert_eq!(version(&conn), 13);
    let leftover: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('message_star_state','message_star_active_global')",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(leftover, 0);
    let existing: MessageId = conn
        .query_row("SELECT id FROM messages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(existing, message);
}
