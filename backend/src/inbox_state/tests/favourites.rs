use super::*;

fn fav(store: &mut Store, chat: ConversationId, yes: bool) -> Preferences {
    let before = store.conversation_preferences(chat).unwrap();
    store
        .update_conversation(chat, before.revision, Change::Favourite(yes))
        .unwrap()
}

fn ids(page: &Page) -> Vec<ConversationId> {
    page.rows.iter().map(|row| row.id).collect()
}

#[test]
fn favourite_is_independent_from_pin_mute_and_archive() {
    let (root, mut store) = demo();
    let pin = store.update_conversation(1, 0, Change::Pin(true)).unwrap();
    let mute = store
        .update_conversation(1, pin.revision, Change::Mute(true))
        .unwrap();
    assert!(!mute.favourite);
    assert!(rows(&store, Filter::Favourites).is_empty());

    let added = fav(&mut store, 1, true);
    assert_eq!(
        added,
        Preferences {
            favourite: true,
            revision: mute.revision + 1,
            ..mute
        }
    );
    assert_eq!(fav(&mut store, 1, true), added);
    assert_eq!(fav(&mut store, 2, false), Preferences::default());

    let archived = store
        .update_conversation(1, added.revision, Change::Archive(true))
        .unwrap();
    assert!(archived.favourite);
    assert!(rows(&store, Filter::Favourites).is_empty());
    assert!(!rows(&store, Filter::Inbox).iter().any(|r| r.id == 1));

    drop(store);
    let mut reopened = Store::open(&root.path().join("demo")).unwrap();
    assert_eq!(reopened.conversation_preferences(1).unwrap(), archived);
    assert_eq!(rows(&reopened, Filter::Archived)[0].preferences, archived);
    assert!(rows(&reopened, Filter::Favourites).is_empty());
    let restored = reopened
        .update_conversation(1, archived.revision, Change::Archive(false))
        .unwrap();
    assert!(restored.favourite && restored.pinned && restored.muted);
    let first = reopened
        .list_conversations(Filter::Favourites, None, 1)
        .unwrap();
    assert_eq!(ids(&first), [1]);
    assert_eq!(first.rows[0].preferences, restored);
    assert!(first.next.is_none());

    let removed = fav(&mut reopened, 1, false);
    assert_eq!(
        removed,
        Preferences {
            favourite: false,
            revision: restored.revision + 1,
            ..restored
        }
    );
    assert!(rows(&reopened, Filter::Favourites).is_empty());
}

#[test]
fn favourites_filter_before_seek_and_limit_and_rejects_foreign_cursors() {
    let (root, mut store) = demo();
    // 5 is a pinned archived favourite. 1 is pinned but not a favourite.
    // 4 is the newest non-archived ordinary chat, but not a favourite.
    store.put_conversation(5, "Synthetic archive").unwrap();
    store.update_conversation(1, 0, Change::Pin(true)).unwrap();
    receive(&mut store, 1, 2);
    receive(&mut store, 2, 3);
    receive(&mut store, 3, 4);
    receive(&mut store, 4, 5);
    fav(&mut store, 2, true);
    fav(&mut store, 3, true);
    let pinned_favourite = store.update_conversation(2, 1, Change::Pin(true)).unwrap();
    assert!(pinned_favourite.favourite);
    let fifth = fav(&mut store, 5, true);
    let fifth = store
        .update_conversation(5, fifth.revision, Change::Pin(true))
        .unwrap();
    store
        .update_conversation(5, fifth.revision, Change::Archive(true))
        .unwrap();

    let first = store
        .list_conversations(Filter::Favourites, None, 1)
        .unwrap();
    assert_eq!(ids(&first), [2]);
    assert_eq!(first.rows[0].unread, 1);
    let cursor = first.next.unwrap();
    assert!(!format!("{cursor:?}").contains("profile"));
    assert!(matches!(
        store.list_conversations(Filter::Inbox, Some(cursor), 1),
        Err(Error::Invalid("inbox cursor scope"))
    ));
    let ordinary = store.list_conversations(Filter::Inbox, None, 1).unwrap();
    assert!(matches!(
        store.list_conversations(Filter::Favourites, ordinary.next, 1),
        Err(Error::Invalid("inbox cursor scope"))
    ));

    let other = Store::open(&root.path().join("other")).unwrap();
    assert!(matches!(
        other.list_conversations(Filter::Favourites, Some(cursor), 1),
        Err(Error::Invalid("inbox cursor scope"))
    ));
    drop(store);
    let reopened = Store::open(&root.path().join("demo")).unwrap();
    let tail = reopened
        .list_conversations(Filter::Favourites, Some(cursor), 2)
        .unwrap();
    assert_eq!(ids(&tail), [3]);
    assert!(tail.next.is_none());
    assert_eq!(
        rows(&reopened, Filter::Inbox)
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        [2, 1, 4, 3]
    );
}

#[test]
fn competing_profile_clients_share_one_conversation_revision() {
    let (root, mut first) = demo();
    let mut second = Store::open(&root.path().join("demo")).unwrap();
    let saved = fav(&mut first, 1, true);
    assert!(matches!(
        second.update_conversation(1, 0, Change::Favourite(true)),
        Err(UpdateError::Stale { current }) if current == saved
    ));
    assert!(matches!(
        second.update_conversation(1, 0, Change::MarkUnread(true)),
        Err(UpdateError::Stale { current }) if current == saved
    ));
    let updated = second
        .update_conversation(1, saved.revision, Change::MarkUnread(true))
        .unwrap();
    assert!(updated.favourite && updated.marked_unread);
    assert_eq!(first.conversation_preferences(1).unwrap(), updated);
    assert!(matches!(
        first.update_conversation(99, 0, Change::Favourite(true)),
        Err(UpdateError::Store(Error::MissingReference))
    ));
}

fn native_v14(path: &std::path::Path) -> Store {
    let conn = rusqlite::Connection::open(crate::private_profile(path).unwrap()).unwrap();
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
    ] {
        conn.execute_batch(migration).unwrap();
    }
    conn.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 14).unwrap();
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

fn schema(conn: &rusqlite::Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
}

#[test]
fn v14_upgrade_does_not_infer_favourites_from_prior_preferences_or_stars() {
    use crate::{SearchText, forward_text::fixtures as pre_forward, message_stars::StarOutcome};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("v14");
    let mut old = native_v14(&path);
    old.put_conversation(1, "Existing preference row").unwrap();
    old.put_conversation(2, "Existing archived row").unwrap();
    old.put_conversation(3, "No preference row").unwrap();
    let first = receive(&mut old, 1, 1);
    let later = receive(&mut old, 2, 1);
    let outgoing = pre_forward::seed_outgoing(
        &mut old,
        SendText {
            conversation: 1,
            request_key: "before-favourites",
            text: "Previous queued local text",
            reply_to: Some(later),
            now_ms: 9,
        },
    );
    old.conn
        .execute(
            "INSERT INTO conversation_preferences(
                 conversation_id,revision,pinned,archived,muted,mark_unread,read_through)
             VALUES (1,9,1,0,1,1,?1)",
            [first],
        )
        .unwrap();
    old.conn
        .execute(
            "INSERT INTO conversation_preferences(conversation_id,revision,archived)
             VALUES (2,5,1)",
            [],
        )
        .unwrap();
    let StarOutcome::Applied(starred) = old
        .set_message_star(old.message_star(1, first).unwrap().version, true)
        .unwrap()
    else {
        panic!("expected the v14 star");
    };
    let StarOutcome::Applied(second_star) = old
        .set_message_star(old.message_star(1, later).unwrap().version, true)
        .unwrap()
    else {
        panic!("expected an active v14 star");
    };
    let StarOutcome::Applied(tombstone) = old.set_message_star(second_star.version, false).unwrap()
    else {
        panic!("expected a retained v14 star revision");
    };
    let draft = old
        .save_draft(
            old.draft(1).unwrap().version,
            "Unsent synthetic text",
            Some(later),
        )
        .unwrap();
    let search = SearchText {
        query: "input",
        conversation: Some(1),
        before: None,
        limit: 8,
    };
    let timeline = pre_forward::page(&old, 1, 8);
    let indexed = pre_forward::search(&old, search);
    let profile = old.profile;
    assert_eq!(schema(&old.conn), 14);
    drop(old);

    let store = Store::open(&path).unwrap();
    assert_eq!(schema(&store.conn), crate::SCHEMA);
    assert_eq!(store.profile, profile);
    assert_eq!(
        store.conversation_preferences(1).unwrap(),
        Preferences {
            revision: 9,
            pinned: true,
            archived: false,
            muted: true,
            marked_unread: true,
            read_through: first,
            favourite: false,
        }
    );
    assert_eq!(
        store.conversation_preferences(2).unwrap(),
        Preferences {
            revision: 5,
            archived: true,
            ..Preferences::default()
        }
    );
    assert_eq!(
        store.conversation_preferences(3).unwrap(),
        Preferences::default()
    );
    assert_eq!(rows(&store, Filter::Archived)[0].id, 2);
    assert_eq!(rows(&store, Filter::Unread)[0].unread, 1);
    assert!(rows(&store, Filter::Favourites).is_empty());
    assert_eq!(store.message_star(1, first).unwrap(), starred);
    assert_eq!(store.message_star(1, later).unwrap(), tombstone);
    assert_eq!(store.draft(1).unwrap(), draft);
    assert_eq!(store.page(1, None, 8).unwrap(), timeline);
    let phase: i64 = store
        .conn
        .query_row(
            "SELECT phase FROM outbox WHERE message_id=?1",
            [outgoing],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(phase, 0);
    assert_eq!(store.search_messages(search).unwrap(), indexed);
    assert!(
        store
            .conn
            .execute(
                "UPDATE conversation_preferences SET favourite=2 WHERE conversation_id=1",
                [],
            )
            .is_err()
    );
    assert!(!store.conversation_preferences(1).unwrap().favourite);
}

#[test]
fn v15_schema_collision_rolls_back_without_touching_v14_metadata() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("v14-collision");
    let mut old = native_v14(&path);
    old.put_conversation(1, "Existing synthetic chat").unwrap();
    old.conn
        .execute_batch(
            "ALTER TABLE conversation_preferences ADD COLUMN favourite TEXT DEFAULT 'sentinel';
             INSERT INTO conversation_preferences(conversation_id,revision,pinned)
             VALUES (1,4,1);",
        )
        .unwrap();
    let profile = old.profile;
    let read_ddl = |conn: &rusqlite::Connection| -> String {
        conn.query_row(
            "SELECT sql FROM sqlite_schema WHERE name='conversation_preferences'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let old_ddl = read_ddl(&old.conn);
    drop(old);
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    let untouched = rusqlite::Connection::open(path.join(crate::NAME)).unwrap();
    assert_eq!(schema(&untouched), 14);
    assert_eq!(read_ddl(&untouched), old_ddl);
    let retained_profile: [u8; 16] = untouched
        .query_row("SELECT token_scope FROM profile", [], |r| r.get(0))
        .unwrap();
    assert_eq!(retained_profile, profile);
    let original = untouched
        .query_row(
            "SELECT revision,pinned,favourite FROM conversation_preferences WHERE conversation_id=1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, String>(2)?)),
        )
        .unwrap();
    assert_eq!(original, (4, true, "sentinel".to_owned()));
}

#[test]
fn actor_returns_acknowledged_favourite_then_current_state_on_stale_write() {
    use crate::application::{LocalApplication, PreferenceResult};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("actor");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "Local direct")
        .unwrap()
        .wait()
        .unwrap();
    let applied = app
        .update_conversation(1, 0, Change::Favourite(true))
        .unwrap();
    let stale = app.update_conversation(1, 0, Change::Pin(true)).unwrap();
    let PreferenceResult::Applied(saved) = applied.wait().unwrap() else {
        panic!("first actor request must apply");
    };
    assert!(saved.favourite && !saved.pinned);
    assert_eq!(stale.wait().unwrap(), PreferenceResult::Refresh(saved));
    let page = app
        .inbox_page(Filter::Favourites, None, 1)
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(ids(&page), [1]);
    assert_eq!(page.rows[0].preferences, saved);
    app.close().unwrap();
    let reopened = LocalApplication::start(path).unwrap();
    assert_eq!(
        reopened
            .conversation_preferences(1)
            .unwrap()
            .wait()
            .unwrap(),
        saved
    );
    reopened.close().unwrap();
}

#[test]
fn exact_summary_and_filtered_page_share_the_favourite_projection() {
    let (_root, mut store) = demo();
    let id = 1;
    let latest = receive(&mut store, 1, id);
    let saved = fav(&mut store, id, true);
    let direct = store.conversation_summary(id).unwrap();
    assert_eq!((direct.latest, direct.unread), (Some(latest), 1));
    assert_eq!(direct.preferences, saved);
    assert_eq!(rows(&store, Filter::Favourites), [direct]);

    store
        .update_conversation(id, saved.revision, Change::Archive(true))
        .unwrap();
    assert!(
        store
            .conversation_summary(id)
            .unwrap()
            .preferences
            .favourite
    );
    assert!(rows(&store, Filter::Favourites).is_empty());
}
