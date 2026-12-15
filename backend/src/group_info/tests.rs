use super::*;
use crate::{
    group_polls::{
        FixtureOptionId, FixturePollError, FixturePollMode, FixturePollScope, FixtureVoteOutcome,
        NewFixturePoll,
    },
    groups::FixtureGroupChange,
};

mod migration;

const KEEP: GroupInfoPatch<'static> = GroupInfoPatch {
    title: GroupTitle::Keep,
    description: GroupDescription::Keep,
};

fn slot(value: u32) -> FixtureActorId {
    FixtureActorId::new(value).unwrap()
}

fn info(store: &Store, chat: ConversationId, viewer: FixtureActorId) -> GroupInfo {
    store.fixture_group_info(chat, viewer).unwrap()
}

fn change(
    store: &mut Store,
    chat: ConversationId,
    owner: FixtureActorId,
    change: FixtureGroupChange,
) {
    let previous = store.fixture_group(chat, owner).unwrap().revision;
    store.change_fixture_group(owner, previous, change).unwrap();
}

fn role(
    store: &mut Store,
    chat: ConversationId,
    owner: FixtureActorId,
    member: FixtureActorId,
    role: FixtureRole,
) {
    change(
        store,
        chat,
        owner,
        FixtureGroupChange::SetRole { member, role },
    );
}

fn applied(result: Result<SetGroupInfoOutcome>) -> GroupInfo {
    let SetGroupInfoOutcome::Applied(info) = result.unwrap() else {
        panic!("group info was not saved");
    };
    info
}

fn rename(title: &str) -> GroupInfoPatch<'_> {
    GroupInfoPatch {
        title: GroupTitle::Set(title),
        ..KEEP
    }
}

fn poll(store: &mut Store, chat: ConversationId, owner: FixtureActorId) -> FixturePollScope {
    store
        .create_fixture_poll(
            owner,
            NewFixturePoll {
                conversation: chat,
                question: "Synthetic option?",
                options: &["First", "Second"],
                mode: FixturePollMode::Single,
                now_ms: 10,
                cutoff_ms: 80,
            },
        )
        .unwrap()
}

#[test]
fn member_read_admin_edit_and_exact_versions_preserve_roster_and_title_aba() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("role")).unwrap();
    let (owner, admin, member, stranger) = (slot(1), slot(2), slot(3), slot(4));
    let chat = 55;
    store.create_fixture_group(chat, "First", owner).unwrap();
    change(&mut store, chat, owner, FixtureGroupChange::Add(admin));
    role(&mut store, chat, owner, admin, FixtureRole::Admin);
    change(&mut store, chat, owner, FixtureGroupChange::Add(member));
    let roster = store.fixture_group(chat, owner).unwrap().revision;

    let editor = info(&store, chat, admin);
    assert_eq!(editor.role, FixtureRole::Admin);
    assert_eq!(editor.title, "First");
    assert_eq!(editor.description, None);
    let old = editor.edit.unwrap();
    assert_eq!(
        store.set_fixture_group_info(admin, old, KEEP).unwrap(),
        SetGroupInfoOutcome::Unchanged(editor)
    );
    let first = applied(store.set_fixture_group_info(
        admin,
        old,
        GroupInfoPatch {
            title: GroupTitle::Set(" Second "),
            description: GroupDescription::Set(" Private fixture description "),
        },
    ));
    assert_eq!(first.title, "Second");
    assert_eq!(
        first.description.as_deref(),
        Some("Private fixture description")
    );
    assert_eq!(old.compare(first.edit.unwrap()), Some(Ordering::Less));
    assert_eq!(store.conversation_summary(chat).unwrap().label, "Second");
    let observed = info(&store, chat, member);
    assert_eq!(observed.title, first.title);
    assert_eq!(observed.description, first.description);
    assert_eq!(observed.role, FixtureRole::Member);
    assert!(observed.edit.is_none());
    assert_eq!(observed.stamp.compare(first.stamp), None);
    assert!(!format!("{first:?} {first:#?}").contains("Private fixture description"));
    assert!(!format!("{observed:?}").contains("Second"));
    assert!(matches!(
        store.fixture_group_info(chat, stranger),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        store.set_fixture_group_info(member, old, KEEP),
        Err(Error::MissingReference)
    ));
    let second = applied(store.set_fixture_group_info(
        admin,
        first.edit.unwrap(),
        GroupInfoPatch {
            title: GroupTitle::Set("First"),
            description: GroupDescription::Clear,
        },
    ));
    assert_eq!(old.compare(second.edit.unwrap()), Some(Ordering::Less));
    assert_eq!(second.title, "First");
    assert_eq!(second.description, None);
    assert_eq!(
        store.set_fixture_group_info(admin, old, KEEP).unwrap(),
        SetGroupInfoOutcome::Stale
    );
    assert_eq!(store.fixture_group(chat, owner).unwrap().revision, roster);
}

#[test]
fn revocation_and_regrant_cannot_use_old_admin_capability_even_for_noop() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("regrant")).unwrap();
    let (owner, admin) = (slot(1), slot(2));
    let chat = 55;
    store.create_fixture_group(chat, "Group", owner).unwrap();
    change(&mut store, chat, owner, FixtureGroupChange::Add(admin));
    role(&mut store, chat, owner, admin, FixtureRole::Admin);
    let token = info(&store, chat, admin).edit.unwrap();
    role(&mut store, chat, owner, admin, FixtureRole::Member);
    assert!(info(&store, chat, admin).edit.is_none());
    assert!(matches!(
        store.set_fixture_group_info(admin, token, KEEP),
        Err(Error::MissingReference)
    ));
    change(&mut store, chat, owner, FixtureGroupChange::Remove(admin));
    assert!(matches!(
        store.set_fixture_group_info(admin, token, KEEP),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        store.fixture_group_info(chat, admin),
        Err(Error::MissingReference)
    ));
    change(&mut store, chat, owner, FixtureGroupChange::Add(admin));
    role(&mut store, chat, owner, admin, FixtureRole::Admin);
    assert_eq!(
        store.set_fixture_group_info(admin, token, KEEP).unwrap(),
        SetGroupInfoOutcome::Stale
    );
    assert_eq!(
        info(&store, chat, admin).edit.unwrap().0.info_revision,
        token.0.info_revision
    );
    // An invalid payload in storage would fail a field read. The old
    // authorization epoch still gives Stale with no field access.
    store
        .conn
        .execute(
            "UPDATE fixture_group_info SET description=char(10), revision=revision+1
             WHERE conversation_id=?1",
            [chat],
        )
        .unwrap();
    assert!(matches!(
        store.fixture_group_info(chat, admin),
        Err(Error::Invalid("stored fixture group info fields"))
    ));
    assert_eq!(
        store.set_fixture_group_info(admin, token, KEEP).unwrap(),
        SetGroupInfoOutcome::Stale
    );
}

#[test]
fn foreign_profile_and_same_id_new_group_cannot_expose_replacement_fields() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("old")).unwrap();
    let mut foreign = Store::open(&temp.path().join("foreign")).unwrap();
    let owner = slot(1);
    let chat = 55;
    store.create_fixture_group(chat, "Old", owner).unwrap();
    foreign
        .create_fixture_group(chat, "Foreign", owner)
        .unwrap();
    let old = info(&store, chat, owner);
    let current = info(&foreign, chat, owner);
    assert_eq!(old.stamp.compare(current.stamp), None);
    assert!(matches!(
        foreign.set_fixture_group_info(owner, old.edit.unwrap(), rename("Denied")),
        Err(Error::MissingReference)
    ));
    assert_eq!(info(&foreign, chat, owner), current);

    // No current roster API deletes the last owner/group. Deliberately
    // replace this synthetic fixture to exercise same-ID incarnation fencing.
    store
        .conn
        .execute_batch(
            "DROP TRIGGER fixture_group_require_owner_on_remove;
             DELETE FROM fixture_group_members;
             DELETE FROM fixture_groups;
             DELETE FROM conversations;",
        )
        .unwrap();
    store
        .create_fixture_group(chat, "Replacement", owner)
        .unwrap();
    let replacement = info(&store, chat, owner);
    assert_eq!(old.stamp.compare(replacement.stamp), None);
    // This passes the old SQL length CHECK, but fails the typed label
    // invariant. The stale incarnation must be denied before reading it.
    store
        .conn
        .execute("UPDATE conversations SET label='   ' WHERE id=?1", [chat])
        .unwrap();
    assert!(matches!(
        store.fixture_group_info(chat, owner),
        Err(Error::Invalid("stored fixture group info fields"))
    ));
    assert!(matches!(
        store.set_fixture_group_info(owner, old.edit.unwrap(), KEEP),
        Err(Error::MissingReference)
    ));
    store
        .conn
        .execute_batch(
            "DROP TRIGGER fixture_group_info_no_detach;
         DELETE FROM fixture_group_info;",
        )
        .unwrap();
    assert!(matches!(
        store.fixture_group_info(chat, owner),
        Err(Error::Invalid("stored fixture group info"))
    ));
    assert!(matches!(
        store.set_fixture_group_info(owner, old.edit.unwrap(), KEEP),
        Err(Error::MissingReference)
    ));
}

#[test]
fn absent_or_corrupt_owner_and_cross_kind_shapes_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("shape")).unwrap();
    let owner = slot(1);
    store.put_conversation(7_007, "Non-group high ID").unwrap();
    for chat in [7_007, 8_008] {
        assert!(matches!(
            store.fixture_group_info(chat, owner),
            Err(Error::MissingReference)
        ));
    }
    let group = 55;
    store
        .create_fixture_group(group, "Real fixture", owner)
        .unwrap();
    let old = info(&store, group, owner);
    store
        .conn
        .execute(
            "INSERT INTO local_chat_creations VALUES(randomblob(16),?1)",
            [group],
        )
        .unwrap();
    assert!(matches!(
        store.set_fixture_group_info(owner, old.edit.unwrap(), rename("Not allowed")),
        Err(Error::Invalid("stored fixture group info"))
    ));
    store
        .conn
        .execute("DELETE FROM local_chat_creations", [])
        .unwrap();
    store
        .conn
        .execute_batch(
            "DROP TRIGGER fixture_group_require_owner_on_role_change;
         UPDATE fixture_group_members SET role=1;",
        )
        .unwrap();
    assert!(matches!(
        store.fixture_group_info(group, owner),
        Err(Error::Invalid("stored fixture group info"))
    ));
    store
        .conn
        .execute("UPDATE fixture_group_members SET role=2", [])
        .unwrap();
    store
        .conn
        .execute(
            "WITH RECURSIVE actors(n) AS (
             SELECT 2 UNION ALL SELECT n+1 FROM actors WHERE n<=?2
         ) INSERT INTO fixture_group_members SELECT ?1,n,0 FROM actors",
            params![group, MAX_FIXTURE_MEMBERS as i64],
        )
        .unwrap();
    assert!(matches!(
        store.fixture_group_info(group, owner),
        Err(Error::Invalid("stored fixture group info"))
    ));
    store
        .conn
        .execute("DELETE FROM fixture_group_members WHERE actor<>1", [])
        .unwrap();
    assert!(
        store
            .conn
            .execute("DELETE FROM fixture_group_info", [])
            .is_err()
    );
    assert!(
        store
            .conn
            .execute(
                "INSERT OR REPLACE INTO fixture_group_info(conversation_id,incarnation)
         VALUES(?1,randomblob(16))",
                [group],
            )
            .is_err()
    );
    store
        .conn
        .execute_batch(
            "DROP TRIGGER fixture_group_info_no_detach;
         DELETE FROM fixture_group_info;",
        )
        .unwrap();
    assert!(matches!(
        store.fixture_group_info(group, owner),
        Err(Error::Invalid("stored fixture group info"))
    ));
    assert_eq!(store.conversation_summary(group).unwrap().label, old.title);
}

#[test]
fn exact_raw_utf8_bounds_and_clear_keep_legacy_title_and_rollback_other_half() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("bounds")).unwrap();
    let owner = slot(1);
    let chat = 55;
    let historical = "  Historical\n title  ";
    store.create_fixture_group(chat, historical, owner).unwrap();
    let old = info(&store, chat, owner);
    assert_eq!(old.title, historical);
    let token = old.edit.unwrap();
    let max_title = "é".repeat(MAX_GROUP_TITLE_BYTES / 2);
    let max_description = "é".repeat(MAX_GROUP_DESCRIPTION_BYTES / 2);
    for text in [
        format!("{max_title} "),
        "    ".to_owned(),
        "Control\n title".to_owned(),
        "Title\u{2028}separator".to_owned(),
    ] {
        assert!(matches!(
            store.set_fixture_group_info(owner, token, rename(&text)),
            Err(Error::Invalid("fixture group title"))
        ));
    }
    let oversized = format!(" {max_description}");
    for text in [oversized.as_str(), " \t", "Line\u{2029}separator"] {
        assert!(matches!(
            store.set_fixture_group_info(
                owner,
                token,
                GroupInfoPatch {
                    title: GroupTitle::Keep,
                    description: GroupDescription::Set(text),
                },
            ),
            Err(Error::Invalid("fixture group description"))
        ));
    }
    let updated = applied(store.set_fixture_group_info(
        owner,
        token,
        GroupInfoPatch {
            title: GroupTitle::Keep,
            description: GroupDescription::Set(&max_description),
        },
    ));
    assert_eq!(updated.title, historical);
    assert_eq!(
        updated.description.as_deref(),
        Some(max_description.as_str())
    );

    store
        .conn
        .execute_batch(
            "CREATE TRIGGER reject_test_info BEFORE UPDATE ON fixture_group_info
         BEGIN SELECT RAISE(ABORT,'test only, refuse second half'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.set_fixture_group_info(owner, updated.edit.unwrap(), rename(&max_title)),
        Err(Error::Sql(_))
    ));
    assert_eq!(info(&store, chat, owner), updated);
    store
        .conn
        .execute_batch("DROP TRIGGER reject_test_info")
        .unwrap();
    let completed = applied(store.set_fixture_group_info(
        owner,
        updated.edit.unwrap(),
        GroupInfoPatch {
            title: GroupTitle::Set(&max_title),
            description: GroupDescription::Clear,
        },
    ));
    assert_eq!(completed.title, max_title);
    assert!(completed.description.is_none());
}

#[test]
fn concurrent_admin_edit_and_owner_removal_serialize_on_current_role() {
    use std::sync::Barrier;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("permission-race");
    let mut store = Store::open(&path).unwrap();
    let (owner, admin) = (slot(1), slot(2));
    let chat = 55;
    store.create_fixture_group(chat, "Initial", owner).unwrap();
    change(&mut store, chat, owner, FixtureGroupChange::Add(admin));
    role(&mut store, chat, owner, admin, FixtureRole::Admin);
    let token = info(&store, chat, admin).edit.unwrap();
    // Both handles are open before the actual competing IMMEDIATE writes.
    let mut editor = Store::open(&path).unwrap();
    let barrier = Barrier::new(2);
    let outcome = std::thread::scope(|scope| {
        let edit = scope.spawn(|| {
            barrier.wait();
            editor.set_fixture_group_info(admin, token, rename("Committed while enrolled"))
        });
        barrier.wait();
        change(&mut store, chat, owner, FixtureGroupChange::Remove(admin));
        edit.join().unwrap()
    });
    let current = info(&store, chat, owner);
    match outcome {
        Ok(SetGroupInfoOutcome::Applied(saved)) => {
            assert_eq!(saved.title, "Committed while enrolled");
            assert_eq!(current.title, saved.title);
        }
        Err(Error::MissingReference) => assert_eq!(current.title, "Initial"),
        _ => panic!("edit must commit while authorized or be denied after removal"),
    }
    assert!(matches!(
        editor.fixture_group_info(chat, admin),
        Err(Error::MissingReference)
    ));
}

#[test]
fn title_change_keeps_preexisting_ballot_usable_but_real_roster_edit_revokes_it() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("ballot")).unwrap();
    let (owner, member) = (slot(1), slot(2));
    let chat = 55;
    store.create_fixture_group(chat, "Initial", owner).unwrap();
    change(&mut store, chat, owner, FixtureGroupChange::Add(member));
    let roster = store.fixture_group(chat, owner).unwrap().revision;
    let poll = poll(&mut store, chat, owner);
    let ballot = store.fixture_poll(poll, member, 11).unwrap();
    let current = info(&store, chat, owner).edit.unwrap();
    applied(store.set_fixture_group_info(owner, current, rename("Details changed")));
    assert_eq!(store.fixture_group(chat, owner).unwrap().revision, roster);
    assert_eq!(store.fixture_poll(poll, member, 11).unwrap(), ballot);
    let first = FixtureOptionId::new(1).unwrap();
    let second = FixtureOptionId::new(2).unwrap();
    let FixtureVoteOutcome::Replaced(now) = store
        .cast_fixture_poll_vote(member, ballot.revision, &[first], 12)
        .unwrap()
    else {
        panic!("group info changed existing ballot eligibility");
    };
    change(&mut store, chat, owner, FixtureGroupChange::Add(slot(3)));
    assert_eq!(
        store.cast_fixture_poll_vote(member, now, &[second], 13),
        Err(FixturePollError::StaleBallot)
    );
    let voted = store.fixture_poll(poll, member, 13).unwrap();
    assert_eq!(voted.voters, 1);
    assert_eq!(voted.own_selection, [first]);
    assert_eq!(voted.options[0].votes, 1);
    assert_eq!(voted.options[1].votes, 0);
}
