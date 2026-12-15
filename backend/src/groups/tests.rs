use super::*;
use crate::conversation_identity::FIRST_ALLOCATED_CONVERSATION;
use crate::{Outcome, SendText};

const GROUP: ConversationId = 7;

fn id(value: u32) -> FixtureActorId {
    FixtureActorId::new(value).unwrap()
}

fn open(root: &tempfile::TempDir) -> Store {
    Store::open(&root.path().join("profile")).unwrap()
}

fn create(store: &mut Store) -> FixtureGroupRevision {
    store
        .create_fixture_group(GROUP, "Synthetic group", id(1))
        .unwrap()
}

fn change(
    store: &mut Store,
    actor: FixtureActorId,
    revision: FixtureGroupRevision,
    operation: FixtureGroupChange,
) -> FixtureGroupRevision {
    let FixtureGroupUpdate::Applied(next) = store
        .change_fixture_group(actor, revision, operation)
        .unwrap()
    else {
        panic!("fixture should apply a change");
    };
    assert_eq!(next.conversation(), revision.conversation());
    assert_eq!(next.number(), revision.number() + 1);
    next
}

fn roster(group: &FixtureGroup) -> Vec<(u32, FixtureRole)> {
    group
        .members
        .iter()
        .map(|member| (member.actor.get(), member.role))
        .collect()
}

#[test]
fn creation_reserves_new_conversation_and_owner_without_conversion_or_duplicates() {
    use FixtureGroupError as E;
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    store.put_conversation(2, "Direct fixture").unwrap();
    let before = store.conn.total_changes();
    assert!(FixtureActorId::new(0).is_none());
    assert_eq!(
        store.create_fixture_group(0, "Invalid", id(1)),
        Err(E::InvalidConversation)
    );
    assert_eq!(
        store.create_fixture_group(3, " \t ", id(1)),
        Err(E::InvalidLabel)
    );
    assert_eq!(
        store.create_fixture_group(2, "Direct fixture", id(1)),
        Err(E::ConversationExists)
    );
    assert_eq!(store.fixture_group(2, id(1)), Err(E::NotAccessible));
    assert_eq!(store.conn.total_changes(), before);
    let revision = create(&mut store);
    assert_eq!(revision.number(), 1);
    let group = store.fixture_group(GROUP, id(1)).unwrap();
    assert_eq!(group.label, "Synthetic group");
    assert_eq!(group.revision, revision);
    assert_eq!(roster(&group), [(1, FixtureRole::Owner)]);
    let info = store.fixture_group_info(GROUP, id(1)).unwrap();
    assert_eq!(info.title, group.label);
    assert_eq!(info.description, None);
    assert_eq!(info.role, FixtureRole::Owner);
    assert!(info.edit.is_some());
    // Conversation, roster, owner, and the v22 Group Info sidecar.
    assert_eq!(store.conn.total_changes() - before, 4);
    let before = store.conn.total_changes();
    assert_eq!(
        store.create_fixture_group(GROUP, "Other label", id(2)),
        Err(E::ConversationExists)
    );
    assert_eq!(
        store.create_fixture_group(GROUP, "Synthetic group", id(1)),
        Err(E::ConversationExists)
    );
    assert_eq!(store.conn.total_changes(), before);
    assert_eq!(store.fixture_group(GROUP, id(1)).unwrap(), group);
    assert_eq!(store.fixture_group(GROUP, id(2)), Err(E::NotAccessible));
}

#[test]
fn owner_promotes_and_demotes_admin_member_permissions_are_explicit() {
    use FixtureGroupChange as Op;
    use FixtureGroupError as E;
    use FixtureRole::{Admin, Member, Owner};
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    let [owner, admin, regular, new] = [id(1), id(2), id(3), id(u32::MAX)];
    let rev = create(&mut store);
    let rev = change(&mut store, owner, rev, Op::Add(admin));
    let rev = change(&mut store, owner, rev, Op::Add(regular));
    let rev = change(
        &mut store,
        owner,
        rev,
        Op::SetRole {
            member: admin,
            role: Admin,
        },
    );
    let before = store.conn.total_changes();
    assert_eq!(
        store.change_fixture_group(regular, rev, Op::Add(new)),
        Err(E::Forbidden)
    );
    assert_eq!(
        store.change_fixture_group(
            admin,
            rev,
            Op::SetRole {
                member: regular,
                role: Admin
            }
        ),
        Err(E::Forbidden)
    );
    assert_eq!(
        store.change_fixture_group(admin, rev, Op::Remove(owner)),
        Err(E::Forbidden)
    );
    assert_eq!(
        store.change_fixture_group(admin, rev, Op::Remove(admin)),
        Err(E::Forbidden)
    );
    assert_eq!(
        store.change_fixture_group(new, rev, Op::Remove(regular)),
        Err(E::NotAccessible)
    );
    assert_eq!(store.conn.total_changes(), before);
    assert_eq!(
        roster(&store.fixture_group(GROUP, regular).unwrap()),
        [(1, Owner), (2, Admin), (3, Member)]
    );

    let rev = change(&mut store, admin, rev, Op::Add(new));
    let rev = change(&mut store, admin, rev, Op::Remove(regular));
    let rev = change(
        &mut store,
        owner,
        rev,
        Op::SetRole {
            member: admin,
            role: Member,
        },
    );
    assert_eq!(
        store.change_fixture_group(admin, rev, Op::Remove(new)),
        Err(E::Forbidden)
    );
    assert_eq!(store.fixture_group(GROUP, regular), Err(E::NotAccessible));
    assert_eq!(
        roster(&store.fixture_group(GROUP, new).unwrap()),
        [(1, Owner), (2, Member), (u32::MAX, Member)]
    );
}

#[test]
fn stale_duplicate_noop_and_cross_scope_failures_do_not_write() {
    use FixtureGroupChange as Op;
    use FixtureGroupError as E;
    use FixtureGroupUpdate::Unchanged;
    use FixtureRole::Owner;
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    let original = create(&mut store);
    let latest = change(&mut store, id(1), original, Op::Add(id(2)));
    let other = store
        .create_fixture_group(8, "Other fixture", id(3))
        .unwrap();
    let mut another_profile = Store::open(&dir.path().join("other-profile")).unwrap();
    let another_token = create(&mut another_profile);
    let before = store.conn.total_changes();
    assert_eq!(
        store.change_fixture_group(id(1), original, Op::Add(id(2))),
        Err(E::StaleRevision)
    );
    assert_eq!(
        store.change_fixture_group(id(1), latest, Op::Add(id(2))),
        Ok(Unchanged(latest))
    );
    assert_eq!(
        store.change_fixture_group(id(1), latest, Op::Remove(id(3))),
        Ok(Unchanged(latest))
    );
    assert_eq!(
        store.change_fixture_group(
            id(1),
            latest,
            Op::SetRole {
                member: id(1),
                role: Owner
            }
        ),
        Ok(Unchanged(latest))
    );
    assert_eq!(
        store.change_fixture_group(
            id(1),
            latest,
            Op::SetRole {
                member: id(3),
                role: Owner
            }
        ),
        Err(E::MissingMember)
    );
    assert_eq!(
        store.change_fixture_group(id(1), other, Op::Add(id(2))),
        Err(E::NotAccessible)
    );
    assert_eq!(
        store.change_fixture_group(id(1), another_token, Op::Add(id(2))),
        Err(E::StaleRevision)
    );
    assert_eq!(store.fixture_group(8, id(1)), Err(E::NotAccessible));
    assert_eq!(store.conn.total_changes(), before);
}

#[test]
fn last_owner_guard_allows_a_real_handoff_but_never_ownerless_state() {
    use FixtureGroupChange as Op;
    use FixtureGroupError as E;
    use FixtureRole::{Admin, Owner};
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    let rev = create(&mut store);
    let before = store.conn.total_changes();
    assert_eq!(
        store.change_fixture_group(id(1), rev, Op::Remove(id(1))),
        Err(E::LastOwner)
    );
    assert_eq!(
        store.change_fixture_group(
            id(1),
            rev,
            Op::SetRole {
                member: id(1),
                role: Admin
            }
        ),
        Err(E::LastOwner)
    );
    assert!(
        store
            .conn
            .execute(
                "DELETE FROM fixture_group_members WHERE conversation_id=?1 AND actor=1",
                [GROUP]
            )
            .is_err()
    );
    assert!(
        store
            .conn
            .execute(
                "UPDATE fixture_group_members SET role=1 WHERE conversation_id=?1 AND actor=1",
                [GROUP]
            )
            .is_err()
    );
    assert_eq!(store.conn.total_changes(), before);
    let rev = change(&mut store, id(1), rev, Op::Add(id(2)));
    let rev = change(
        &mut store,
        id(1),
        rev,
        Op::SetRole {
            member: id(2),
            role: Owner,
        },
    );
    let rev = change(&mut store, id(1), rev, Op::Remove(id(1)));
    assert_eq!(store.fixture_group(GROUP, id(1)), Err(E::NotAccessible));
    assert_eq!(store.fixture_group(GROUP, id(2)).unwrap().revision, rev);
    assert_eq!(
        roster(&store.fixture_group(GROUP, id(2)).unwrap()),
        [(2, Owner)]
    );
    drop(store);
    assert_eq!(
        open(&dir).fixture_group(GROUP, id(2)).unwrap().revision,
        rev
    );
}

#[test]
fn competing_connections_neither_skip_a_revision_nor_lose_the_last_owner() {
    use FixtureGroupChange as Op;
    use FixtureGroupError as E;
    use FixtureGroupUpdate::Applied;
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    let old = create(&mut store);
    let mut writer_a = open(&dir);
    let mut writer_b = open(&dir);
    let gate = std::sync::Barrier::new(2);
    let outcomes = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            gate.wait();
            writer_a.change_fixture_group(id(1), old, Op::Add(id(2)))
        });
        let b = scope.spawn(|| {
            gate.wait();
            writer_b.change_fixture_group(id(1), old, Op::Add(id(3)))
        });
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(
        outcomes
            .iter()
            .filter(|r| matches!(r, Ok(Applied(_))))
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|r| matches!(r, Err(E::StaleRevision)))
            .count(),
        1
    );

    let current = store.fixture_group(GROUP, id(1)).unwrap();
    assert_eq!(current.revision.number(), 2);
    assert_eq!(current.members.len(), 2);
    let second = current.members[1].actor;
    let rev = change(
        &mut store,
        id(1),
        current.revision,
        Op::SetRole {
            member: second,
            role: FixtureRole::Owner,
        },
    );
    let outcomes = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            gate.wait();
            writer_a.change_fixture_group(id(1), rev, Op::Remove(second))
        });
        let b = scope.spawn(|| {
            gate.wait();
            writer_b.change_fixture_group(second, rev, Op::Remove(id(1)))
        });
        [a.join().unwrap(), b.join().unwrap()]
    });
    let [winner] = outcomes
        .iter()
        .filter_map(|r| match r {
            Ok(Applied(rev)) => Some(*rev),
            _ => None,
        })
        .collect::<Vec<_>>()[..]
    else {
        panic!("exactly one owner operation should succeed");
    };
    let survivor = if outcomes[0].is_ok() { id(1) } else { second };
    let group = store.fixture_group(GROUP, survivor).unwrap();
    assert_eq!(group.revision, winner);
    assert_eq!(winner.number(), 4);
    assert_eq!(roster(&group), [(survivor.get(), FixtureRole::Owner)]);
}

#[test]
fn failed_owner_or_revision_write_leaves_no_partial_group_changes() {
    use FixtureGroupChange as Op;
    use FixtureGroupError as E;
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER ignore_fixture_owner BEFORE INSERT ON fixture_group_members
         WHEN NEW.role=2 BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert_eq!(
        store.create_fixture_group(GROUP, "Rollback fixture", id(1)),
        Err(E::Storage)
    );
    assert_eq!(store.fixture_group(GROUP, id(1)), Err(E::NotAccessible));
    store
        .conn
        .execute_batch("DROP TRIGGER ignore_fixture_owner")
        .unwrap();
    let rev = create(&mut store);
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER ignore_fixture_revision BEFORE UPDATE ON fixture_groups
         BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert_eq!(
        store.change_fixture_group(id(1), rev, Op::Add(id(2))),
        Err(E::StaleRevision)
    );
    assert_eq!(
        roster(&store.fixture_group(GROUP, id(1)).unwrap()),
        [(1, FixtureRole::Owner)]
    );
    assert_eq!(store.fixture_group(GROUP, id(1)).unwrap().revision, rev);
    assert_eq!(store.fixture_group(GROUP, id(2)), Err(E::NotAccessible));
}

#[test]
fn roster_cap_and_revision_cap_leave_a_group_unchanged() {
    use FixtureGroupError as E;
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    let mut revision = create(&mut store);
    for i in 2..=MAX_FIXTURE_MEMBERS {
        revision = change(
            &mut store,
            id(1),
            revision,
            FixtureGroupChange::Add(id(i as u32)),
        );
    }
    let before = store.conn.total_changes();
    assert_eq!(
        store.change_fixture_group(id(1), revision, FixtureGroupChange::Add(id(999))),
        Err(E::GroupFull)
    );
    assert_eq!(store.conn.total_changes(), before);
    assert_eq!(
        store.fixture_group(GROUP, id(1)).unwrap().members.len(),
        MAX_FIXTURE_MEMBERS
    );
    store
        .conn
        .execute(
            "UPDATE fixture_groups SET revision=?1 WHERE conversation_id=?2",
            params![i64::MAX, GROUP],
        )
        .unwrap();
    let max = store.fixture_group(GROUP, id(1)).unwrap().revision;
    let before = store.conn.total_changes();
    assert_eq!(
        store.change_fixture_group(id(1), max, FixtureGroupChange::Remove(id(2))),
        Err(E::RevisionExhausted)
    );
    assert_eq!(store.conn.total_changes(), before);
}

#[test]
fn local_group_is_a_real_conversation_without_touching_an_existing_direct_chat() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    store.put_conversation(1, "Direct fixture").unwrap();
    let direct = store
        .enqueue_text(SendText {
            conversation: 1,
            request_key: "direct",
            text: "Direct fixture",
            reply_to: None,
            now_ms: 0,
        })
        .unwrap();
    let claimed = store.claim_next(0, 1).unwrap().unwrap();
    assert_eq!(claimed.message.id, direct);
    store.finish(claimed.token, Outcome::Confirmed, 0).unwrap();
    create(&mut store);
    let new = store
        .enqueue_text(SendText {
            conversation: GROUP,
            request_key: "new-group",
            text: "Group fixture",
            reply_to: None,
            now_ms: 0,
        })
        .unwrap();
    drop(store);
    let store = open(&dir);
    assert_eq!(store.page(1, None, 5).unwrap()[0].id, direct);
    assert_eq!(store.page(GROUP, None, 5).unwrap()[0].id, new);
    assert_eq!(
        store.fixture_group(1, id(1)),
        Err(FixtureGroupError::NotAccessible)
    );
    assert_eq!(
        store.fixture_group(GROUP, id(1)).unwrap().revision.number(),
        1
    );
}

fn seed_v5(root: &tempfile::TempDir, blocked: bool) -> std::path::PathBuf {
    let path = root.path().join("profile");
    let file = crate::private_profile(&path).unwrap();
    let conn = Connection::open(&file).unwrap();
    conn.execute_batch(crate::INITIAL).unwrap();
    conn.execute_batch(
        "INSERT INTO conversations(id, label) VALUES (1, 'Existing fixture');
         INSERT INTO messages(id, conversation_id, request_key, body, created_ms)
         VALUES (4, 1, 'v5-fixture', 'Retained message fixture', 5);
         INSERT INTO outbox(message_id, phase, ready_ms) VALUES (4, 4, 5);",
    )
    .unwrap();
    for step in [
        crate::INBOUND,
        crate::FIXTURE_RECEIPTS,
        include_str!("../../migrations/0004-search.sql"),
        include_str!("../../migrations/0005-inbox-state.sql"),
    ] {
        conn.execute_batch(step).unwrap();
    }
    conn.execute_batch(
        "INSERT INTO conversation_preferences(conversation_id, pinned) VALUES (1, 1);
         INSERT INTO fixture_receipt_rosters(message_id, conversation_id) VALUES (4, 1);
         INSERT INTO fixture_receipt_members(message_id, recipient, progress) VALUES (4, 31, 2);",
    )
    .unwrap();
    if blocked {
        conn.execute_batch("CREATE TABLE fixture_group_members(existing integer);")
            .unwrap();
    }
    conn.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 5).unwrap();
    file
}

#[test]
fn migration_from_v5_preserves_existing_rows_and_does_not_convert_older_conversations() {
    let dir = tempfile::tempdir().unwrap();
    seed_v5(&dir, false);
    let mut store = open(&dir);
    let upgraded = store
        .conn
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .unwrap();
    assert_eq!(upgraded, crate::SCHEMA);
    assert_eq!(
        store.fixture_group(1, id(1)),
        Err(FixtureGroupError::NotAccessible)
    );
    assert_eq!(
        store.create_fixture_group(1, "Cannot convert fixture", id(1)),
        Err(FixtureGroupError::ConversationExists)
    );
    assert_eq!(
        store.page(1, None, 5).unwrap()[0].body,
        "Retained message fixture"
    );
    let pinned: bool = store
        .conn
        .query_row(
            "SELECT pinned FROM conversation_preferences WHERE conversation_id=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(pinned);
    let view = store
        .fixture_receipts(crate::receipts::FixtureReceiptScope {
            conversation: 1,
            message: 4,
        })
        .unwrap();
    assert_eq!(view.counts().unwrap().read, 1);
    let count: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM message_fts WHERE rowid=4",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    let expected = create(&mut store);
    drop(store);
    assert_eq!(
        open(&dir).fixture_group(GROUP, id(1)).unwrap().revision,
        expected
    );
}

#[test]
fn blocked_v6_migration_rolls_back_schema_and_preserves_v5() {
    let dir = tempfile::tempdir().unwrap();
    let file = seed_v5(&dir, true);
    assert!(matches!(
        Store::open(&dir.path().join("profile")),
        Err(crate::Error::Sql(_))
    ));
    let conn = Connection::open(file).unwrap();
    let version = conn
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .unwrap();
    assert_eq!(version, 5);
    let leaked: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name='fixture_groups')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!leaked);
    let message = conn
        .query_row("SELECT body FROM messages WHERE id=4", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap();
    assert_eq!(message, "Retained message fixture");
}

#[test]
fn allocated_fixture_ids_are_distinct_atomic_and_above_bootstrap_chats() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("allocation");
    let mut store = Store::open(&path).unwrap();
    store.put_conversation(1, "Existing sample").unwrap();
    let mut a = Store::open(&path).unwrap();
    let mut b = Store::open(&path).unwrap();
    let gate = std::sync::Barrier::new(2);
    let mut ids = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            gate.wait();
            a.create_allocated_fixture_group("Fixture A", id(1))
                .unwrap()
                .conversation()
        });
        let b = scope.spawn(|| {
            gate.wait();
            b.create_allocated_fixture_group("Fixture B", id(1))
                .unwrap()
                .conversation()
        });
        [a.join().unwrap(), b.join().unwrap()]
    });
    ids.sort_unstable();
    assert_eq!(
        ids,
        [
            FIRST_ALLOCATED_CONVERSATION,
            FIRST_ALLOCATED_CONVERSATION + 1
        ]
    );
    for chat in ids {
        assert_eq!(
            roster(&store.fixture_group(chat, id(1)).unwrap()),
            [(1, FixtureRole::Owner)]
        );
    }
    assert_eq!(
        store.fixture_group(1, id(1)),
        Err(FixtureGroupError::NotAccessible)
    );
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER block_allocated_owner BEFORE INSERT ON fixture_group_members
         BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert_eq!(
        store.create_allocated_fixture_group("Fixture rollback", id(1)),
        Err(FixtureGroupError::Storage)
    );
    let retained: i64 = store
        .conn
        .query_row("SELECT MAX(id) FROM conversations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(retained, ids[1]);
    store
        .put_conversation(i64::MAX, "Exhausted fixture")
        .unwrap();
    assert_eq!(
        store.create_allocated_fixture_group("No available id", id(1)),
        Err(FixtureGroupError::IdentityExhausted)
    );
}
