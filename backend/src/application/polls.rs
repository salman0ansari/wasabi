//! Bounded nonblocking tickets for local fixture polls. Accepted work runs
//! even if a response is dropped. Never automatically retry a lost create.
use std::{cell::Cell, fmt};

use super::{Command, Error, LocalApplication, Reply, Ticket};
use crate::{
    ConversationId, Store,
    group_polls::{
        FixtureBallotRevision, FixtureOptionId, FixturePollClose, FixturePollCursor,
        FixturePollError, FixturePollMode, FixturePollPage, FixturePollScope, FixturePollView,
        FixtureVoteOutcome, MAX_FIXTURE_POLL_PAGE, NewFixturePoll,
    },
    groups::FixtureActorId,
};

// Queue copy budget, not the Store's semantic validation. A valid request's
// question and eight largest valid options use at most 1008 UTF-8 bytes.
const MAX_REQUEST_TEXT: usize = 1024;
const MAX_REQUEST_ITEMS: usize = 8;

type FixtureResult<T> = std::result::Result<T, FixturePollError>;
type Result<T> = std::result::Result<T, FixturePollApplicationError>;

#[derive(Debug)]
pub enum FixturePollApplicationError {
    ResponseConsumed,
    Worker(Error),
    Fixture(FixturePollError),
}
impl fmt::Display for FixturePollApplicationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ResponseConsumed => f.write_str("The fixture poll response was already consumed"),
            Self::Worker(e) => fmt::Display::fmt(e, f),
            Self::Fixture(e) => fmt::Display::fmt(e, f),
        }
    }
}
impl std::error::Error for FixturePollApplicationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ResponseConsumed => None,
            Self::Worker(e) => Some(e),
            Self::Fixture(e) => Some(e),
        }
    }
}

/// A one-shot response. Authoritative fixture status is separate from
/// submission/worker failures. Polling a pending or consumed ticket is inert.
pub struct FixturePollTicket<T> {
    ticket: Ticket<FixtureResult<T>>,
    consumed: Cell<bool>,
}
impl<T> FixturePollTicket<T> {
    pub fn poll(&self) -> Option<Result<T>> {
        if self.consumed.get() {
            return None;
        }
        let response = self.ticket.poll()?;
        self.consumed.set(true);
        Some(flatten(response))
    }
    /// Blocking; command-line and tests only, not the frame loop.
    pub fn wait(self) -> Result<T> {
        if self.consumed.get() {
            return Err(FixturePollApplicationError::ResponseConsumed);
        }
        flatten(self.ticket.wait())
    }
}
fn flatten<T>(value: super::Result<FixtureResult<T>>) -> Result<T> {
    value
        .map_err(FixturePollApplicationError::Worker)?
        .map_err(FixturePollApplicationError::Fixture)
}

pub(super) struct OwnedPoll {
    conversation: ConversationId,
    question: String,
    options: Vec<String>,
    mode: FixturePollMode,
    now_ms: i64,
    cutoff_ms: i64,
}

pub(super) enum Request {
    Create(
        FixtureActorId,
        OwnedPoll,
        Reply<FixtureResult<FixturePollScope>>,
    ),
    Page(
        ConversationId,
        FixtureActorId,
        i64,
        Option<FixturePollCursor>,
        usize,
        Reply<FixtureResult<FixturePollPage>>,
    ),
    View(
        FixturePollScope,
        FixtureActorId,
        i64,
        Reply<FixtureResult<FixturePollView>>,
    ),
    Vote(
        FixtureActorId,
        FixtureBallotRevision,
        Vec<FixtureOptionId>,
        i64,
        Reply<FixtureResult<FixtureVoteOutcome>>,
    ),
    Close(
        FixturePollScope,
        FixtureActorId,
        i64,
        Reply<FixtureResult<FixturePollClose>>,
    ),
}
impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Create(actor, poll, reply) => {
                let options: Vec<_> = poll.options.iter().map(String::as_str).collect();
                let _ = reply.send(Ok(store.create_fixture_poll(
                    actor,
                    NewFixturePoll {
                        conversation: poll.conversation,
                        question: &poll.question,
                        options: &options,
                        mode: poll.mode,
                        now_ms: poll.now_ms,
                        cutoff_ms: poll.cutoff_ms,
                    },
                )));
            }
            Self::Page(group, actor, now, after, limit, reply) => {
                let _ = reply.send(Ok(store.fixture_poll_page(group, actor, now, after, limit)));
            }
            Self::View(scope, actor, now, reply) => {
                let _ = reply.send(Ok(store.fixture_poll(scope, actor, now)));
            }
            Self::Vote(actor, version, choices, now, reply) => {
                let _ = reply.send(Ok(
                    store.cast_fixture_poll_vote(actor, version, &choices, now)
                ));
            }
            Self::Close(scope, actor, now, reply) => {
                let _ = reply.send(Ok(store.close_fixture_poll(scope, actor, now)));
            }
        }
    }
}

impl LocalApplication {
    pub fn create_fixture_poll(
        &self,
        actor: FixtureActorId,
        poll: NewFixturePoll<'_>,
    ) -> Result<FixturePollTicket<FixturePollScope>> {
        use FixturePollApplicationError::Fixture;
        if poll.question.len() > MAX_REQUEST_TEXT {
            return Err(Fixture(FixturePollError::InvalidQuestion));
        }
        if poll.options.len() > MAX_REQUEST_ITEMS
            || !poll
                .options
                .iter()
                .try_fold(poll.question.len(), |size, label| {
                    size.checked_add(label.len())
                })
                .is_some_and(|size| size <= MAX_REQUEST_TEXT)
        {
            return Err(Fixture(FixturePollError::InvalidOptions));
        }
        self.submit_poll(|reply| {
            Request::Create(
                actor,
                OwnedPoll {
                    conversation: poll.conversation,
                    question: poll.question.into(),
                    options: poll.options.iter().map(|s| (*s).into()).collect(),
                    mode: poll.mode,
                    now_ms: poll.now_ms,
                    cutoff_ms: poll.cutoff_ms,
                },
                reply,
            )
        })
    }
    pub fn fixture_poll_page(
        &self,
        group: ConversationId,
        actor: FixtureActorId,
        now: i64,
        after: Option<FixturePollCursor>,
        limit: usize,
    ) -> Result<FixturePollTicket<FixturePollPage>> {
        if !(1..=MAX_FIXTURE_POLL_PAGE).contains(&limit) {
            return Err(FixturePollApplicationError::Fixture(
                FixturePollError::InvalidPage,
            ));
        }
        self.submit_poll(|reply| Request::Page(group, actor, now, after, limit, reply))
    }
    pub fn fixture_poll(
        &self,
        scope: FixturePollScope,
        actor: FixtureActorId,
        now: i64,
    ) -> Result<FixturePollTicket<FixturePollView>> {
        self.submit_poll(|reply| Request::View(scope, actor, now, reply))
    }
    pub fn cast_fixture_poll_vote(
        &self,
        actor: FixtureActorId,
        expected: FixtureBallotRevision,
        choices: &[FixtureOptionId],
        now: i64,
    ) -> Result<FixturePollTicket<FixtureVoteOutcome>> {
        if choices.len() > MAX_REQUEST_ITEMS {
            return Err(FixturePollApplicationError::Fixture(
                FixturePollError::InvalidSelection,
            ));
        }
        self.submit_poll(|reply| Request::Vote(actor, expected, choices.to_vec(), now, reply))
    }
    pub fn close_fixture_poll(
        &self,
        scope: FixturePollScope,
        actor: FixtureActorId,
        now: i64,
    ) -> Result<FixturePollTicket<FixturePollClose>> {
        self.submit_poll(|reply| Request::Close(scope, actor, now, reply))
    }
    fn submit_poll<T>(
        &self,
        make: impl FnOnce(Reply<FixtureResult<T>>) -> Request,
    ) -> Result<FixturePollTicket<T>> {
        self.submit(|reply| Command::Polls(make(reply)))
            .map(|ticket| FixturePollTicket {
                ticket,
                consumed: Cell::new(false),
            })
            .map_err(FixturePollApplicationError::Worker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{application::CAPACITY, groups::FixtureGroupChange};
    use std::{
        path::PathBuf,
        sync::mpsc::{SyncSender, sync_channel},
        time::Duration,
    };
    const OPEN: i64 = 5;
    const END: i64 = 50;
    fn actor(slot: u32) -> FixtureActorId {
        FixtureActorId::new(slot).unwrap()
    }
    fn option(n: u8) -> FixtureOptionId {
        FixtureOptionId::new(n).unwrap()
    }
    fn spec() -> NewFixturePoll<'static> {
        NewFixturePoll {
            conversation: 1,
            question: "Fixture",
            options: &["One", "Two"],
            mode: FixturePollMode::Single,
            now_ms: OPEN,
            cutoff_ms: END,
        }
    }
    fn setup(root: &tempfile::TempDir) -> (PathBuf, LocalApplication, FixturePollScope) {
        let path = root.path().join("fixture");
        let mut store = Store::open(&path).unwrap();
        let rev = store
            .create_fixture_group(1, "Fixture group", actor(1))
            .unwrap();
        store
            .change_fixture_group(actor(1), rev, FixtureGroupChange::Add(actor(2)))
            .unwrap();
        drop(store);
        let app = LocalApplication::start(path.clone()).unwrap();
        let poll = app
            .create_fixture_poll(actor(1), spec())
            .unwrap()
            .wait()
            .unwrap();
        (path, app, poll)
    }
    fn pause(app: &LocalApplication) -> SyncSender<()> {
        let (resume, held) = sync_channel(1);
        let (started, reached) = sync_channel(1);
        assert!(
            app.commands
                .as_ref()
                .unwrap()
                .try_send(Command::Hold(held, started))
                .is_ok()
        );
        reached.recv_timeout(Duration::from_secs(3)).unwrap();
        resume
    }
    #[test]
    fn bounded_nonblocking_queue_prechecks_copies_and_replies_are_one_shot() {
        use FixturePollApplicationError::{Fixture, ResponseConsumed, Worker};
        let root = tempfile::tempdir().unwrap();
        let (_, app, poll) = setup(&root);
        let rev = app
            .fixture_poll(poll, actor(2), OPEN)
            .unwrap()
            .wait()
            .unwrap()
            .revision;
        let release = pause(&app);
        let queued: Vec<_> = (0..CAPACITY)
            .map(|_| app.fixture_poll(poll, actor(2), OPEN).unwrap())
            .collect();
        assert!(queued.iter().all(|ticket| ticket.poll().is_none()));
        assert!(matches!(
            app.create_fixture_poll(actor(1), spec()),
            Err(Worker(Error::QueueFull))
        ));
        assert!(matches!(
            app.create_fixture_poll(
                actor(1),
                NewFixturePoll {
                    question: &"x".repeat(1025),
                    ..spec()
                }
            ),
            Err(Fixture(FixturePollError::InvalidQuestion))
        ));
        assert!(matches!(
            app.create_fixture_poll(
                actor(1),
                NewFixturePoll {
                    options: &["x"; 9],
                    ..spec()
                }
            ),
            Err(Fixture(FixturePollError::InvalidOptions))
        ));
        assert!(matches!(
            app.cast_fixture_poll_vote(actor(2), rev, &[option(1); 9], OPEN),
            Err(Fixture(FixturePollError::InvalidSelection))
        ));
        release.send(()).unwrap();
        app.close().unwrap();
        for response in queued {
            assert_eq!(response.poll().unwrap().unwrap().voters, 0);
            assert!(response.poll().is_none());
            assert!(matches!(response.wait(), Err(ResponseConsumed)));
        }
    }
    #[test]
    fn fixture_denials_stale_and_close_are_typed_and_not_retried() {
        use FixturePollApplicationError::Fixture;
        let root = tempfile::tempdir().unwrap();
        let (_, app, poll) = setup(&root);
        assert!(matches!(
            app.fixture_poll(poll, actor(3), OPEN).unwrap().wait(),
            Err(Fixture(FixturePollError::NotAccessible))
        ));
        let rev = app
            .fixture_poll(poll, actor(2), OPEN)
            .unwrap()
            .wait()
            .unwrap()
            .revision;
        let applied = app
            .cast_fixture_poll_vote(actor(2), rev, &[option(1)], OPEN)
            .unwrap();
        let stale = app
            .cast_fixture_poll_vote(actor(2), rev, &[option(2)], OPEN)
            .unwrap();
        let close = app.close_fixture_poll(poll, actor(1), OPEN).unwrap();
        assert!(matches!(
            applied.wait(),
            Ok(FixtureVoteOutcome::Replaced(_))
        ));
        assert!(matches!(
            stale.wait(),
            Err(Fixture(FixturePollError::StaleBallot))
        ));
        assert_eq!(close.wait().unwrap(), FixturePollClose::Closed);
        assert_eq!(
            app.fixture_poll(poll, actor(2), OPEN)
                .unwrap()
                .wait()
                .unwrap()
                .own_selection,
            [option(1)]
        );
    }
    #[test]
    fn fixture_poll_pages_share_queue_limits_and_recheck_membership_when_served() {
        use FixturePollApplicationError::{Fixture, Worker};
        let root = tempfile::tempdir().unwrap();
        let (path, app, first) = setup(&root);
        let second = app
            .create_fixture_poll(actor(1), spec())
            .unwrap()
            .wait()
            .unwrap();
        let page = app
            .fixture_poll_page(1, actor(2), OPEN, None, 1)
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(page.rows[0].scope, second);
        let cursor = page.next.unwrap();

        let release = pause(&app);
        let reads: Vec<_> = (0..CAPACITY)
            .map(|_| {
                app.fixture_poll_page(1, actor(2), OPEN, Some(cursor), 1)
                    .unwrap()
            })
            .collect();
        assert!(reads.iter().all(|r| r.poll().is_none()));
        assert!(matches!(
            app.fixture_poll_page(1, actor(2), OPEN, None, MAX_FIXTURE_POLL_PAGE + 1),
            Err(Fixture(FixturePollError::InvalidPage))
        ));
        assert!(matches!(
            app.fixture_poll_page(1, actor(2), OPEN, None, 1),
            Err(Worker(Error::QueueFull))
        ));
        let mut external = Store::open(&path).unwrap();
        let rev = external.fixture_group(1, actor(1)).unwrap().revision;
        external
            .change_fixture_group(actor(1), rev, FixtureGroupChange::Remove(actor(2)))
            .unwrap();
        release.send(()).unwrap();
        app.close().unwrap();
        assert!(
            reads
                .into_iter()
                .all(|read| matches!(read.wait(), Err(Fixture(FixturePollError::NotAccessible))))
        );

        let app = LocalApplication::start(path).unwrap();
        let owner = app
            .fixture_poll_page(1, actor(1), OPEN, None, 2)
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(
            owner.rows.iter().map(|r| r.scope).collect::<Vec<_>>(),
            [second, first]
        );
    }

    #[test]
    fn shutdown_drains_a_dropped_vote_and_explicit_cutoff_seal() {
        let root = tempfile::tempdir().unwrap();
        let (path, app, poll) = setup(&root);
        let rev = app
            .fixture_poll(poll, actor(2), OPEN)
            .unwrap()
            .wait()
            .unwrap()
            .revision;
        let release = pause(&app);
        drop(
            app.cast_fixture_poll_vote(actor(2), rev, &[option(2)], OPEN)
                .unwrap(),
        );
        let sealed = app.close_fixture_poll(poll, actor(1), END).unwrap();
        release.send(()).unwrap();
        app.close().unwrap();
        assert_eq!(sealed.wait().unwrap(), FixturePollClose::CutoffSealed);
        let app = LocalApplication::start(path).unwrap();
        let view = app
            .fixture_poll(poll, actor(2), END)
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(view.own_selection, [option(2)]);
        assert_eq!(view.state, crate::group_polls::FixturePollState::Expired);
        assert!(matches!(
            app.cast_fixture_poll_vote(actor(2), rev, &[option(1)], END - 1)
                .unwrap()
                .wait(),
            Err(FixturePollApplicationError::Fixture(
                FixturePollError::InvalidTime
            ))
        ));
    }
}
