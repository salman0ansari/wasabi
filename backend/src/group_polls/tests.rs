use super::*;
use crate::groups::{FixtureGroupChange as GroupOp, FixtureGroupRevision, FixtureGroupUpdate};

const CHAT: ConversationId = 2;
const OPEN: i64 = 5;
const END: i64 = 50;
fn actor(slot: u32) -> FixtureActorId {
    FixtureActorId::new(slot).unwrap()
}
fn option(n: u8) -> FixtureOptionId {
    FixtureOptionId::new(n).unwrap()
}
fn open(dir: &tempfile::TempDir) -> Store {
    Store::open(&dir.path().join("profile")).unwrap()
}
fn cmd(mode: FixturePollMode) -> NewFixturePoll<'static> {
    NewFixturePoll {
        conversation: CHAT,
        question: " Pick an exhibit ",
        options: &[" Photo ", "Drawing", "Sculpture"],
        mode,
        now_ms: OPEN,
        cutoff_ms: END,
    }
}
fn change(store: &mut Store, rev: FixtureGroupRevision, op: GroupOp) -> FixtureGroupRevision {
    let FixtureGroupUpdate::Applied(next) = store.change_fixture_group(actor(1), rev, op).unwrap()
    else {
        panic!("expected a changed roster");
    };
    next
}
fn roster(store: &mut Store) {
    let rev = store
        .create_fixture_group(CHAT, "Fixture group", actor(1))
        .unwrap();
    let rev = change(store, rev, GroupOp::Add(actor(2)));
    change(store, rev, GroupOp::Add(actor(3)));
}
fn prepared(dir: &tempfile::TempDir, mode: FixturePollMode) -> (Store, FixturePollScope) {
    let mut store = open(dir);
    roster(&mut store);
    let poll = store.create_fixture_poll(actor(1), cmd(mode)).unwrap();
    (store, poll)
}
fn vote(
    store: &mut Store,
    actor: FixtureActorId,
    rev: FixtureBallotRevision,
    choices: &[FixtureOptionId],
    now: i64,
) -> FixtureBallotRevision {
    let FixtureVoteOutcome::Replaced(next) = store
        .cast_fixture_poll_vote(actor, rev, choices, now)
        .unwrap()
    else {
        panic!("expected changed ballot");
    };
    next
}
fn tally(view: &FixturePollView) -> (usize, usize, Vec<usize>) {
    (
        view.enrolled,
        view.voters,
        view.options.iter().map(|row| row.votes).collect(),
    )
}

#[test]
fn role_wrong_group_bad_labels_duplicates_and_deadline_bounds_do_not_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    roster(&mut store);
    store
        .create_fixture_group(9, "Other group", actor(1))
        .unwrap();
    let valid = cmd(FixturePollMode::Single);
    let before = store.conn.total_changes();
    assert_eq!(
        store.create_fixture_poll(actor(2), valid),
        Err(E::Forbidden)
    );
    assert_eq!(
        store.create_fixture_poll(actor(9), valid),
        Err(E::NotAccessible)
    );
    for question in [" ", "\0", &"é".repeat(121)] {
        assert_eq!(
            store.create_fixture_poll(actor(1), NewFixturePoll { question, ..valid }),
            Err(E::InvalidQuestion)
        );
    }
    for options in [
        &["One"][..],
        &[" Yes ", "yes"][..],
        &["x"; 9][..],
        &["x", "\u{7}"][..],
    ] {
        assert_eq!(
            store.create_fixture_poll(actor(1), NewFixturePoll { options, ..valid }),
            Err(E::InvalidOptions)
        );
    }
    for cutoff_ms in [OPEN, OPEN - 1, OPEN + MAX_OPEN_MS + 1] {
        assert_eq!(
            store.create_fixture_poll(actor(1), NewFixturePoll { cutoff_ms, ..valid }),
            Err(E::InvalidTime)
        );
    }
    assert_eq!(store.conn.total_changes(), before);
    let rev = store.fixture_group(CHAT, actor(1)).unwrap().revision;
    change(
        &mut store,
        rev,
        GroupOp::SetRole {
            member: actor(2),
            role: FixtureRole::Admin,
        },
    );
    let poll = store.create_fixture_poll(actor(2), valid).unwrap();
    assert_eq!(
        store.fixture_poll(poll, actor(9), OPEN),
        Err(E::NotAccessible)
    );
    assert_eq!(
        store.fixture_poll(
            FixturePollScope {
                conversation: 9,
                ..poll
            },
            actor(1),
            OPEN
        ),
        Err(E::NotAccessible)
    );
    let result = store.fixture_poll(poll, actor(3), OPEN).unwrap();
    assert_eq!(result.question, "Pick an exhibit");
    assert_eq!(result.options[0].label, "Photo");
    assert!(!format!("{result:?} {:?}", result.options).contains("Photo"));
    assert_eq!(
        store.cast_fixture_poll_vote(actor(1), result.revision, &[option(1)], OPEN),
        Err(E::StaleBallot)
    );
}

#[test]
fn single_selection_bounds_and_exact_replay_do_not_write() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, poll) = prepared(&dir, FixturePollMode::Single);
    let old = store.fixture_poll(poll, actor(2), OPEN).unwrap().revision;
    let before = store.conn.total_changes();
    for choices in [
        &[][..],
        &[option(8)][..],
        &[option(1), option(1)][..],
        &[option(1), option(2)][..],
    ] {
        assert_eq!(
            store.cast_fixture_poll_vote(actor(2), old, choices, OPEN),
            Err(E::InvalidSelection)
        );
    }
    assert_eq!(store.conn.total_changes(), before);
    let r1 = vote(&mut store, actor(2), old, &[option(1)], OPEN);
    let before = store.conn.total_changes();
    assert_eq!(
        store.cast_fixture_poll_vote(actor(2), old, &[option(1)], OPEN + 1),
        Ok(FixtureVoteOutcome::Unchanged(r1))
    );
    assert_eq!(
        store.cast_fixture_poll_vote(actor(2), old, &[option(2)], OPEN + 1),
        Err(E::StaleBallot)
    );
    assert_eq!(store.conn.total_changes(), before);
    assert_eq!(
        tally(&store.fixture_poll(poll, actor(1), OPEN).unwrap()),
        (3, 1, vec![1, 0, 0])
    );
}

#[test]
fn multiple_replay_replacement_and_reopen_count_voters_not_choices() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, poll) = prepared(&dir, FixturePollMode::Multiple);
    let old = store.fixture_poll(poll, actor(2), OPEN).unwrap().revision;
    let r1 = vote(&mut store, actor(2), old, &[option(3), option(1)], OPEN);
    let b = store.fixture_poll(poll, actor(3), OPEN).unwrap().revision;
    vote(&mut store, actor(3), b, &[option(1), option(2)], OPEN);
    assert_eq!(
        tally(&store.fixture_poll(poll, actor(2), OPEN).unwrap()),
        (3, 2, vec![2, 1, 1])
    );
    let before = store.conn.total_changes();
    assert_eq!(
        store.cast_fixture_poll_vote(actor(2), old, &[option(1), option(3)], OPEN),
        Ok(FixtureVoteOutcome::Unchanged(r1))
    );
    assert_eq!(store.conn.total_changes(), before);
    let r2 = vote(&mut store, actor(2), r1, &[option(2)], OPEN + 1);
    drop(store);
    let view = open(&dir).fixture_poll(poll, actor(2), OPEN + 1).unwrap();
    assert_eq!(tally(&view), (3, 2, vec![1, 2, 0]));
    assert_eq!(view.own_selection, [option(2)]);
    assert_eq!(view.revision, r2);
}

#[test]
fn removing_a_member_cascades_and_rejoin_does_not_inherit_ballot_or_token() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, poll) = prepared(&dir, FixturePollMode::Single);
    let old = store.fixture_poll(poll, actor(2), OPEN).unwrap().revision;
    let r1 = vote(&mut store, actor(2), old, &[option(1)], OPEN);
    let roster = store.fixture_group(CHAT, actor(1)).unwrap().revision;
    let next = change(&mut store, roster, GroupOp::Remove(actor(2)));
    assert_eq!(
        store.fixture_poll(poll, actor(2), OPEN),
        Err(E::NotAccessible)
    );
    assert_eq!(
        tally(&store.fixture_poll(poll, actor(1), OPEN).unwrap()),
        (2, 0, vec![0, 0, 0])
    );
    change(&mut store, next, GroupOp::Add(actor(2)));
    let fresh = store.fixture_poll(poll, actor(2), OPEN).unwrap();
    assert!(fresh.own_selection.is_empty());
    assert_eq!(tally(&fresh), (3, 0, vec![0, 0, 0]));
    for token in [old, r1] {
        assert_eq!(
            store.cast_fixture_poll_vote(actor(2), token, &[option(1)], OPEN),
            Err(E::StaleBallot)
        );
    }
    vote(&mut store, actor(2), fresh.revision, &[option(1)], OPEN);
}

#[test]
fn cutoff_is_read_only_until_a_writer_seals_it_and_restart_refuses_backdating() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, poll) = prepared(&dir, FixturePollMode::Single);
    let token = store.fixture_poll(poll, actor(2), OPEN).unwrap().revision;
    let before = store.conn.total_changes();
    assert_eq!(
        store.fixture_poll(poll, actor(2), OPEN - 1),
        Err(E::InvalidTime)
    );
    assert_eq!(
        store.fixture_poll(poll, actor(2), END).unwrap().state,
        FixturePollState::Expired
    );
    assert_eq!(store.conn.total_changes(), before);
    assert_eq!(
        store.cast_fixture_poll_vote(actor(2), token, &[option(1)], END),
        Ok(FixtureVoteOutcome::CutoffSealed)
    );
    assert_eq!(store.conn.total_changes(), before + 1);
    drop(store);
    let mut store = open(&dir);
    let before = store.conn.total_changes();
    assert_eq!(
        store.cast_fixture_poll_vote(actor(2), token, &[option(1)], END - 1),
        Err(E::InvalidTime)
    );
    assert_eq!(
        store.cast_fixture_poll_vote(actor(2), token, &[option(1)], END),
        Err(E::Expired)
    );
    assert_eq!(
        store.close_fixture_poll(poll, actor(1), END),
        Ok(FixturePollClose::Expired)
    );
    assert_eq!(store.fixture_poll(poll, actor(2), END).unwrap().voters, 0);
    assert_eq!(store.conn.total_changes(), before);
}

#[test]
fn manual_close_checks_current_role_and_remains_readable_but_not_votable() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, poll) = prepared(&dir, FixturePollMode::Single);
    let token = store.fixture_poll(poll, actor(2), OPEN).unwrap().revision;
    vote(&mut store, actor(2), token, &[option(1)], OPEN + 1);
    let before = store.conn.total_changes();
    assert_eq!(
        store.close_fixture_poll(poll, actor(2), END),
        Err(E::Forbidden)
    );
    assert_eq!(
        store.close_fixture_poll(poll, actor(1), OPEN),
        Err(E::InvalidTime)
    );
    assert_eq!(store.conn.total_changes(), before);
    let rev = store.fixture_group(CHAT, actor(1)).unwrap().revision;
    change(
        &mut store,
        rev,
        GroupOp::SetRole {
            member: actor(3),
            role: FixtureRole::Admin,
        },
    );
    assert_eq!(
        store.close_fixture_poll(poll, actor(3), OPEN + 2),
        Ok(FixturePollClose::Closed)
    );
    let before = store.conn.total_changes();
    assert_eq!(
        store.close_fixture_poll(poll, actor(1), OPEN + 2),
        Ok(FixturePollClose::AlreadyClosed)
    );
    assert_eq!(
        store.cast_fixture_poll_vote(actor(2), token, &[option(1)], OPEN + 2),
        Err(E::Closed)
    );
    assert_eq!(
        store
            .fixture_poll(poll, actor(2), END)
            .unwrap()
            .own_selection,
        [option(1)]
    );
    assert_eq!(store.conn.total_changes(), before);
}

#[test]
fn creation_and_replacement_failure_rollback_the_whole_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    roster(&mut store);
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER ignore_fixture_option BEFORE INSERT ON fixture_poll_options
         WHEN new.ordinal=2 BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert_eq!(
        store.create_fixture_poll(actor(1), cmd(FixturePollMode::Multiple)),
        Err(E::Storage)
    );
    let polls: i64 = store
        .conn
        .query_row("SELECT count(*) FROM fixture_group_polls", [], |r| r.get(0))
        .unwrap();
    assert_eq!(polls, 0);
    store
        .conn
        .execute_batch("DROP TRIGGER ignore_fixture_option")
        .unwrap();
    let poll = store
        .create_fixture_poll(actor(1), cmd(FixturePollMode::Multiple))
        .unwrap();
    let old = store.fixture_poll(poll, actor(2), OPEN).unwrap().revision;
    let rev = vote(&mut store, actor(2), old, &[option(1)], OPEN);
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER reject_fixture_choice BEFORE INSERT ON fixture_poll_choices
         WHEN new.ordinal=3 BEGIN SELECT RAISE(ABORT, 'private fixture detail'); END;",
        )
        .unwrap();
    let error = store
        .cast_fixture_poll_vote(actor(2), rev, &[option(2), option(3)], OPEN + 1)
        .unwrap_err();
    assert_eq!(error, E::Storage);
    assert!(!format!("{error:?}: {error}").contains("private fixture detail"));
    let view = store.fixture_poll(poll, actor(2), OPEN).unwrap();
    assert_eq!(view.revision, rev);
    assert_eq!(view.own_selection, [option(1)]);
}

#[test]
fn competing_same_late_revision_applies_exactly_one_changed_ballot() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, poll) = prepared(&dir, FixturePollMode::Single);
    let old = store.fixture_poll(poll, actor(2), OPEN).unwrap().revision;
    let rev = vote(&mut store, actor(2), old, &[option(1)], OPEN);
    let (mut left, mut right) = (open(&dir), open(&dir));
    let gate = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            gate.wait();
            left.cast_fixture_poll_vote(actor(2), rev, &[option(2)], OPEN + 1)
        });
        let b = scope.spawn(|| {
            gate.wait();
            right.cast_fixture_poll_vote(actor(2), rev, &[option(3)], OPEN + 1)
        });
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Ok(FixtureVoteOutcome::Replaced(_))))
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(E::StaleBallot)))
            .count(),
        1
    );
    let view = store.fixture_poll(poll, actor(2), OPEN + 1).unwrap();
    assert_eq!((view.revision.number(), view.voters), (2, 1));
    assert_eq!(
        view.own_selection,
        [option(if results[0].is_ok() { 2 } else { 3 })]
    );
}

#[test]
fn a_matching_numeric_poll_id_in_another_profile_never_accepts_the_token() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let (a, left) = prepared(&a, FixturePollMode::Single);
    let (mut b, right) = prepared(&b, FixturePollMode::Single);
    assert_eq!(left, right);
    let token = a.fixture_poll(left, actor(2), OPEN).unwrap().revision;
    let before = b.conn.total_changes();
    assert_eq!(
        b.cast_fixture_poll_vote(actor(2), token, &[option(1)], OPEN),
        Err(E::StaleBallot)
    );
    assert_eq!(b.conn.total_changes(), before);
}

fn seed_v7(root: &tempfile::TempDir, obstructed: bool) -> std::path::PathBuf {
    let file = crate::private_profile(&root.path().join("profile")).unwrap();
    let conn = Connection::open(&file).unwrap();
    conn.execute_batch(crate::INITIAL).unwrap();
    conn.execute_batch(
        "INSERT INTO conversations(id,label) VALUES (2,'Historical fixture');
         INSERT INTO messages(id,conversation_id,request_key,body,created_ms)
          VALUES (33,2,'prior-media-caption','Retained image caption fixture',5);
         INSERT INTO outbox(message_id,phase,ready_ms) VALUES (33,4,5);",
    )
    .unwrap();
    for step in [
        crate::INBOUND,
        crate::FIXTURE_RECEIPTS,
        include_str!("../../migrations/0004-search.sql"),
        include_str!("../../migrations/0005-inbox-state.sql"),
        crate::FIXTURE_GROUPS,
        include_str!("../../migrations/0007-image-messages.sql"),
    ] {
        conn.execute_batch(step).unwrap();
    }
    conn.execute_batch(
        "INSERT INTO fixture_groups(conversation_id,revision) VALUES (2,12);
         INSERT INTO fixture_group_members(conversation_id,actor,role) VALUES (2,1,2),(2,2,0);
         INSERT INTO fixture_receipt_rosters(message_id,conversation_id) VALUES (33,2);
         INSERT INTO fixture_receipt_members(message_id,recipient,progress) VALUES (33,2,2);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message_images(message_id,digest,kind,byte_size) VALUES (33,?1,'image/png',128)",
        ["3".repeat(64)],
    ).unwrap();
    if obstructed {
        conn.execute_batch("CREATE TABLE fixture_poll_options(existing integer)")
            .unwrap();
    }
    conn.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", 7).unwrap();
    file
}

#[test]
fn real_v7_upgrade_preserves_roster_fts_image_metadata_and_receipts() {
    let dir = tempfile::tempdir().unwrap();
    seed_v7(&dir, false);
    let mut store = open(&dir);
    let version: i64 = store
        .conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, crate::SCHEMA);
    assert_eq!(
        store
            .fixture_group(CHAT, actor(1))
            .unwrap()
            .revision
            .number(),
        12
    );
    let count: i64 = store
        .conn
        .query_row("SELECT count(*) FROM fixture_group_polls", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
    let found = store
        .search_messages(crate::SearchText {
            query: "Retained image",
            conversation: Some(CHAT),
            before: None,
            limit: 3,
        })
        .unwrap();
    assert_eq!(found.rows.len(), 1);
    assert_eq!(found.rows[0].id, 33);
    #[cfg(target_os = "linux")]
    {
        let image = store.image_reference(CHAT, 33).unwrap().unwrap();
        assert_eq!(image.id.to_string(), "3".repeat(64));
        assert_eq!(image.kind, crate::attachments::Kind::Png);
        assert_eq!(image.byte_size, 128);
        assert_eq!(found.rows[0].image, Some(image));
    }
    let receipts = store
        .fixture_receipts(crate::receipts::FixtureReceiptScope {
            conversation: CHAT,
            message: 33,
        })
        .unwrap();
    assert_eq!(receipts.counts().unwrap().read, 1);
    let poll = store
        .create_fixture_poll(actor(1), cmd(FixturePollMode::Single))
        .unwrap();
    let view = store.fixture_poll(poll, actor(2), OPEN).unwrap();
    assert_eq!(view.enrolled, 2);
    vote(&mut store, actor(2), view.revision, &[option(2)], OPEN);
    drop(store);
    assert_eq!(
        open(&dir)
            .fixture_poll(poll, actor(2), OPEN)
            .unwrap()
            .own_selection,
        [option(2)]
    );
}

#[test]
fn v8_collision_rolls_whole_migration_back_to_v7() {
    let dir = tempfile::tempdir().unwrap();
    let file = seed_v7(&dir, true);
    assert!(matches!(
        Store::open(&dir.path().join("profile")),
        Err(crate::Error::Sql(_))
    ));
    let conn = Connection::open(file).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 7);
    let leaked: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='fixture_group_polls')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!leaked);
    let size: i64 = conn
        .query_row(
            "SELECT byte_size FROM message_images WHERE message_id=33",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(size, 128);
}

#[test]
fn discovery_pages_by_descending_id_without_leaking_other_groups() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, first) = prepared(&dir, FixturePollMode::Single);
    store
        .create_fixture_group(7, "Separate group", actor(1))
        .unwrap();
    let foreign = store
        .create_fixture_poll(
            actor(1),
            NewFixturePoll {
                conversation: 7,
                ..cmd(FixturePollMode::Single)
            },
        )
        .unwrap();
    let second = store
        .create_fixture_poll(actor(1), cmd(FixturePollMode::Multiple))
        .unwrap();
    assert!(first.poll < foreign.poll && foreign.poll < second.poll);
    let page = store
        .fixture_poll_page(CHAT, actor(2), OPEN, None, 1)
        .unwrap();
    let cursor = page.next.unwrap();
    assert_eq!(page.viewer_role, FixtureRole::Member);
    assert_eq!(page.rows[0].mode, FixturePollMode::Multiple);
    assert_eq!(page.rows[0].question, "Pick an exhibit");
    assert_eq!(page.rows[0].scope, second);
    assert!(!format!("{page:?}").contains("Pick an exhibit"));
    let later = store
        .create_fixture_poll(actor(1), cmd(FixturePollMode::Multiple))
        .unwrap();
    let next = store
        .fixture_poll_page(CHAT, actor(2), OPEN, Some(cursor), 1)
        .unwrap();
    assert_eq!(next.rows[0].scope, first);
    assert!(next.next.is_none());

    let owner_rev = store.fixture_group(CHAT, actor(1)).unwrap().revision;
    change(
        &mut store,
        owner_rev,
        GroupOp::SetRole {
            member: actor(2),
            role: FixtureRole::Admin,
        },
    );
    drop(store);
    let store = open(&dir);
    assert_eq!(
        store
            .fixture_poll_page(CHAT, actor(2), OPEN, Some(cursor), 1)
            .unwrap()
            .viewer_role,
        FixtureRole::Admin
    );
    let refreshed = store
        .fixture_poll_page(CHAT, actor(2), OPEN, None, 8)
        .unwrap();
    assert_eq!(
        refreshed.rows.iter().map(|r| r.scope).collect::<Vec<_>>(),
        [later, second, first]
    );
}

#[test]
fn cursor_is_profile_actor_group_and_current_membership_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, _) = prepared(&dir, FixturePollMode::Single);
    store
        .create_fixture_poll(actor(1), cmd(FixturePollMode::Multiple))
        .unwrap();
    let cursor = store
        .fixture_poll_page(CHAT, actor(2), OPEN, None, 1)
        .unwrap()
        .next
        .unwrap();
    let before = store.conn.total_changes();
    for limit in [0, MAX_FIXTURE_POLL_PAGE + 1, usize::MAX] {
        assert_eq!(
            store.fixture_poll_page(CHAT, actor(2), OPEN, None, limit),
            Err(E::InvalidPage)
        );
    }
    assert_eq!(store.conn.total_changes(), before);
    assert_eq!(
        store.fixture_poll_page(CHAT, actor(3), OPEN, Some(cursor), 1),
        Err(E::InvalidPage)
    );
    assert_eq!(
        store.fixture_poll_page(CHAT, actor(8), OPEN, Some(cursor), 1),
        Err(E::NotAccessible)
    );
    store
        .create_fixture_group(7, "Authorized but different", actor(2))
        .unwrap();
    assert_eq!(
        store.fixture_poll_page(7, actor(2), OPEN, Some(cursor), 1),
        Err(E::InvalidPage)
    );
    assert!(
        store
            .fixture_poll_page(7, actor(2), OPEN, None, 1)
            .unwrap()
            .rows
            .is_empty()
    );
    let profile = tempfile::tempdir().unwrap();
    let mut other = open(&profile);
    roster(&mut other);
    assert_eq!(
        other.fixture_poll_page(CHAT, actor(2), OPEN, Some(cursor), 1),
        Err(E::InvalidPage)
    );
    let mut parallel = open(&dir);
    let rev = parallel.fixture_group(CHAT, actor(1)).unwrap().revision;
    change(&mut parallel, rev, GroupOp::Remove(actor(2)));
    assert_eq!(
        store.fixture_poll_page(CHAT, actor(2), OPEN, Some(cursor), 1),
        Err(E::NotAccessible)
    );
}

#[test]
fn discovery_state_is_dense_snapshot_time_without_sealing_or_detail_access() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, expired) = prepared(&dir, FixturePollMode::Multiple);
    let closed = store
        .create_fixture_poll(actor(1), cmd(FixturePollMode::Single))
        .unwrap();
    let cutoff = END + 2;
    let still_open = store
        .create_fixture_poll(
            actor(1),
            NewFixturePoll {
                cutoff_ms: cutoff,
                ..cmd(FixturePollMode::Single)
            },
        )
        .unwrap();
    assert_eq!(
        store.close_fixture_poll(closed, actor(1), OPEN + 1),
        Ok(FixturePollClose::Closed)
    );
    let before = store.conn.total_changes();
    for now in [-1, OPEN - 1, OPEN] {
        assert_eq!(
            store.fixture_poll_page(CHAT, actor(1), now, None, 10),
            Err(E::InvalidTime)
        );
    }
    let p = store
        .fixture_poll_page(CHAT, actor(1), END, None, 10)
        .unwrap();
    assert_eq!(
        p.rows
            .iter()
            .map(|r| (r.scope, r.state))
            .collect::<Vec<_>>(),
        [
            (still_open, FixturePollState::Open),
            (closed, FixturePollState::ClosedByAdmin),
            (expired, FixturePollState::Expired),
        ]
    );
    let p = store
        .fixture_poll_page(CHAT, actor(1), cutoff, None, 10)
        .unwrap();
    assert_eq!(p.rows[0].state, FixturePollState::Expired);
    assert_eq!(store.conn.total_changes(), before);
    drop(store);
    let mut store = open(&dir);
    let view = store.fixture_poll(expired, actor(1), END - 1).unwrap();
    assert_eq!(view.state, FixturePollState::Open);
    assert!(matches!(
        store.cast_fixture_poll_vote(actor(1), view.revision, &[option(1)], END - 1),
        Ok(FixtureVoteOutcome::Replaced(_))
    ));
}

#[test]
fn concurrent_allocations_are_distinct_and_options_roll_back_together() {
    use std::{
        sync::{Arc, Barrier},
        thread,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    roster(&mut store);
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_second BEFORE INSERT ON fixture_poll_options
         WHEN NEW.ordinal=2 BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert_eq!(
        store.create_fixture_poll(actor(1), cmd(FixturePollMode::Single)),
        Err(E::Storage)
    );
    assert!(
        store
            .fixture_poll_page(CHAT, actor(1), OPEN, None, 5)
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(
        store
            .conn
            .query_row("SELECT count(*) FROM fixture_poll_options", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    store
        .conn
        .execute_batch("DROP TRIGGER fail_second")
        .unwrap();
    let barrier = Arc::new(Barrier::new(4));
    let ids = thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..4 {
            let mut writer = open(&dir);
            let barrier = Arc::clone(&barrier);
            workers.push(scope.spawn(move || {
                barrier.wait();
                writer
                    .create_fixture_poll(actor(1), cmd(FixturePollMode::Single))
                    .unwrap()
                    .poll
            }));
        }
        let mut ids = workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    });
    assert_eq!(ids, [1, 2, 3, 4]);
    assert_eq!(
        store
            .fixture_poll_page(CHAT, actor(1), OPEN, None, 5)
            .unwrap()
            .rows
            .len(),
        4
    );
}

#[test]
fn allocated_poll_identity_fails_at_integer_exhaustion_without_filling_old_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, original) = prepared(&dir, FixturePollMode::Single);
    store.conn.execute(
        "INSERT INTO fixture_group_polls (id,conversation_id,question,mode,created_ms,cutoff_ms,observed_ms)
         VALUES(?1,?2,'At capacity',0,?3,?4,?3)",
        params![i64::MAX, CHAT, OPEN, END],
    ).unwrap();
    let before = store.conn.total_changes();
    assert_eq!(
        store.create_fixture_poll(actor(1), cmd(FixturePollMode::Single)),
        Err(E::Storage)
    );
    let page = store
        .fixture_poll_page(CHAT, actor(1), OPEN, None, 1)
        .unwrap();
    assert_eq!(page.rows[0].scope.poll, i64::MAX);
    assert_eq!(
        store
            .fixture_poll_page(CHAT, actor(1), OPEN, page.next, 1)
            .unwrap()
            .rows[0]
            .scope,
        original
    );
    assert_eq!(store.conn.total_changes(), before);
}

#[test]
fn maximum_page_is_bounded_and_invalid_saved_row_is_not_reported_as_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir);
    roster(&mut store);
    for _ in 0..=MAX_FIXTURE_POLL_PAGE {
        store
            .create_fixture_poll(actor(1), cmd(FixturePollMode::Single))
            .unwrap();
    }
    let first = store
        .fixture_poll_page(CHAT, actor(1), OPEN, None, MAX_FIXTURE_POLL_PAGE)
        .unwrap();
    assert_eq!(first.rows.len(), MAX_FIXTURE_POLL_PAGE);
    let next = first.next.unwrap();
    assert_eq!(
        store
            .fixture_poll_page(CHAT, actor(1), OPEN, Some(next), 1)
            .unwrap()
            .rows[0]
            .scope
            .poll,
        1
    );

    // SQLite's length constraint counts characters; backend reads enforce
    // the original UTF-8 byte budget and fail closed on malformed stored text.
    store
        .conn
        .execute(
            "UPDATE fixture_group_polls SET question=?1 WHERE id=1",
            ["é".repeat(121)],
        )
        .unwrap();
    assert_eq!(
        store.fixture_poll_page(CHAT, actor(1), OPEN, Some(next), 1),
        Err(E::Storage)
    );
    let still_full = store
        .fixture_poll_page(CHAT, actor(1), OPEN, None, MAX_FIXTURE_POLL_PAGE)
        .unwrap();
    assert_eq!(still_full.next, Some(next));
}

fn seed_poll_index_v9(root: &tempfile::TempDir, collision: bool) -> std::path::PathBuf {
    let db = seed_v7(root, false);
    let conn = Connection::open(&db).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    for sql in [
        crate::FIXTURE_GROUP_POLLS,
        include_str!("../../migrations/0009-drafts.sql"),
    ] {
        conn.execute_batch(sql).unwrap();
    }
    conn.execute_batch(
        "INSERT INTO fixture_group_polls(id,conversation_id,question,mode,created_ms,cutoff_ms,observed_ms)
            VALUES(17,2,'Existing roster decision',1,5,50,6);
         INSERT INTO fixture_poll_options(poll_id,ordinal,label)
            VALUES(17,1,'Weekday'),(17,2,'Weekend');
         INSERT INTO fixture_poll_ballots(poll_id,conversation_id,voter,revision) VALUES(17,2,2,4);
         INSERT INTO fixture_poll_choices(poll_id,voter,ordinal) VALUES(17,2,1),(17,2,2);
         INSERT INTO conversation_drafts(conversation_id,revision,body,reply_message_id)
            VALUES(2,8,'Unsent fixture draft',33);",
    ).unwrap();
    conn.pragma_update(None, "user_version", 9).unwrap();
    if collision {
        conn.execute_batch(
            "CREATE TABLE fixture_group_polls_conversation_desc (sentinel INTEGER);
             INSERT INTO fixture_group_polls_conversation_desc VALUES(39);",
        )
        .unwrap();
    }
    db
}

#[test]
fn v10_poll_seek_preserves_v9_poll_ballot_roster_draft_receipt_fts_and_image() {
    let dir = tempfile::tempdir().unwrap();
    let file = seed_poll_index_v9(&dir, false);
    let original = Connection::open(&file).unwrap();
    let profile: [u8; 16] = original
        .query_row(
            "SELECT token_scope FROM profile WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    // This opens the actual 0009 fixture through the real migration path.
    let app = open(&dir);
    let top = app
        .fixture_poll_page(CHAT, actor(2), OPEN + 1, None, 1)
        .unwrap();
    assert_eq!(top.viewer_role, FixtureRole::Member);
    assert_eq!(top.rows[0].question, "Existing roster decision");
    assert_eq!(top.rows[0].mode, FixturePollMode::Multiple);
    assert!(top.next.is_none());
    let view = app
        .fixture_poll(top.rows[0].scope, actor(2), OPEN + 1)
        .unwrap();
    assert_eq!(tally(&view), (2, 1, vec![1, 1]));
    assert_eq!(view.own_selection, [option(1), option(2)]);
    assert_eq!(view.revision.number(), 4);
    assert_eq!(app.profile, profile);
    assert_eq!(
        app.fixture_group(CHAT, actor(1)).unwrap().revision.number(),
        12
    );
    let draft = app.draft(CHAT).unwrap();
    assert_eq!(
        (
            draft.text.as_str(),
            draft.version.revision(),
            draft.reply_to
        ),
        ("Unsent fixture draft", 8, Some(33))
    );
    let receipts = app
        .fixture_receipts(crate::receipts::FixtureReceiptScope {
            conversation: CHAT,
            message: 33,
        })
        .unwrap();
    assert_eq!(receipts.counts().unwrap().read, 1);
    let found = app
        .search_messages(crate::SearchText {
            query: "Retained image",
            conversation: Some(CHAT),
            before: None,
            limit: 3,
        })
        .unwrap();
    assert_eq!(found.rows.len(), 1);
    assert_eq!(found.rows[0].id, 33);
    #[cfg(target_os = "linux")]
    {
        let image = found.rows[0].image.as_ref().unwrap();
        assert_eq!(image.id.to_string(), "3".repeat(64));
        assert_eq!(image.byte_size, 128);
    }
    assert_eq!(
        original
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        crate::SCHEMA
    );
    let corrupt_foreign_keys: i64 = original
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(corrupt_foreign_keys, 0);
    drop(app);
    assert_eq!(
        open(&dir)
            .fixture_poll(top.rows[0].scope, actor(2), OPEN + 1)
            .unwrap(),
        view
    );
}

#[test]
fn v10_poll_index_collision_keeps_v9_schema_and_fixture_contents() {
    let dir = tempfile::tempdir().unwrap();
    let path = seed_poll_index_v9(&dir, true);
    assert!(matches!(
        Store::open(&dir.path().join("profile")),
        Err(crate::Error::Sql(_))
    ));
    let db = Connection::open(path).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        9
    );
    assert_eq!(
        db.query_row(
            "SELECT sentinel FROM fixture_group_polls_conversation_desc",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        39
    );
    assert_eq!(
        db.query_row(
            "SELECT revision FROM conversation_drafts WHERE conversation_id=2",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        8
    );
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM fixture_poll_choices WHERE poll_id=17",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}

#[test]
fn v10_plan_uses_a_conversation_range_seek_with_10000_interleaved_polls() {
    let dir = tempfile::tempdir().unwrap();
    let path = seed_poll_index_v9(&dir, false);
    let db = Connection::open(path).unwrap();
    db.pragma_update(None, "foreign_keys", true).unwrap();
    db.execute_batch(
        "INSERT INTO conversations(id,label) VALUES(7,'Other fixture group');
         INSERT INTO fixture_groups(conversation_id,revision) VALUES(7,1);
         INSERT INTO fixture_group_members(conversation_id,actor,role) VALUES(7,1,2);
         WITH RECURSIVE numbers(id) AS (
             VALUES(100) UNION ALL SELECT id+1 FROM numbers WHERE id<10099
         )
         INSERT INTO fixture_group_polls(id,conversation_id,question,mode,created_ms,cutoff_ms,observed_ms)
          SELECT id, CASE WHEN id IN (260,7474,9988) THEN 2 ELSE 7 END,
                 'Synthetic listing only',0,5,50,5
          FROM numbers;",
    ).unwrap();
    drop(db);
    let store = open(&dir);
    let sql = format!("EXPLAIN QUERY PLAN {POLL_PAGE_SQL}");
    let mut query = store.conn.prepare(&sql).unwrap();
    let plan = query
        .query_map(params![CHAT, 9988, 3], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(plan.len(), 1);
    assert!(plan[0].starts_with(
        "SEARCH fixture_group_polls USING INDEX fixture_group_polls_conversation_desc"
    ));
    assert!(plan[0].contains("conversation_id=? AND id<?"), "{plan:?}");
    let page = store
        .fixture_poll_page(CHAT, actor(1), OPEN + 1, None, 2)
        .unwrap();
    assert_eq!(
        page.rows.iter().map(|r| r.scope.poll).collect::<Vec<_>>(),
        [9988, 7474]
    );
    let older = store
        .fixture_poll_page(CHAT, actor(1), OPEN + 1, page.next, 2)
        .unwrap();
    assert_eq!(
        older.rows.iter().map(|r| r.scope.poll).collect::<Vec<_>>(),
        [260, 17]
    );
    assert!(older.next.is_none());
}
