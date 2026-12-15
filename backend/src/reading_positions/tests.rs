use super::*;
use crate::SendText;

fn fixture() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("profile")).unwrap();
    store.put_conversation(1, "First fixture").unwrap();
    store.put_conversation(2, "Other fixture").unwrap();
    (root, store)
}

fn message(store: &mut Store, chat: ConversationId, key: &str) -> MessageId {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text: "Synthetic sample",
            reply_to: None,
            now_ms: 24,
        })
        .unwrap()
}

fn anchor(message: MessageId, offset: i16) -> ReadingPosition {
    ReadingPosition::Anchor {
        message,
        offset: ReadingOffset::new(offset).unwrap(),
    }
}

#[test]
fn per_chat_anchor_reopens_and_latest_reset_prevents_aba() {
    let (root, mut store) = fixture();
    let message = message(&mut store, 1, "first");
    let no_write = store.conn.total_changes();
    let empty = store.reading_position(1).unwrap();
    assert_eq!(empty.version.revision(), 0);
    assert_eq!(empty.position, ReadingPosition::Latest);
    assert_eq!(
        store
            .save_reading_position(empty.version, ReadingPosition::Latest)
            .unwrap(),
        ReadingOutcome::Applied(empty)
    );
    assert_eq!(store.conn.total_changes(), no_write);
    let ReadingOutcome::Applied(saved) = store
        .save_reading_position(empty.version, anchor(message, -123))
        .unwrap()
    else {
        panic!("anchor not saved");
    };
    assert_eq!(saved.version.conversation(), 1);
    assert_eq!(saved.version.revision(), 1);
    drop(store);

    let mut store = Store::open(&root.path().join("profile")).unwrap();
    assert_eq!(store.reading_position(1).unwrap(), saved);
    assert_eq!(store.reading_position(2).unwrap().version.revision(), 0);
    assert_eq!(
        store.reading_position(2).unwrap().position,
        ReadingPosition::Latest
    );
    let ReadingOutcome::Applied(latest) = store
        .save_reading_position(saved.version, ReadingPosition::Latest)
        .unwrap()
    else {
        panic!("latest not set");
    };
    assert_eq!(latest.version.revision(), 2);
    assert_eq!(
        store
            .save_reading_position(empty.version, anchor(message, -11))
            .unwrap(),
        ReadingOutcome::Refresh(latest)
    );
    assert_eq!(store.reading_position(1).unwrap(), latest);
}

#[test]
fn foreign_anchor_and_foreign_version_do_not_write() {
    let (_a, one) = fixture();
    let (_b, mut two) = fixture();
    let same_chat_there = one.reading_position(1).unwrap();
    let local = two.reading_position(1).unwrap();
    let other_id = message(&mut two, 2, "elsewhere");

    assert!(matches!(
        two.save_reading_position(same_chat_there.version, anchor(other_id, 0)),
        Err(Error::Invalid("reading revision"))
    ));
    assert!(matches!(
        two.save_reading_position(local.version, anchor(other_id, 0)),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        two.save_reading_position(local.version, anchor(other_id + 100, 0)),
        Err(Error::MissingReference)
    ));
    assert_eq!(two.reading_position(1).unwrap(), local);
}

#[test]
fn deleted_anchor_falls_back_to_latest_without_losing_revision() {
    let (_root, mut store) = fixture();
    let first = message(&mut store, 1, "delete-later");
    let unrelated = message(&mut store, 2, "other-remains");
    let initial = store.reading_position(1).unwrap();
    let ReadingOutcome::Applied(anchored) = store
        .save_reading_position(initial.version, anchor(first, -20))
        .unwrap()
    else {
        panic!("expected stored anchor");
    };

    // No anchor FK may block future message retention/deletion.
    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [first])
        .unwrap();
    store
        .conn
        .execute("DELETE FROM messages WHERE id=?1", [first])
        .unwrap();
    let no_write = store.conn.total_changes();
    let fallback = store.reading_position(1).unwrap();
    assert_eq!(fallback.version, anchored.version);
    assert_eq!(fallback.position, ReadingPosition::Latest);
    assert_eq!(store.conn.total_changes(), no_write);
    assert!(matches!(
        store.context_around(1, unrelated, 10),
        Err(Error::MissingReference)
    ));
    let ReadingOutcome::Applied(reset) = store
        .save_reading_position(fallback.version, ReadingPosition::Latest)
        .unwrap()
    else {
        panic!("expected effective latest reset");
    };
    assert_eq!(reset.version.revision(), fallback.version.revision() + 1);
}

#[test]
fn persisted_foreign_anchor_is_never_exposed_even_under_fixture_corruption() {
    let (_root, mut store) = fixture();
    let foreign = message(&mut store, 2, "other");
    store
        .conn
        .execute(
            "INSERT INTO conversation_reading_positions VALUES (1,3,?1,5)",
            [foreign],
        )
        .unwrap();
    let safe = store.reading_position(1).unwrap();
    assert_eq!(safe.version.revision(), 3);
    assert_eq!(safe.position, ReadingPosition::Latest);
    assert_eq!(
        store.reading_position(2).unwrap().position,
        ReadingPosition::Latest
    );
}

#[test]
fn offset_type_and_sql_constraint_refuse_invalid_boundary() {
    let (_root, store) = fixture();
    assert_eq!(ReadingOffset::new(-4096).unwrap().points(), -4096);
    assert_eq!(ReadingOffset::new(256).unwrap().points(), 256);
    assert!(ReadingOffset::new(-4097).is_err());
    assert!(ReadingOffset::new(257).is_err());
    for input in [
        "INSERT INTO conversation_reading_positions VALUES (1,1,NULL,4)",
        "INSERT INTO conversation_reading_positions VALUES (1,1,4,NULL)",
        "INSERT INTO conversation_reading_positions VALUES (1,1,4,256.5)",
        "INSERT INTO conversation_reading_positions VALUES (1,1,0,-1)",
        "INSERT INTO conversation_reading_positions VALUES (1,1,2,-4097)",
    ] {
        assert!(store.conn.execute(input, []).is_err(), "{input}");
    }
}

#[test]
fn profile_token_is_validated_before_reading_scoped_state() {
    let (_one, owner) = fixture();
    let (_two, mut unrelated) = fixture();
    let foreign = owner.reading_position(1).unwrap();
    unrelated
        .conn
        .execute("DROP TABLE conversation_reading_positions", [])
        .unwrap();
    assert!(matches!(
        unrelated.save_reading_position(foreign.version, ReadingPosition::Latest),
        Err(Error::Invalid("reading revision"))
    ));
}

#[test]
fn concurrent_cas_never_combines_anchor_and_offset_from_different_writes() {
    use std::{sync::Barrier, thread};
    let (root, mut store) = fixture();
    let one = message(&mut store, 1, "first-contender");
    let two = message(&mut store, 1, "second-contender");
    let old = store.reading_position(1).unwrap();
    let barrier = Barrier::new(2);
    let path = root.path().join("profile");
    let (a, b) = thread::scope(|scope| {
        let spawn = |position| {
            let path = &path;
            let barrier = &barrier;
            scope.spawn(move || {
                let mut store = Store::open(path).unwrap();
                barrier.wait();
                store.save_reading_position(old.version, position).unwrap()
            })
        };
        let a = spawn(anchor(one, -4096));
        let b = spawn(anchor(two, 256));
        (a.join().unwrap(), b.join().unwrap())
    });
    let ((ReadingOutcome::Applied(winner), ReadingOutcome::Refresh(observed))
    | (ReadingOutcome::Refresh(observed), ReadingOutcome::Applied(winner))) = (a, b)
    else {
        panic!("expected exactly one CAS winner");
    };
    assert_eq!(winner, observed);
    assert_eq!(winner.version.revision(), 1);
    assert!(winner.position == anchor(one, -4096) || winner.position == anchor(two, 256));
    assert_eq!(store.reading_position(1).unwrap(), winner);
}

#[test]
fn sql_refuses_commit_without_partial_change_and_revision_overflow_is_safe() {
    let (_root, mut store) = fixture();
    let message = message(&mut store, 1, "rollback");
    let initial = store.reading_position(1).unwrap();
    let ReadingOutcome::Applied(saved) = store
        .save_reading_position(initial.version, anchor(message, -4))
        .unwrap()
    else {
        panic!("expected stored anchor");
    };
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER no_reading_write BEFORE UPDATE ON conversation_reading_positions
         BEGIN SELECT RAISE(ABORT, 'fixture rollback'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.save_reading_position(saved.version, ReadingPosition::Latest),
        Err(Error::Sql(_))
    ));
    assert_eq!(store.reading_position(1).unwrap(), saved);
    store
        .conn
        .execute_batch("DROP TRIGGER no_reading_write;")
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE conversation_reading_positions SET revision=?1 WHERE conversation_id=1",
            [i64::MAX],
        )
        .unwrap();
    let at_max = store.reading_position(1).unwrap();
    assert!(matches!(
        store.save_reading_position(at_max.version, ReadingPosition::Latest),
        Err(Error::Invalid("reading revision"))
    ));
    assert_eq!(store.reading_position(1).unwrap(), at_max);
}

fn native_v11(path: &std::path::Path) -> Store {
    let file = crate::private_profile(path).unwrap();
    let conn = Connection::open(file).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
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
    ] {
        conn.execute_batch(migration).unwrap();
    }
    conn.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 11).unwrap();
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
fn v11_upgrade_preserves_profile_desktop_options_and_existing_activity() {
    use crate::{
        Delivery, SearchText,
        desktop_preferences::{
            DesktopPreferenceChange, DesktopPreferenceOutcome, DesktopTheme, SidebarWidth,
        },
        forward_text::fixtures as pre_forward,
        group_polls::{FixturePollMode, NewFixturePoll},
        groups::FixtureActorId,
        inbox_state::Preferences,
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let mut old = native_v11(&path);
    old.put_conversation(1, "Direct fixture").unwrap();
    let chat = 1;
    let profile = old.profile;
    let posted = pre_forward::seed_outgoing(
        &mut old,
        SendText {
            conversation: chat,
            request_key: "pre-upgrade",
            text: "Synthetic sample",
            reply_to: None,
            now_ms: 24,
        },
    );
    let quoted = old
        .save_draft(
            old.draft(chat).unwrap().version,
            "Preserve quoted unsent text",
            Some(posted),
        )
        .unwrap();
    // This deliberately pre-v15 fixture does not have the favourite column.
    old.conn
        .execute(
            "INSERT INTO conversation_preferences(conversation_id,revision,pinned)
             VALUES(?1,1,1)",
            [chat],
        )
        .unwrap();
    let pinned = Preferences {
        revision: 1,
        pinned: true,
        ..Preferences::default()
    };
    let actor = FixtureActorId::new(1).unwrap();
    old.create_fixture_group(2, "Group fixture", actor).unwrap();
    old.create_fixture_poll(
        actor,
        NewFixturePoll {
            conversation: 2,
            question: "Keep discoverable",
            options: &["one", "two"],
            mode: FixturePollMode::Single,
            now_ms: 5,
            cutoff_ms: 90,
        },
    )
    .unwrap();
    let poll_page = old.fixture_poll_page(2, actor, 10, None, 6).unwrap();
    assert_eq!(poll_page.rows.len(), 1);
    let desktop = old.desktop_preferences().unwrap();
    let DesktopPreferenceOutcome::Applied(desktop) = old
        .update_desktop_preferences(
            desktop.version,
            DesktopPreferenceChange {
                theme: Some(DesktopTheme::Dark),
                sidebar_width: Some(SidebarWidth::new(436).unwrap()),
            },
        )
        .unwrap()
    else {
        panic!("expected v11 preferences");
    };
    assert!(old.reading_position(chat).is_err());
    drop(old);

    let mut store = Store::open(&path).unwrap();
    assert_eq!(
        store
            .conn
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        crate::SCHEMA
    );
    assert_eq!(store.profile, profile);
    assert_eq!(store.desktop_preferences().unwrap(), desktop);
    assert_eq!(store.draft(chat).unwrap(), quoted);
    assert_eq!(store.conversation_preferences(chat).unwrap(), pinned);
    assert_eq!(
        store.fixture_poll_page(2, actor, 10, None, 6).unwrap(),
        poll_page
    );
    let history = store.page(chat, None, 10).unwrap();
    assert_eq!(
        (history[0].id, history[0].delivery),
        (posted, Delivery::Queued)
    );
    let search = store
        .search_messages(SearchText {
            query: "Synthetic",
            conversation: Some(chat),
            before: None,
            limit: 8,
        })
        .unwrap();
    assert_eq!(search.rows[0].id, posted);

    let initial = store.reading_position(chat).unwrap();
    assert_eq!(initial.version.revision(), 0);
    let ReadingOutcome::Applied(saved) = store
        .save_reading_position(initial.version, anchor(posted, -88))
        .unwrap()
    else {
        panic!("expected v12 position");
    };
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.reading_position(chat).unwrap(), saved);
    assert_eq!(store.desktop_preferences().unwrap(), desktop);
    assert_eq!(store.draft(chat).unwrap(), quoted);
}

#[test]
fn v12_migration_collision_rolls_back_ddl_and_leaves_v11_state_and_marker() {
    use crate::desktop_preferences::{DesktopPreferenceChange, DesktopTheme};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let mut old = native_v11(&path);
    let default = old.desktop_preferences().unwrap();
    old.update_desktop_preferences(
        default.version,
        DesktopPreferenceChange {
            theme: Some(DesktopTheme::Light),
            sidebar_width: None,
        },
    )
    .unwrap();
    old.conn
        .execute_batch(
            "CREATE TABLE conversation_reading_positions(sentinel INTEGER);
         INSERT INTO conversation_reading_positions VALUES(1201);",
        )
        .unwrap();
    drop(old);
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    let db = Connection::open(path.join(crate::NAME)).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        11
    );
    assert_eq!(
        db.query_row(
            "SELECT sentinel FROM conversation_reading_positions",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1201
    );
    assert_eq!(
        db.query_row(
            "SELECT revision,theme,sidebar_width FROM desktop_preferences",
            [],
            |r| Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?
            ))
        )
        .unwrap(),
        (1, 1, 336)
    );
}
