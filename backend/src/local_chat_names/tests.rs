use super::{LocalChatName, LocalChatRenameOutcome as Outcome, RenameLocalChat};
use crate::{
    Error, Store, application::LocalApplication, groups::FixtureActorId, inbox_state::Filter,
    local_chats::CreateLocalChat,
};
use std::{cmp::Ordering, sync::Barrier, thread};

fn name(store: &Store, chat: i64) -> LocalChatName {
    store.local_chat_name(chat).unwrap().unwrap()
}

fn fixture() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("local")).unwrap();
    (root, store)
}

fn origin(key: u8, label: &str) -> CreateLocalChat<'_> {
    CreateLocalChat {
        request_key: [key; 16],
        label,
    }
}

fn rename(store: &mut Store, before: &LocalChatName, label: &str) -> Outcome {
    store
        .rename_local_chat(RenameLocalChat {
            expected: before.version,
            label,
        })
        .unwrap()
}

#[test]
fn creation_identity_replays_original_label_without_overwriting_current_or_reordering() {
    let (root, mut store) = fixture();
    let original = store
        .create_local_chat(origin(1, "  Original label  "))
        .unwrap();
    let duplicate = store
        .create_local_chat(origin(2, "Second local label"))
        .unwrap();
    let before = name(&store, original.id);
    let Outcome::Renamed(changed) = rename(&mut store, &before, " Second local label ") else {
        panic!("typed rename")
    };
    assert_eq!(
        changed.version.compare(before.version),
        Some(Ordering::Greater)
    );
    assert_eq!(
        changed.version.compare(name(&store, duplicate.id).version),
        None
    );
    assert_eq!(changed.chat.id, original.id);
    assert_eq!(changed.chat.label, duplicate.label); // names aren't identities
    assert_eq!(
        store.local_chat(original.id).unwrap(),
        Some(changed.chat.clone())
    );
    assert_eq!(
        store.conversation_summary(original.id).unwrap().label,
        duplicate.label
    );
    let page = store.local_chat_page(None, 1).unwrap();
    assert_eq!(page.rows[0].id, duplicate.id);
    assert_eq!(
        store.local_chat_page(page.next, 1).unwrap().rows[0].id,
        original.id
    );
    let search_order = store
        .list_conversations(Filter::Inbox, None, 10)
        .unwrap()
        .rows;
    assert!(
        search_order
            .iter()
            .any(|row| row.id == original.id && row.label == changed.chat.label)
    );
    assert_eq!(
        rename(&mut store, &changed, "Second local label"),
        Outcome::Unchanged(changed.clone())
    );
    assert_eq!(
        rename(&mut store, &before, "Second local label"),
        Outcome::Stale {
            current: changed.clone()
        }
    );
    drop(store);
    let mut store = Store::open(&root.path().join("local")).unwrap();
    assert_eq!(
        store
            .create_local_chat(origin(1, "Original label"))
            .unwrap(),
        changed.chat
    );
    assert!(matches!(
        store.create_local_chat(origin(1, "Second local label")),
        Err(Error::Conflict)
    ));
    assert_eq!(name(&store, original.id), changed);
    assert!(!format!("{changed:?}").contains("Second local label"));
}

#[test]
fn bounds_provenance_actor_profile_and_nominal_ids_do_not_grant_rename() {
    let (root, mut store) = fixture();
    let local = store
        .create_local_chat(origin(11, "Only this local chat"))
        .unwrap();
    store
        .put_conversation(1, "Fixed sample-like fixture")
        .unwrap();
    store
        .put_conversation(6789, "Tracked independently")
        .unwrap();
    let group = store
        .create_allocated_fixture_group("Local fixture group", FixtureActorId::new(17).unwrap())
        .unwrap();
    for id in [1, 6789, group.conversation(), local.id + 87] {
        assert!(store.local_chat_name(id).unwrap().is_none());
    }
    let token = name(&store, local.id);
    let over = "é".repeat(81);
    for bad in [
        "",
        "   ",
        "line\nchange",
        "nul\0byte",
        "line\u{2028}separator",
        "para\u{2029}separator",
        &over,
    ] {
        assert!(matches!(
            store.rename_local_chat(RenameLocalChat {
                expected: token.version,
                label: bad
            }),
            Err(Error::Invalid(_))
        ));
    }
    let mut other = Store::open(&root.path().join("different")).unwrap();
    let numeric_alias = other
        .create_local_chat(origin(11, "Different profile"))
        .unwrap();
    assert_eq!(numeric_alias.id, local.id);
    assert_eq!(
        token
            .version
            .compare(name(&other, numeric_alias.id).version),
        None
    );
    assert_eq!(
        rename(&mut other, &token, "Other profile edit"),
        Outcome::Unavailable
    );
    assert_eq!(
        name(&other, numeric_alias.id).chat.label,
        "Different profile"
    );
    assert_eq!(name(&store, local.id), token);
}

#[test]
fn competing_same_version_edits_and_late_equal_text_noop_have_one_winner() {
    let (root, mut store) = fixture();
    let id = store
        .create_local_chat(origin(5, "Contest name"))
        .unwrap()
        .id;
    let original = name(&store, id);
    let peer = Store::open(&root.path().join("local")).unwrap();
    let barrier = Barrier::new(2);
    let (left, right) = thread::scope(|scope| {
        let other = &barrier;
        let original_copy = original.clone();
        let handle = scope.spawn(move || {
            let mut peer = peer;
            other.wait();
            rename(&mut peer, &original_copy, "Peer name")
        });
        barrier.wait();
        (
            rename(&mut store, &original, "Primary name"),
            handle.join().unwrap(),
        )
    });
    let winner = match (left, right) {
        (Outcome::Renamed(win), Outcome::Stale { current })
        | (Outcome::Stale { current }, Outcome::Renamed(win)) => {
            assert_eq!(win, current);
            win
        }
        other => panic!("not a single rename: {other:?}"),
    };
    assert_eq!(
        rename(&mut store, &original, &winner.chat.label),
        Outcome::Stale {
            current: winner.clone()
        }
    );
    assert_eq!(
        rename(&mut store, &winner, &winner.chat.label),
        Outcome::Unchanged(winner)
    );
}

#[test]
fn failure_between_label_and_revision_rolls_back_and_raw_origin_cannot_be_replaced() {
    let (_root, mut store) = fixture();
    let id = store
        .create_local_chat(origin(6, "Immutable creation name"))
        .unwrap()
        .id;
    let old = name(&store, id);
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fixture_rename_fault BEFORE UPDATE ON main.local_chat_names
         BEGIN SELECT RAISE(ABORT,'synthetic revision failure'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.rename_local_chat(RenameLocalChat {
            expected: old.version,
            label: "Uncommitted label"
        }),
        Err(Error::Sql(_))
    ));
    assert_eq!(name(&store, id), old);
    assert_eq!(
        store.conversation_summary(id).unwrap().label,
        "Immutable creation name"
    );
    store
        .conn
        .execute_batch("DROP TRIGGER fixture_rename_fault;")
        .unwrap();
    assert!(matches!(
        rename(&mut store, &old, "Visible local label"),
        Outcome::Renamed(_)
    ));
    for forbidden in [
        "UPDATE local_chat_names SET creation_label='bad',name_revision=name_revision+1 WHERE conversation_id=?1",
        "INSERT OR REPLACE INTO local_chat_names(conversation_id,creation_label) VALUES(?1,'bad')",
        "DELETE FROM local_chat_names WHERE conversation_id=?1",
    ] {
        assert!(store.conn.execute(forbidden, [id]).is_err());
    }
    assert_eq!(
        store
            .create_local_chat(origin(6, "Immutable creation name"))
            .unwrap()
            .label,
        "Visible local label"
    );
}

#[test]
fn lost_actor_ack_is_read_back_in_fifo_without_restoring_original_or_retrying() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("actor");
    let app = LocalApplication::start(path.clone()).unwrap();
    let chat = app
        .create_local_chat(origin(7, "Before actor write"))
        .unwrap()
        .wait()
        .unwrap();
    let original = app
        .local_chat_name(chat.id)
        .unwrap()
        .wait()
        .unwrap()
        .unwrap();
    let accepted = app
        .rename_local_chat(RenameLocalChat {
            expected: original.version,
            label: "After actor write",
        })
        .unwrap();
    drop(accepted);
    let latest = app
        .local_chat_name(chat.id)
        .unwrap()
        .wait()
        .unwrap()
        .unwrap();
    assert_eq!(latest.chat.label, "After actor write");
    assert_eq!(
        latest.version.compare(original.version),
        Some(Ordering::Greater)
    );
    assert_eq!(
        app.create_local_chat(origin(7, "Before actor write"))
            .unwrap()
            .wait()
            .unwrap(),
        latest.chat
    );
    app.close().unwrap();
    let store = Store::open(&path).unwrap();
    assert_eq!(name(&store, chat.id), latest);
}

mod predecessor;

#[test]
fn lost_origin_metadata_is_corruption_not_permission_to_reinterpret_visible_label() {
    let (_root, mut store) = fixture();
    let chat = store
        .create_local_chat(origin(58, "Actual creation scope"))
        .unwrap();
    let initial = name(&store, chat.id);
    assert!(matches!(
        rename(&mut store, &initial, "Later visible label"),
        Outcome::Renamed(_)
    ));
    // Explicit fixture corruption after disproving normal typed deletion.
    store
        .conn
        .execute_batch("DROP TRIGGER local_chat_name_origin_no_delete;")
        .unwrap();
    store
        .conn
        .execute(
            "DELETE FROM local_chat_names WHERE conversation_id=?1",
            [chat.id],
        )
        .unwrap();
    assert!(matches!(
        store.local_chat_name(chat.id),
        Err(Error::Invalid("stored local chat name"))
    ));
    assert!(matches!(
        store.create_local_chat(origin(58, "Actual creation scope")),
        Err(Error::Invalid("stored local chat creation name"))
    ));
    assert!(matches!(
        store.create_local_chat(origin(58, "Later visible label")),
        Err(Error::Invalid("stored local chat creation name"))
    ));
    assert_eq!(
        store.conversation_summary(chat.id).unwrap().label,
        "Later visible label"
    );
}

#[test]
fn revision_zero_with_a_different_visible_title_fails_closed_on_read_replay_and_write() {
    let (_root, mut store) = fixture();
    let chat = store
        .create_local_chat(origin(59, "Original title at revision zero"))
        .unwrap();
    let initial = name(&store, chat.id);
    store
        .conn
        .execute(
            "UPDATE conversations SET label='Unexpected title' WHERE id=?1",
            [chat.id],
        )
        .unwrap();
    assert!(matches!(
        store.local_chat_name(chat.id),
        Err(Error::Invalid("stored local chat name"))
    ));
    for title in ["Original title at revision zero", "Unexpected title"] {
        assert!(matches!(
            store.create_local_chat(origin(59, title)),
            Err(Error::Invalid("stored local chat creation name"))
        ));
    }
    assert!(matches!(
        store.rename_local_chat(RenameLocalChat {
            expected: initial.version,
            label: "Proposed repair without authority",
        }),
        Err(Error::Invalid("stored local chat name"))
    ));
    // Raw summary reads the current display label, not an origin attestation.
    assert_eq!(
        store.conversation_summary(chat.id).unwrap().label,
        "Unexpected title"
    );
}

#[test]
fn a_damaged_metadata_table_does_not_coerce_text_or_negative_revisions() {
    let (_root, mut store) = fixture();
    let chat = store
        .create_local_chat(origin(60, "Canonical creation title"))
        .unwrap();
    // The real STRICT table rejects text or negative storage. Substitute a
    // deliberately damaged schema only inside this synthetic fixture.
    store.conn.execute_batch(
        "ALTER TABLE local_chat_names RENAME TO fixture_old_names;
         CREATE TABLE local_chat_names(conversation_id INTEGER PRIMARY KEY, creation_label TEXT, name_revision);
         INSERT INTO local_chat_names SELECT conversation_id,creation_label,'0' FROM fixture_old_names;",
    ).unwrap();
    for bad_revision in [
        rusqlite::types::Value::Text("0".into()),
        rusqlite::types::Value::Integer(-1),
    ] {
        store
            .conn
            .execute(
                "UPDATE local_chat_names SET name_revision=?2 WHERE conversation_id=?1",
                rusqlite::params![chat.id, bad_revision],
            )
            .unwrap();
        assert!(matches!(
            store.local_chat_name(chat.id),
            Err(Error::Invalid("stored local chat name"))
        ));
        assert!(matches!(
            store.create_local_chat(origin(60, "Canonical creation title")),
            Err(Error::Invalid("stored local chat creation name"))
        ));
    }
    assert_eq!(
        store.conversation_summary(chat.id).unwrap().label,
        "Canonical creation title"
    );
}

#[test]
fn typed_lookup_does_not_grant_rename_after_the_creation_key_is_corrupted() {
    let (_root, mut store) = fixture();
    let chat = store
        .create_local_chat(origin(61, "Receipt required"))
        .unwrap();
    let before = name(&store, chat.id);
    store
        .conn
        .execute_batch(
            "PRAGMA ignore_check_constraints=ON;
         UPDATE local_chat_creations SET request_key=zeroblob(16);
         PRAGMA ignore_check_constraints=OFF;",
        )
        .unwrap();
    assert!(matches!(
        store.local_chat_name(chat.id),
        Err(Error::Invalid("stored local chat name"))
    ));
    assert!(matches!(
        store.rename_local_chat(RenameLocalChat {
            expected: before.version,
            label: "Not authorized by this receipt",
        }),
        Err(Error::Invalid("stored local chat name"))
    ));
    assert_eq!(
        store.conversation_summary(chat.id).unwrap().label,
        "Receipt required"
    );
}
