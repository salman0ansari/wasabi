use super::*;
use crate::{
    SendText,
    groups::FixtureActorId,
    inbox_state::{ConversationKind, Filter},
};
use std::{path::Path, sync::Barrier, thread};

fn prepare(path: &Path) -> Store {
    let store = Store::open(path).unwrap();
    assert_eq!(schema_version(&store.conn), crate::SCHEMA);
    assert!(store.local_chat_page(None, 1).unwrap().rows.is_empty());
    store
}

fn schema_version(conn: &rusqlite::Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn create(store: &mut Store, key: u128, label: &str) -> Result<LocalChat> {
    store.create_local_chat(CreateLocalChat {
        request_key: key.to_be_bytes(),
        label,
    })
}

fn group_owner() -> FixtureActorId {
    FixtureActorId::new(1).unwrap()
}

#[test]
fn exact_replay_reopens_one_direct_chat_and_equal_names_are_distinct() {
    let profile = tempfile::tempdir().unwrap();
    let mut store = prepare(&profile.path().join("preview"));
    store.put_conversation(1, "Fixture seed").unwrap();
    store.put_conversation(3000, "Tracked separately").unwrap();
    let group = store
        .create_allocated_fixture_group("Group", group_owner())
        .unwrap();
    let a = create(&mut store, 1, "  Day hike 🥾 ").unwrap();
    let b = create(&mut store, 2, "Day hike 🥾").unwrap();
    assert_eq!(a.id, group.conversation() + 1);
    assert_eq!(b.id, a.id + 1);
    assert_eq!(a.label, b.label);
    assert_eq!(create(&mut store, 1, "Day hike 🥾").unwrap(), a);
    assert!(matches!(
        create(&mut store, 1, "Changed"),
        Err(Error::Conflict)
    ));
    assert_eq!(store.local_chat(a.id).unwrap(), Some(a.clone()));
    assert!(store.local_chat(group.conversation()).unwrap().is_none());
    assert!(store.local_chat(3000).unwrap().is_none());
    let page = store.list_conversations(Filter::Inbox, None, 20).unwrap();
    let direct = page.rows.iter().find(|row| row.id == a.id).unwrap();
    assert_eq!(direct.kind, ConversationKind::Direct);
    assert!(direct.latest.is_none());
    assert!(store.page(a.id, None, 20).unwrap().is_empty());
    assert!(store.claim_next(10, 10).unwrap().is_none());
    drop(store);

    let mut reopened = Store::open(&profile.path().join("preview")).unwrap();
    assert_eq!(create(&mut reopened, 1, "Day hike 🥾").unwrap(), a);
    assert_eq!(
        reopened.local_chat_page(None, 3).unwrap().rows,
        [b, a.clone()]
    );
    let sent = reopened
        .enqueue_text(SendText {
            conversation: a.id,
            request_key: "opened-local",
            text: "Only a fixture message",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap();
    assert_eq!(reopened.page(a.id, None, 3).unwrap()[0].id, sent);
}

#[test]
fn concurrent_direct_and_group_creations_share_one_monotonic_identity_space() {
    let profile = tempfile::tempdir().unwrap();
    drop(prepare(&profile.path().join("preview")));
    let gate = Barrier::new(4);
    let ids = thread::scope(|scope| {
        let mut tasks = Vec::new();
        for lane in 0..4 {
            let mut store = Store::open(&profile.path().join("preview")).unwrap();
            let gate = &gate;
            tasks.push(scope.spawn(move || {
                gate.wait();
                let mut results = Vec::new();
                for i in 0..8 {
                    let id = if lane % 2 == 0 {
                        create(&mut store, lane * 8 + i + 1, "Same direct label")
                            .unwrap()
                            .id
                    } else {
                        store
                            .create_allocated_fixture_group("Same group label", group_owner())
                            .unwrap()
                            .conversation()
                    };
                    results.push(id);
                }
                results
            }));
        }
        tasks
            .into_iter()
            .flat_map(|task| task.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut observed = ids.clone();
    observed.sort_unstable();
    assert_eq!(observed, (1024..1056).collect::<Vec<_>>());
    let store = Store::open(&profile.path().join("preview")).unwrap();
    assert_eq!(store.local_chat_page(None, 100).unwrap().rows.len(), 16);
    assert_eq!(
        store
            .list_conversations(Filter::Groups, None, 100)
            .unwrap()
            .rows
            .len(),
        16
    );
}

#[test]
fn same_attempt_across_two_connections_commits_at_most_once() {
    let profile = tempfile::tempdir().unwrap();
    drop(prepare(&profile.path().join("preview")));
    let gate = Barrier::new(2);
    let store_a = Store::open(&profile.path().join("preview")).unwrap();
    let store_b = Store::open(&profile.path().join("preview")).unwrap();
    let both = thread::scope(|scope| {
        let submit = |mut store: Store| {
            gate.wait();
            create(&mut store, 41, "One explicit attempt").unwrap()
        };
        let first = scope.spawn(move || submit(store_a));
        let second = scope.spawn(move || submit(store_b));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(both[0], both[1]);
    let store = Store::open(&profile.path().join("preview")).unwrap();
    assert_eq!(
        store.local_chat_page(None, 100).unwrap().rows,
        [both[0].clone()]
    );
}

#[test]
fn bounded_pages_keep_the_original_boundary_and_reject_foreign_cursors() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let mut a = prepare(&first.path().join("preview"));
    let mut b = prepare(&second.path().join("preview"));
    for key in 1..=4 {
        create(&mut a, key, "Direct").unwrap();
    }
    assert_eq!(create(&mut b, 1, "Different profile").unwrap().id, 1024);
    let top = a.local_chat_page(None, 2).unwrap();
    assert_eq!(
        top.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [1027, 1026]
    );
    let cursor = top.next.unwrap();
    assert!(matches!(
        b.local_chat_page(Some(cursor), 1),
        Err(Error::Invalid("local chat cursor scope"))
    ));
    create(&mut a, 5, "Appended later").unwrap();
    let oldest = a.local_chat_page(Some(cursor), 2).unwrap();
    assert_eq!(
        oldest.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [1025, 1024]
    );
    assert!(oldest.next.is_none());
    assert!(matches!(
        b.local_chat_page(None, 101),
        Err(Error::Invalid("local chat page limit"))
    ));
    assert!(matches!(
        b.local_chat_page(None, 0),
        Err(Error::Invalid("local chat page limit"))
    ));
}

#[test]
fn invalid_and_failed_storage_leave_no_ghost_chat_and_identity_exhaustion_fails_closed() {
    let profile = tempfile::tempdir().unwrap();
    let mut store = prepare(&profile.path().join("preview"));
    for bad in [
        " ",
        "a\nb",
        "a\0b",
        "a\u{2028}b",
        "a\u{2029}b",
        &"é".repeat(81),
    ] {
        assert!(matches!(
            create(&mut store, 1, bad),
            Err(Error::Invalid("local chat label"))
        ));
    }
    assert!(matches!(
        create(&mut store, 0, "empty key"),
        Err(Error::Invalid("local chat request identity"))
    ));
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER reject_creation BEFORE INSERT ON local_chat_creations
         BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;",
        )
        .unwrap();
    assert!(matches!(
        create(&mut store, 1, "Must roll back"),
        Err(Error::Sql(_))
    ));
    assert!(
        store
            .list_conversations(Filter::Inbox, None, 20)
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(store.local_chat_page(None, 1).unwrap().rows.is_empty());
    store
        .conn
        .execute_batch("DROP TRIGGER reject_creation;")
        .unwrap();
    let new = create(&mut store, 1, &"é".repeat(80)).unwrap();
    assert_eq!(new.id, 1024);
    store
        .put_conversation(i64::MAX, "Last reserved identity")
        .unwrap();
    assert!(matches!(
        create(&mut store, 2, "Can not wrap"),
        Err(Error::Invalid("local conversation identity space"))
    ));
    assert_eq!(store.local_chat_page(None, 5).unwrap().rows.len(), 1);
}

#[test]
fn malformed_namespace_record_fails_closed_and_debug_omits_user_text() {
    let profile = tempfile::tempdir().unwrap();
    let mut store = prepare(&profile.path().join("preview"));
    let new = create(&mut store, 1, "Private fixture label").unwrap();
    assert!(!format!("{new:?}").contains(&new.label));
    store
        .conn
        .execute(
            "UPDATE conversations SET label = ?1 WHERE id = ?2",
            params!["a\nb", new.id],
        )
        .unwrap();
    assert!(matches!(
        store.local_chat(new.id),
        Err(Error::Invalid("stored local chat label"))
    ));
    assert!(matches!(
        create(&mut store, 1, "New attempt"),
        Err(Error::Invalid("stored local chat label"))
    ));
    assert!(matches!(
        store.local_chat_page(None, 1),
        Err(Error::Invalid("stored local chat label"))
    ));
}

fn native_v12(path: &Path) -> Store {
    // Build real predecessor bytes from its released migrations, not by
    // labelling already-migrated v13 data as old.
    let file = crate::private_profile(path).unwrap();
    let conn = rusqlite::Connection::open(file).unwrap();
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
    ] {
        conn.execute_batch(migration).unwrap();
    }
    conn.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 12).unwrap();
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
fn v12_upgrade_preserves_reading_tokens_preferences_groups_poll_fts_and_quoted_draft() {
    use crate::{
        Delivery, InboundReceipt, InboundText, SearchText,
        desktop_preferences::{
            DesktopPreferenceChange, DesktopPreferenceOutcome, DesktopTheme, SidebarWidth,
        },
        forward_text::fixtures as pre_forward,
        group_polls::{FixturePollMode, NewFixturePoll},
        inbox_state::Preferences,
        reading_positions::{ReadingOffset, ReadingOutcome, ReadingPosition},
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let mut old = native_v12(&path);
    old.put_conversation(1, "Existing direct").unwrap();
    let group = old
        .create_allocated_fixture_group("Existing group", group_owner())
        .unwrap()
        .conversation();
    let roster = old.fixture_group(group, group_owner()).unwrap();
    let poll = old
        .create_fixture_poll(
            group_owner(),
            NewFixturePoll {
                conversation: group,
                question: "Existing decision",
                options: &["Stay", "Go"],
                mode: FixturePollMode::Single,
                now_ms: 4,
                cutoff_ms: 400,
            },
        )
        .unwrap();
    let poll_page = old
        .fixture_poll_page(group, group_owner(), 22, None, 10)
        .unwrap();
    let pending = SendText {
        conversation: 1,
        request_key: "pre-v13-message",
        text: "Harbour beacon remains searchable",
        reply_to: None,
        now_ms: 12,
    };
    let message = pre_forward::seed_outgoing(&mut old, pending);
    let InboundReceipt::Applied(incoming) = old
        .ingest_text(InboundText {
            stream_key: "local-upgrade",
            event_key: "pre-v13-received",
            sequence: 1,
            conversation: 1,
            text: "Beacon received safely",
            reply_to: Some(message),
            created_ms: 18,
        })
        .unwrap()
    else {
        panic!("expected fixture input")
    };
    let search = SearchText {
        query: "beacon",
        conversation: Some(1),
        before: None,
        limit: 10,
    };
    let before = pre_forward::search(&old, search);
    assert_eq!(
        before.rows.iter().map(|m| m.id).collect::<Vec<_>>(),
        [incoming, message]
    );
    let anchor = ReadingPosition::Anchor {
        message,
        offset: ReadingOffset::new(-231).unwrap(),
    };
    let ReadingOutcome::Applied(reading) = old
        .save_reading_position(old.reading_position(1).unwrap().version, anchor)
        .unwrap()
    else {
        panic!("expected predecessor anchor")
    };
    let DesktopPreferenceOutcome::Applied(desktop) = old
        .update_desktop_preferences(
            old.desktop_preferences().unwrap().version,
            DesktopPreferenceChange {
                theme: Some(DesktopTheme::Dark),
                sidebar_width: Some(SidebarWidth::new(426).unwrap()),
            },
        )
        .unwrap()
    else {
        panic!("expected predecessor preferences");
    };
    // This deliberately pre-v15 fixture does not have the favourite column.
    old.conn
        .execute(
            "INSERT INTO conversation_preferences(conversation_id,revision,pinned)
             VALUES(?1,1,1)",
            [1],
        )
        .unwrap();
    let pin = Preferences {
        revision: 1,
        pinned: true,
        ..Preferences::default()
    };
    let draft = old
        .save_draft(
            old.draft(1).unwrap().version,
            "Unsent old text",
            Some(incoming),
        )
        .unwrap();
    assert_eq!(schema_version(&old.conn), 12);
    assert!(old.local_chat_page(None, 10).is_err());
    let scope = old.profile;
    drop(old);

    let mut upgraded = Store::open(&path).unwrap();
    assert_eq!(schema_version(&upgraded.conn), crate::SCHEMA);
    assert_eq!(upgraded.profile, scope);
    assert!(upgraded.local_chat_page(None, 10).unwrap().rows.is_empty());
    assert_eq!(upgraded.reading_position(1).unwrap(), reading);
    assert_eq!(upgraded.desktop_preferences().unwrap(), desktop);
    assert_eq!(upgraded.conversation_preferences(1).unwrap(), pin);
    assert_eq!(upgraded.draft(1).unwrap(), draft);
    assert_eq!(
        upgraded.fixture_group(group, group_owner()).unwrap(),
        roster
    );
    assert_eq!(
        upgraded
            .fixture_poll_page(group, group_owner(), 22, None, 10)
            .unwrap(),
        poll_page
    );
    assert_eq!(
        upgraded
            .fixture_poll(poll, group_owner(), 22)
            .unwrap()
            .question,
        "Existing decision"
    );
    assert_eq!(upgraded.search_messages(search).unwrap(), before);
    assert_eq!(upgraded.enqueue_text(pending).unwrap(), message);
    assert_eq!(
        upgraded.page(1, None, 10).unwrap()[1].delivery,
        Delivery::Queued
    );
    let new = create(&mut upgraded, 32, "First newly allocated direct").unwrap();
    assert_eq!(new.id, group + 1);
    let ReadingOutcome::Applied(latest) = upgraded
        .save_reading_position(reading.version, ReadingPosition::Latest)
        .unwrap()
    else {
        panic!("the predecessor's token must work after upgrade")
    };
    assert_eq!(latest.version.revision(), reading.version.revision() + 1);
    assert_eq!(
        upgraded
            .update_desktop_preferences(desktop.version, DesktopPreferenceChange::default())
            .unwrap(),
        DesktopPreferenceOutcome::Applied(desktop)
    );
    drop(upgraded);

    let reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.local_chat(new.id).unwrap(), Some(new));
    assert_eq!(reopened.reading_position(1).unwrap(), latest);
}

#[test]
fn v13_conflict_keeps_v12_marker_and_existing_storage_byte_identical() {
    use crate::{
        desktop_preferences::{DesktopPreferenceChange, DesktopPreferenceOutcome, DesktopTheme},
        reading_positions::{ReadingOffset, ReadingOutcome, ReadingPosition},
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let mut old = native_v12(&path);
    old.put_conversation(1, "Existing v12 direct").unwrap();
    let sent = crate::forward_text::fixtures::seed_outgoing(
        &mut old,
        SendText {
            conversation: 1,
            request_key: "v12-canary",
            text: "Only isolated fixtures",
            reply_to: None,
            now_ms: 2,
        },
    );
    let ReadingOutcome::Applied(saved) = old
        .save_reading_position(
            old.reading_position(1).unwrap().version,
            ReadingPosition::Anchor {
                message: sent,
                offset: ReadingOffset::new(-5).unwrap(),
            },
        )
        .unwrap()
    else {
        panic!("expected initial anchor")
    };
    let DesktopPreferenceOutcome::Applied(desktop) = old
        .update_desktop_preferences(
            old.desktop_preferences().unwrap().version,
            DesktopPreferenceChange {
                theme: Some(DesktopTheme::Dark),
                sidebar_width: None,
            },
        )
        .unwrap()
    else {
        panic!("expected initial theme")
    };
    old.conn
        .execute_batch(
            "CREATE TABLE local_chat_creations(sentinel INTEGER);
         INSERT INTO local_chat_creations VALUES(1301);",
        )
        .unwrap();
    drop(old);
    let sibling = path.join(crate::NAME);
    let bytes = std::fs::read(&sibling).unwrap();
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    assert_eq!(std::fs::read(&sibling).unwrap(), bytes);
    let conn = rusqlite::Connection::open(sibling).unwrap();
    assert_eq!(schema_version(&conn), 12);
    assert_eq!(
        conn.query_row("SELECT sentinel FROM local_chat_creations", [], |row| row
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        1301
    );
    let old: (i64, i64, i16) = conn.query_row(
        "SELECT revision,anchor_message_id,offset_points FROM conversation_reading_positions WHERE conversation_id=1", [],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))
    ).unwrap();
    assert_eq!(old, (saved.version.revision(), sent, -5));
    let desktop_revision: i64 = conn
        .query_row("SELECT revision FROM desktop_preferences", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(desktop_revision, desktop.version.revision());
}
