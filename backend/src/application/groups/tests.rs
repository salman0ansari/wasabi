use super::*;
use crate::{
    application::CAPACITY,
    group_polls::{FixtureOptionId, FixturePollMode, FixtureVoteOutcome, NewFixturePoll},
    groups::{FixtureGroupChange as Op, FixtureRole},
};
use std::{
    path::PathBuf,
    sync::mpsc::{SyncSender, sync_channel},
    time::Duration,
};

const CHAT: ConversationId = 5;
fn actor(slot: u32) -> FixtureActorId {
    FixtureActorId::new(slot).unwrap()
}
fn start(root: &tempfile::TempDir) -> (PathBuf, LocalApplication) {
    let path = root.path().join("groups");
    let app = LocalApplication::start(path.clone()).unwrap();
    (path, app)
}
fn create(app: &LocalApplication) -> FixtureGroupRevision {
    app.create_fixture_group(CHAT, "Fixture group", actor(1))
        .unwrap()
        .wait()
        .unwrap()
}
fn applied(result: Result<FixtureGroupUpdate>) -> FixtureGroupRevision {
    let FixtureGroupUpdate::Applied(rev) = result.unwrap() else {
        panic!("expected accepted fixture mutation");
    };
    rev
}
fn roster(group: &FixtureGroup) -> Vec<(u32, FixtureRole)> {
    group
        .members
        .iter()
        .map(|m| (m.actor.get(), m.role))
        .collect()
}
fn hold(app: &LocalApplication) -> SyncSender<()> {
    let (resume, waiting) = sync_channel(1);
    let (started, reached) = sync_channel(1);
    assert!(
        app.commands
            .as_ref()
            .unwrap()
            .try_send(Command::Hold(waiting, started))
            .is_ok()
    );
    reached.recv_timeout(Duration::from_secs(3)).unwrap();
    resume
}

#[test]
fn authorized_refresh_reads_current_revision_without_replaying_a_stale_change() {
    use FixtureGroupApplicationError::Fixture;
    use FixtureGroupError::{Forbidden, NotAccessible, StaleRevision};
    use FixtureRole::{Admin, Member, Owner};
    let root = tempfile::tempdir().unwrap();
    let (path, app) = start(&root);
    let first = create(&app);
    assert_eq!(first.number(), 1);
    assert!(matches!(
        app.fixture_group(CHAT, actor(2)).unwrap().wait(),
        Err(Fixture(NotAccessible))
    ));
    let accepted = app
        .change_fixture_group(actor(1), first, Op::Add(actor(2)))
        .unwrap();
    let stale = app
        .change_fixture_group(actor(1), first, Op::Add(actor(3)))
        .unwrap();
    let second = applied(accepted.wait());
    assert!(matches!(stale.wait(), Err(Fixture(StaleRevision))));
    assert!(matches!(
        app.fixture_group(CHAT, actor(3)).unwrap().wait(),
        Err(Fixture(NotAccessible))
    ));
    let view = app.fixture_group(CHAT, actor(2)).unwrap().wait().unwrap();
    assert_eq!(view.revision, second);
    assert_eq!(roster(&view), [(1, Owner), (2, Member)]);
    assert!(matches!(
        app.change_fixture_group(actor(2), view.revision, Op::Add(actor(3)))
            .unwrap()
            .wait(),
        Err(Fixture(Forbidden))
    ));
    let third = applied(
        app.change_fixture_group(
            actor(1),
            view.revision,
            Op::SetRole {
                member: actor(2),
                role: Admin,
            },
        )
        .unwrap()
        .wait(),
    );
    let fourth = applied(
        app.change_fixture_group(actor(2), third, Op::Add(actor(3)))
            .unwrap()
            .wait(),
    );
    assert!(matches!(
        app.change_fixture_group(
            actor(2),
            fourth,
            Op::SetRole {
                member: actor(3),
                role: Admin
            }
        )
        .unwrap()
        .wait(),
        Err(Fixture(Forbidden))
    ));
    app.close().unwrap();
    let app = LocalApplication::start(path).unwrap();
    let view = app.fixture_group(CHAT, actor(3)).unwrap().wait().unwrap();
    assert_eq!(view.revision, fourth);
    assert_eq!(roster(&view), [(1, Owner), (2, Admin), (3, Member)]);
    let fifth = applied(
        app.change_fixture_group(
            actor(1),
            view.revision,
            Op::SetRole {
                member: actor(2),
                role: Member,
            },
        )
        .unwrap()
        .wait(),
    );
    assert!(matches!(
        app.change_fixture_group(actor(2), fifth, Op::Remove(actor(3)))
            .unwrap()
            .wait(),
        Err(Fixture(Forbidden))
    ));
    applied(
        app.change_fixture_group(actor(1), fifth, Op::Remove(actor(3)))
            .unwrap()
            .wait(),
    );
    assert!(matches!(
        app.fixture_group(CHAT, actor(3)).unwrap().wait(),
        Err(Fixture(NotAccessible))
    ));
}

#[test]
fn saturated_worker_rejects_new_requests_and_each_ready_roster_is_read_once() {
    use FixtureGroupApplicationError::{Fixture, ResponseConsumed, Worker};
    let root = tempfile::tempdir().unwrap();
    let (_, app) = start(&root);
    create(&app);
    let resume = hold(&app);
    let replies: Vec<_> = (0..CAPACITY)
        .map(|_| app.fixture_group(CHAT, actor(1)).unwrap())
        .collect();
    assert!(replies.iter().all(|ticket| ticket.poll().is_none()));
    assert!(matches!(
        app.create_fixture_group(CHAT + 1, "Valid fixture", actor(1)),
        Err(Worker(Error::QueueFull))
    ));
    assert!(matches!(
        app.create_fixture_group(CHAT + 1, &"é".repeat(81), actor(1)),
        Err(Fixture(FixtureGroupError::InvalidLabel))
    ));
    resume.send(()).unwrap();
    app.close().unwrap();
    for response in replies {
        assert_eq!(response.poll().unwrap().unwrap().members.len(), 1);
        assert!(response.poll().is_none());
        assert!(matches!(response.wait(), Err(ResponseConsumed)));
    }
}

#[test]
fn accepted_change_drains_on_close_even_if_ticket_is_dropped() {
    let root = tempfile::tempdir().unwrap();
    let (path, app) = start(&root);
    let rev = create(&app);
    let resume = hold(&app);
    drop(
        app.change_fixture_group(actor(1), rev, Op::Add(actor(2)))
            .unwrap(),
    );
    let read = app.fixture_group(CHAT, actor(2)).unwrap();
    assert!(read.poll().is_none());
    resume.send(()).unwrap();
    app.close().unwrap();
    let committed = read.wait().unwrap();
    assert_eq!(committed.revision.number(), 2);
    let next = LocalApplication::start(path).unwrap();
    assert_eq!(
        next.fixture_group(CHAT, actor(2)).unwrap().wait().unwrap(),
        committed
    );
    assert_eq!(
        next.change_fixture_group(actor(1), committed.revision, Op::Add(actor(2)))
            .unwrap()
            .wait()
            .unwrap(),
        FixtureGroupUpdate::Unchanged(committed.revision)
    );
}

#[test]
fn group_and_poll_commands_share_one_ordered_store_without_privilege_invention() {
    let root = tempfile::tempdir().unwrap();
    let (_, app) = start(&root);
    let rev = create(&app);
    let queued = app
        .change_fixture_group(actor(1), rev, Op::Add(actor(2)))
        .unwrap();
    let poll = app
        .create_fixture_poll(
            actor(1),
            NewFixturePoll {
                conversation: CHAT,
                question: "Synthetic poll",
                options: &["One", "Two"],
                mode: FixturePollMode::Single,
                now_ms: 5,
                cutoff_ms: 20,
            },
        )
        .unwrap()
        .wait()
        .unwrap();
    let revision = applied(queued.wait());
    let view = app.fixture_poll(poll, actor(2), 5).unwrap().wait().unwrap();
    assert_eq!((view.enrolled, view.voters), (2, 0));
    assert!(matches!(
        app.cast_fixture_poll_vote(
            actor(2),
            view.revision,
            &[FixtureOptionId::new(1).unwrap()],
            5
        )
        .unwrap()
        .wait(),
        Ok(FixtureVoteOutcome::Replaced(_))
    ));
    applied(
        app.change_fixture_group(actor(1), revision, Op::Remove(actor(2)))
            .unwrap()
            .wait(),
    );
    let view = app.fixture_poll(poll, actor(1), 5).unwrap().wait().unwrap();
    assert_eq!((view.enrolled, view.voters), (1, 0));
}
