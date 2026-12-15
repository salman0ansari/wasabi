use super::*;
use crate::{
    Delivery, SearchText, SendText,
    forward_text::fixtures as pre_forward,
    group_polls::{FixturePollMode, NewFixturePoll},
    groups::FixtureActorId,
    inbox_state::Preferences,
};
use std::{path::Path, sync::Barrier, thread};

fn change(theme: DesktopTheme, points: u16) -> DesktopPreferenceChange {
    DesktopPreferenceChange {
        theme: Some(theme),
        sidebar_width: Some(SidebarWidth::new(points).unwrap()),
    }
}

#[test]
fn defaults_are_virtual_patches_are_atomic_and_restoring_defaults_keeps_revision() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let mut store = Store::open(&path).unwrap();
    let initial = store.desktop_preferences().unwrap();
    assert_eq!(initial.version.revision(), 0);
    assert_eq!(initial.theme, DesktopTheme::System);
    assert_eq!(initial.sidebar_width.points(), 336);
    let before = store.conn.total_changes();
    assert_eq!(
        store
            .update_desktop_preferences(initial.version, DesktopPreferenceChange::default())
            .unwrap(),
        DesktopPreferenceOutcome::Applied(initial)
    );
    assert_eq!(store.conn.total_changes(), before);
    let DesktopPreferenceOutcome::Applied(first) = store
        .update_desktop_preferences(initial.version, change(DesktopTheme::Dark, 460))
        .unwrap()
    else {
        panic!("expected applied");
    };
    assert_eq!(
        (
            first.theme,
            first.sidebar_width.points(),
            first.version.revision()
        ),
        (DesktopTheme::Dark, 460, 1)
    );
    let DesktopPreferenceOutcome::Applied(second) = store
        .update_desktop_preferences(
            first.version,
            DesktopPreferenceChange {
                theme: Some(DesktopTheme::Light),
                sidebar_width: None,
            },
        )
        .unwrap()
    else {
        panic!("expected applied");
    };
    assert_eq!(
        (
            second.theme,
            second.sidebar_width.points(),
            second.version.revision()
        ),
        (DesktopTheme::Light, 460, 2)
    );
    assert_eq!(
        store
            .update_desktop_preferences(first.version, change(DesktopTheme::System, 270))
            .unwrap(),
        DesktopPreferenceOutcome::Refresh(second)
    );

    let DesktopPreferenceOutcome::Applied(restored) = store
        .update_desktop_preferences(second.version, change(DesktopTheme::System, 336))
        .unwrap()
    else {
        panic!("expected applied");
    };
    assert_eq!(restored.version.revision(), 3);
    assert_eq!(
        (restored.theme, restored.sidebar_width),
        (initial.theme, initial.sidebar_width)
    );
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.desktop_preferences().unwrap(), restored);
    assert_eq!(
        store
            .update_desktop_preferences(initial.version, change(DesktopTheme::Dark, 270))
            .unwrap(),
        DesktopPreferenceOutcome::Refresh(restored)
    );
}

#[test]
fn profile_bound_revision_and_database_bounds_reject_without_modification() {
    let root = tempfile::tempdir().unwrap();
    let one = Store::open(&root.path().join("one")).unwrap();
    let mut two = Store::open(&root.path().join("two")).unwrap();
    let foreign = one.desktop_preferences().unwrap().version;
    let local = two.desktop_preferences().unwrap();
    assert!(matches!(
        two.update_desktop_preferences(foreign, change(DesktopTheme::Dark, 410)),
        Err(Error::Invalid(_))
    ));
    assert_eq!(two.desktop_preferences().unwrap(), local);
    for bad in [0, 269, 461, u16::MAX] {
        assert!(SidebarWidth::new(bad).is_err());
    }
    for bad in [
        "INSERT INTO desktop_preferences VALUES (2,1,0,336)",
        "INSERT INTO desktop_preferences VALUES (1,0,0,336)",
        "INSERT INTO desktop_preferences VALUES (1,1,-1,336)",
        "INSERT INTO desktop_preferences VALUES (1,1,3,336)",
        "INSERT INTO desktop_preferences VALUES (1,1,0,269)",
        "INSERT INTO desktop_preferences VALUES (1,1,0,461)",
        "INSERT INTO desktop_preferences VALUES (1,1,0,330.3)",
    ] {
        assert!(two.conn.execute(bad, []).is_err(), "{bad}");
    }
    assert_eq!(two.desktop_preferences().unwrap(), local);
    assert_eq!(
        (
            SidebarWidth::new(270).unwrap().points(),
            SidebarWidth::new(460).unwrap().points()
        ),
        (270, 460)
    );
}

#[test]
fn two_writers_on_same_revision_have_one_winner_and_authoritative_refresh() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let idle = Store::open(&path).unwrap();
    let initial = idle.desktop_preferences().unwrap();
    let barrier = Barrier::new(2);
    let (a, b) = thread::scope(|scope| {
        let join = |theme, width| {
            let path = &path;
            let barrier = &barrier;
            scope.spawn(move || {
                let mut store = Store::open(path).unwrap();
                barrier.wait();
                store
                    .update_desktop_preferences(initial.version, change(theme, width))
                    .unwrap()
            })
        };
        let a = join(DesktopTheme::Light, 275);
        let b = join(DesktopTheme::Dark, 448);
        (a.join().unwrap(), b.join().unwrap())
    });
    let ((DesktopPreferenceOutcome::Applied(winner), DesktopPreferenceOutcome::Refresh(current))
    | (DesktopPreferenceOutcome::Refresh(current), DesktopPreferenceOutcome::Applied(winner))) =
        (a, b)
    else {
        panic!("one winner only");
    };
    assert_eq!(winner, current);
    assert_eq!(winner.version.revision(), 1);
    assert_eq!(idle.desktop_preferences().unwrap(), winner);
    assert!(matches!(
        (winner.theme, winner.sidebar_width.points()),
        (DesktopTheme::Light, 275) | (DesktopTheme::Dark, 448)
    ));
}

#[test]
fn revision_overflow_keeps_both_fields_untouched() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("profile")).unwrap();
    store
        .conn
        .execute(
            "INSERT INTO desktop_preferences VALUES (1,?1,1,278)",
            [i64::MAX],
        )
        .unwrap();
    let before = store.desktop_preferences().unwrap();
    assert!(matches!(
        store.update_desktop_preferences(before.version, change(DesktopTheme::Dark, 456)),
        Err(Error::Invalid("desktop preference revision"))
    ));
    assert_eq!(store.desktop_preferences().unwrap(), before);
}

fn v10(path: &Path) -> Store {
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
    ] {
        conn.execute_batch(migration).unwrap();
    }
    conn.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 10).unwrap();
    let profile = conn
        .query_row(
            "SELECT token_scope FROM profile WHERE singleton=1",
            [],
            |r| r.get(0),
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
fn v10_upgrade_preserves_scope_drafts_search_outbox_pins_and_poll_index() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let mut store = v10(&path);
    store.put_conversation(1, "Direct fixture").unwrap();
    let request = SendText {
        conversation: 1,
        request_key: "v10-message",
        text: "indexed v10 message",
        reply_to: None,
        now_ms: 10,
    };
    let message = pre_forward::seed_outgoing(&mut store, request);
    let draft = store
        .save_draft(
            store.draft(1).unwrap().version,
            "unsent draft",
            Some(message),
        )
        .unwrap();
    // This deliberately pre-v15 fixture does not have the favourite column.
    store
        .conn
        .execute(
            "INSERT INTO conversation_preferences(conversation_id,revision,pinned)
             VALUES(?1,1,1)",
            [1],
        )
        .unwrap();
    let pinned = Preferences {
        revision: 1,
        pinned: true,
        ..Preferences::default()
    };
    let actor = FixtureActorId::new(1).unwrap();
    store.create_fixture_group(2, "Some group", actor).unwrap();
    let poll = store
        .create_fixture_poll(
            actor,
            NewFixturePoll {
                conversation: 2,
                question: "A preserved poll",
                options: &["first", "second"],
                mode: FixturePollMode::Single,
                now_ms: 12,
                cutoff_ms: 110,
            },
        )
        .unwrap();
    let previous = store.fixture_poll_page(2, actor, 15, None, 8).unwrap();
    let search = SearchText {
        query: "indexed",
        conversation: Some(1),
        before: None,
        limit: 8,
    };
    assert_eq!(pre_forward::search(&store, search).rows[0].id, message);
    assert_eq!(previous.rows.len(), 1);
    assert_eq!(previous.rows[0].scope, poll);
    assert!(store.desktop_preferences().is_err()); // v11 table has not yet been created
    let profile = store.profile;
    drop(store);

    let mut store = Store::open(&path).unwrap();
    assert_eq!(
        store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        crate::SCHEMA
    );
    assert_eq!(store.profile, profile);
    assert_eq!(store.draft(1).unwrap(), draft);
    assert_eq!(store.search_messages(search).unwrap().rows[0].id, message);
    assert_eq!(
        store.page(1, None, 8).unwrap()[0].delivery,
        Delivery::Queued
    );
    assert_eq!(store.enqueue_text(request).unwrap(), message);
    assert_eq!(store.conversation_preferences(1).unwrap(), pinned);
    assert_eq!(
        store.fixture_poll_page(2, actor, 15, None, 8).unwrap(),
        previous
    );
    let initial = store.desktop_preferences().unwrap();
    assert_eq!(initial.version.revision(), 0);
    assert!(matches!(
        store.update_desktop_preferences(initial.version, change(DesktopTheme::Light, 403)),
        Ok(DesktopPreferenceOutcome::Applied(_))
    ));
    assert_eq!(store.draft(1).unwrap(), draft);
    assert_eq!(
        store.fixture_poll_page(2, actor, 15, None, 8).unwrap(),
        previous
    );
}

#[test]
fn v11_migration_collision_keeps_v10_schema_and_content() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let mut store = v10(&path);
    store.put_conversation(1, "Preserve fixture").unwrap();
    store.conn.execute_batch("CREATE TABLE desktop_preferences(sentinel INTEGER); INSERT INTO desktop_preferences VALUES(119);").unwrap();
    drop(store);
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    let db = Connection::open(path.join(crate::NAME)).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        10
    );
    assert_eq!(
        db.query_row("SELECT sentinel FROM desktop_preferences", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        119
    );
    assert_eq!(
        db.query_row("SELECT label FROM conversations WHERE id=1", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap(),
        "Preserve fixture"
    );
}
