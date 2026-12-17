//! Parameterized single-owner local workspace. A caller must explicitly pass
//! an already keyed, validated writer. This actor neither opens paths nor
//! creates a provider connection, an unlocked pool, or a default account.

pub mod bridge;
mod handoff;

pub use handoff::AcceptedInboxPage;

use std::{error::Error, fmt};
use wasabi_domain::inbound::DirectRoute;

use crate::{
    desktop_draft::actor::DraftWriter,
    desktop_thread::{self, PageReply, PageRequest, SavedThreadVisit, VisitLife},
    inbound::InboundStore,
    outbox,
    saved_inbox::{
        self, SavedDirectChoice, SavedInboxCursor, SavedInboxError, SavedInboxPage, SavedInboxStore,
    },
    session::{LinkOwner, SessionGate},
};

mod draft;
pub mod enqueue;
pub mod pending_queue;

/// Implement only for the exact opened writer whose stored account and link
/// generation were both validated. Report actual stored identity; do not
/// manufacture an owner from the request. The production opener is separate.
pub trait LocalWorkspaceWriter: SavedInboxStore + InboundStore {
    fn exact_owner(&self) -> LinkOwner;

    /// Must perform the existing local outbox recovery on the same writer.
    /// This does not spawn effects, reconstruct a transport, or replay actions.
    fn recover_before_admit(&mut self) -> outbox::Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    WrongOwner,
    AlreadyOpen,
    RecoveryUnavailable,
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongOwner => "the opened local writer belongs to a different account or link",
            Self::AlreadyOpen => "close the current local vault before admitting another writer",
            Self::RecoveryUnavailable => "saved state could not be recovered",
        })
    }
}

impl Error for OpenError {}

/// The application actor holds only this same-incarnation lease, not a second
/// SavedThreadVisit. The native child consumes the sole visit by value.
#[derive(Clone)]
pub struct SelectionTicket(VisitLife);

pub struct MountedThread {
    original: SavedDirectChoice,
    ticket: SelectionTicket,
    visit: SavedThreadVisit,
}

impl MountedThread {
    /// Local UI projection only. A caller still supplies the original choice
    /// and validates its exact request before mounting the unique visit.
    pub fn scope(&self) -> Option<wasabi_domain::Scope> {
        (self.ticket.is_current() && self.visit.is_current()).then(|| self.visit.scope())
    }

    pub fn into_parts(self) -> (SelectionTicket, SavedThreadVisit) {
        (self.ticket, self.visit)
    }

    /// Use the original choice captured by this native open request, not
    /// another row from the same account. This never queries or writes the
    /// store. The actor still qualifies its current opaque mount separately.
    pub fn into_matching_choice(
        self,
        original: &SavedDirectChoice,
    ) -> Option<(SelectionTicket, SavedThreadVisit)> {
        if &self.original != original || !self.ticket.is_current() || !self.visit.is_current() {
            return None;
        }
        Some(self.into_parts())
    }
}

struct ActiveSelection {
    ticket: SelectionTicket,
    route: DirectRoute,
}

pub struct LocalWorkspace<W: LocalWorkspaceWriter> {
    selected: LinkOwner,
    session: SessionGate,
    writer: Option<outbox::Outbox<W>>,
    drafts: DraftWriter,
    mounted: Option<ActiveSelection>,
}

impl<W: LocalWorkspaceWriter> LocalWorkspace<W> {
    pub fn new(selected: LinkOwner) -> Self {
        Self {
            selected,
            session: SessionGate::new(selected),
            writer: None,
            drafts: DraftWriter::new(),
            mounted: None,
        }
    }

    /// Invoke only for an explicit unlock, after independent verified local
    /// key use by the composition root. Failure cannot unlock any existing
    /// view. Recovery is completed before minting the opened vault epoch.
    pub fn admit_opened(&mut self, mut opened: W) -> Result<(), OpenError> {
        if self.writer.is_some() {
            return Err(OpenError::AlreadyOpen);
        }
        if opened.exact_owner() != self.selected {
            return Err(OpenError::WrongOwner);
        }
        opened
            .recover_before_admit()
            .map_err(|_| OpenError::RecoveryUnavailable)?;
        if opened.exact_owner() != self.selected {
            return Err(OpenError::WrongOwner);
        }
        self.writer = Some(outbox::Outbox::new(opened));
        self.session.unlock();
        Ok(())
    }

    pub fn list_inbox(
        &mut self,
        previous: Option<&SavedInboxCursor>,
    ) -> saved_inbox::Result<SavedInboxPage> {
        let writer = self
            .writer
            .as_mut()
            .ok_or(SavedInboxError::StaleAuthority)?;
        saved_inbox::list_saved(writer.store_mut(), &self.session, previous)
    }

    /// Even a current *empty* page cannot cross into a different opened vault.
    /// The UI still owns any asynchronous request/order ticket within a view.
    pub fn accept_inbox(&self, page: &SavedInboxPage) -> bool {
        self.writer.is_some() && page.belongs_to(&self.session)
    }

    pub fn open_choice(
        &mut self,
        choice: &SavedDirectChoice,
    ) -> saved_inbox::Result<MountedThread> {
        let writer = self
            .writer
            .as_mut()
            .ok_or(SavedInboxError::StaleAuthority)?;
        let visit = saved_inbox::open_saved(writer.store_mut(), &self.session, choice)?;
        let ticket = SelectionTicket(visit.selection_life());
        let route = visit.selection_route();
        self.retire_current();
        // Absence of draft authority does not prevent a valid read-only mount.
        let _ = self
            .drafts
            .select_thread(&self.session, route, ticket.0.clone());
        self.mounted = Some(ActiveSelection {
            ticket: ticket.clone(),
            route,
        });
        Ok(MountedThread {
            original: choice.clone(),
            ticket,
            visit,
        })
    }

    /// Check the original actor after receiving a proposed view mount. The
    /// caller must also qualify its own UI request identity before mounting it.
    pub fn accepts_mount(&self, ticket: &SelectionTicket) -> bool {
        self.writer.is_some()
            && self
                .mounted
                .as_ref()
                .is_some_and(|active| active.ticket.0.same(&ticket.0) && active.ticket.0.live())
    }

    /// Actor-side native loader. Require both the currently selected lease and
    /// the actual PageRequest made by that exact unique visit. A mixed pair,
    /// superseded page, or lock reaches no writer and yields no PageReply.
    pub fn load_thread_page(
        &mut self,
        ticket: &SelectionTicket,
        request: PageRequest,
    ) -> Option<PageReply> {
        let current = self.mounted.as_ref()?;
        if !current.ticket.0.same(&ticket.0)
            || !current.ticket.0.owns_request(&request, current.route)
        {
            return None;
        }
        let writer = self.writer.as_mut()?;
        Some(desktop_thread::load_page(
            writer.store_mut(),
            &self.session,
            request,
        ))
    }

    /// A stale close cannot touch the new same-route incarnation.
    pub fn close_thread(&mut self, ticket: &SelectionTicket) -> bool {
        if !self
            .mounted
            .as_ref()
            .is_some_and(|mounted| mounted.ticket.0.same(&ticket.0))
        {
            return false;
        }
        self.retire_current();
        true
    }

    pub fn lock(&mut self) {
        self.retire_current();
        self.session.lock();
        self.writer = None;
    }

    fn retire_current(&mut self) {
        self.drafts.retire();
        if let Some(old) = self.mounted.take() {
            old.ticket.0.retire();
        }
    }
}

impl<W: LocalWorkspaceWriter> Drop for LocalWorkspace<W> {
    fn drop(&mut self) {
        self.lock();
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use wasabi_domain::{AccountId, ChatId, DirectText, LinkGeneration, Scope, inbound::AuthorId};

    use super::*;
    use crate::{
        desktop::DesktopAccount,
        desktop_thread::PageIntent,
        inbound::{
            self, Committed, CurrentWindow, EligibleText, LocalMessageId, ReceivedPage, ReceivedRow,
        },
        saved_inbox::{SavedListQuery, SavedRouteCheck, SavedRoutePage, StoredDirectRoute},
    };

    #[derive(Default)]
    struct Counts {
        recoveries: Cell<usize>,
        selects: Cell<usize>,
        reads: Cell<usize>,
        dropped: Cell<usize>,
    }

    struct Fixture {
        owner: LinkOwner,
        counts: Rc<Counts>,
        fail_recovery: bool,
        deny_second: Rc<Cell<bool>>,
        empty: bool,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.counts.dropped.set(self.counts.dropped.get() + 1);
        }
    }

    fn route(owner: LinkOwner, chat: u8) -> DirectRoute {
        DirectRoute::new(
            Scope {
                account: owner.account,
                generation: owner.generation,
                chat: ChatId::new([chat; 16]).unwrap(),
            },
            AuthorId::new([10; 16]).unwrap(),
            AuthorId::new([11; 16]).unwrap(),
        )
        .unwrap()
    }

    fn owner(account: u8, generation: u64) -> LinkOwner {
        LinkOwner {
            account: AccountId::new([account; 16]).unwrap(),
            generation: LinkGeneration::new(generation).unwrap(),
        }
    }

    impl LocalWorkspaceWriter for Fixture {
        fn exact_owner(&self) -> LinkOwner {
            self.owner
        }

        fn recover_before_admit(&mut self) -> outbox::Result<()> {
            self.counts.recoveries.set(self.counts.recoveries.get() + 1);
            if self.fail_recovery {
                Err(outbox::OutboxError::Unavailable)
            } else {
                Ok(())
            }
        }
    }

    impl SavedInboxStore for Fixture {
        fn list_saved(&mut self, query: SavedListQuery) -> saved_inbox::Result<SavedRoutePage> {
            assert!(query.owner() == self.owner);
            assert!(query.after().is_none());
            let rows = if self.empty {
                Vec::new()
            } else {
                [3, 4]
                    .into_iter()
                    .map(|chat| StoredDirectRoute {
                        route: route(self.owner, chat),
                        last_saved_ms: i64::from(chat),
                    })
                    .collect()
            };
            Ok(SavedRoutePage {
                rows,
                next_after: None,
            })
        }

        fn still_saved(&mut self, check: SavedRouteCheck) -> saved_inbox::Result<bool> {
            self.counts.selects.set(self.counts.selects.get() + 1);
            let first = route(self.owner, 3);
            let second = route(self.owner, 4);
            Ok(check.route() == first || check.route() == second && !self.deny_second.get())
        }
    }

    impl InboundStore for Fixture {
        fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
            unreachable!("local workspace never writes inbound messages")
        }

        fn read_current(&mut self, window: CurrentWindow) -> inbound::Result<ReceivedPage> {
            self.counts.reads.set(self.counts.reads.get() + 1);
            assert!(window.requires_saved_route());
            assert!(self.owner.owns(window.route().scope()));
            let scoped_chat = window.route().scope().chat.as_bytes()[0];
            Ok(ReceivedPage {
                rows: vec![ReceivedRow {
                    id: LocalMessageId::new(i64::from(scoped_chat)).unwrap(),
                    created_ms: i64::from(scoped_chat),
                    body: DirectText::new("synthetic workspace text".into()).unwrap(),
                }],
                older: None,
            })
        }
    }

    fn fixture(selected: LinkOwner) -> Fixture {
        Fixture {
            owner: selected,
            counts: Rc::default(),
            fail_recovery: false,
            deny_second: Rc::default(),
            empty: false,
        }
    }

    #[test]
    fn admission_is_explicit_exact_and_recovery_precedes_any_published_vault() {
        let selected = owner(1, 2);
        let mut workspace = LocalWorkspace::new(selected);
        assert!(matches!(
            workspace.list_inbox(None),
            Err(SavedInboxError::StaleAuthority)
        ));
        for wrong in [owner(1, 3), owner(2, 2)] {
            let candidate = fixture(wrong);
            let counts = candidate.counts.clone();
            assert_eq!(
                workspace.admit_opened(candidate),
                Err(OpenError::WrongOwner)
            );
            assert_eq!(counts.recoveries.get(), 0);
            assert_eq!(counts.dropped.get(), 1);
        }
        let mut failing = fixture(selected);
        let counts = failing.counts.clone();
        failing.fail_recovery = true;
        assert_eq!(
            workspace.admit_opened(failing),
            Err(OpenError::RecoveryUnavailable)
        );
        assert_eq!(counts.recoveries.get(), 1);
        assert_eq!(counts.dropped.get(), 1);
        assert!(matches!(
            workspace.list_inbox(None),
            Err(SavedInboxError::StaleAuthority)
        ));

        let mut qualified = fixture(selected);
        qualified.empty = true;
        let active = qualified.counts.clone();
        workspace.admit_opened(qualified).unwrap();
        let visible = workspace.list_inbox(None).unwrap();
        assert!(visible.rows().is_empty());
        assert!(workspace.accept_inbox(&visible));
        let displayed = DesktopAccount {
            account: selected.account,
            generation: selected.generation,
        };
        assert!(visible.matches_displayed(displayed));
        assert!(!visible.matches_displayed(DesktopAccount {
            generation: LinkGeneration::new(3).unwrap(),
            ..displayed
        }));
        let mut other_vault = LocalWorkspace::new(selected);
        other_vault.admit_opened(fixture(selected)).unwrap();
        assert!(!other_vault.accept_inbox(&visible));

        assert_eq!(
            workspace.admit_opened(fixture(selected)),
            Err(OpenError::AlreadyOpen)
        );
        assert_eq!(active.recoveries.get(), 1);
        workspace.lock();
        assert_eq!(active.dropped.get(), 1);
        workspace.admit_opened(fixture(selected)).unwrap();
        assert!(!workspace.accept_inbox(&visible));
        assert!(!visible.is_current());
        assert!(!visible.matches_displayed(displayed));
    }

    #[test]
    fn owned_empty_inbox_reply_requires_the_exact_actor_and_stays_live_only_in_that_vault() {
        let selected = owner(1, 2);
        let displayed = DesktopAccount {
            account: selected.account,
            generation: selected.generation,
        };
        let mut writer = fixture(selected);
        writer.empty = true;
        let mut workspace = LocalWorkspace::new(selected);
        workspace.admit_opened(writer).unwrap();

        let first = workspace.list_inbox(None).unwrap();
        let second = workspace.list_inbox(None).unwrap();
        let first = workspace.accept_inbox_owned(first).unwrap();
        let second = workspace.accept_inbox_owned(second).unwrap();
        assert!(first.same_origin(&second));
        assert!(first.matches_displayed(displayed));
        assert!(first.rows().is_empty() && first.next().is_none());

        let mut second_actor = LocalWorkspace::new(selected);
        let mut foreign_writer = fixture(selected);
        foreign_writer.empty = true;
        second_actor.admit_opened(foreign_writer).unwrap();
        let foreign = second_actor.list_inbox(None).unwrap();
        assert!(workspace.accept_inbox_owned(foreign).is_none());
        let foreign = second_actor.list_inbox(None).unwrap();
        let foreign = second_actor.accept_inbox_owned(foreign).unwrap();
        assert!(foreign.matches_displayed(displayed));
        assert!(!first.same_origin(&foreign));
        assert!(
            foreign
                .into_display(DesktopAccount {
                    generation: LinkGeneration::new(3).unwrap(),
                    ..displayed
                })
                .is_none()
        );

        assert!(second.into_display(displayed).is_some());
        workspace.lock();
        workspace.admit_opened(fixture(selected)).unwrap();
        let renewed = workspace.list_inbox(None).unwrap();
        let renewed = workspace.accept_inbox_owned(renewed).unwrap();
        assert!(!first.same_origin(&renewed));
        assert!(!first.is_current());
        assert!(first.rows().is_empty() && first.next().is_none());
        assert!(first.into_display(displayed).is_none());
    }

    #[test]
    fn bounded_bridge_admits_only_typed_single_writer_inbox_open_and_page_work() {
        use super::bridge::{PageResult, Step};
        use std::{
            future::Future,
            pin::Pin,
            task::{Context, Poll, Waker},
        };

        let selected = owner(1, 2);
        let writer = fixture(selected);
        let counts = writer.counts.clone();
        let mut workspace = LocalWorkspace::new(selected);
        workspace.admit_opened(writer).unwrap();
        let (front, mut worker) = bridge::bounded(workspace);
        let another_delegate = front.clone();
        let mut cx = Context::from_waker(Waker::noop());

        let mut first = front.list(None).unwrap();
        assert!(matches!(Pin::new(&mut first).poll(&mut cx), Poll::Pending));
        assert_eq!(worker.try_step(), Step::Ran);
        let Poll::Ready(Ok(Ok(inbox))) = Pin::new(&mut first).poll(&mut cx) else {
            panic!("an accepted inbox page must be returned")
        };
        let choice = inbox.rows()[0].choice().unwrap().clone();

        let mut open = another_delegate.open(choice.clone()).unwrap();
        assert_eq!(counts.selects.get(), 0);
        assert_eq!(worker.try_step(), Step::Ran);
        let Poll::Ready(Ok(Ok(mounted))) = Pin::new(&mut open).poll(&mut cx) else {
            panic!("the actor must return the original validated mount")
        };
        assert_eq!(mounted.scope(), Some(route(selected, 3).scope()));
        let (ticket, mut visit) = mounted.into_matching_choice(&choice).unwrap();
        let request = visit.request(PageIntent::Latest).unwrap();
        let mut read = front.read(ticket, request).unwrap();
        assert_eq!(counts.reads.get(), 0);
        assert_eq!(worker.try_step(), Step::Ran);
        let Poll::Ready(Ok(PageResult::Current(page))) = Pin::new(&mut read).poll(&mut cx) else {
            panic!("one exact page reply expected")
        };
        assert_eq!(visit.accept(page).unwrap().unwrap().rows[0].id.get(), 3);
        assert_eq!(counts.reads.get(), 1);
        assert_eq!(worker.try_step(), Step::Idle);
        drop(front);
        drop(another_delegate);
        assert_eq!(worker.try_step(), Step::Closed);
        assert!(!visit.is_current());
        assert_eq!(counts.dropped.get(), 1);
    }

    #[test]
    fn terminal_stop_wins_full_queue_retires_live_visit_and_closes_waiters_without_drain() {
        use super::bridge::{MAX_QUEUED, ReplyClosed, Step, SubmitError};
        use std::{
            future::Future,
            pin::Pin,
            task::{Context, Poll, Waker},
        };

        let selected = owner(1, 2);
        let writer = fixture(selected);
        let counts = writer.counts.clone();
        let mut workspace = LocalWorkspace::new(selected);
        workspace.admit_opened(writer).unwrap();
        let page = workspace.list_inbox(None).unwrap();
        let choice = page.rows()[0].choice().unwrap().clone();
        let (_, mounted) = workspace.open_choice(&choice).unwrap().into_parts();
        assert!(mounted.is_current());
        let (front, mut worker, stop) = bridge::bounded_with_stop(workspace);

        let mut queued = (0..MAX_QUEUED)
            .map(|_| front.open(choice.clone()).unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(front.open(choice), Err(SubmitError::Busy)));
        stop.request_stop();
        assert!(matches!(front.list(None), Err(SubmitError::Closed)));
        assert_eq!(worker.wait_step(), Step::Closed);
        assert_eq!(counts.selects.get(), 1);
        assert_eq!(counts.dropped.get(), 1);
        assert!(!mounted.is_current());
        assert!(!page.is_current());

        let mut cx = Context::from_waker(Waker::noop());
        for request in &mut queued {
            assert!(matches!(
                Pin::new(request).poll(&mut cx),
                Poll::Ready(Err(ReplyClosed))
            ));
        }
    }

    #[test]
    fn bounded_bridge_reports_backpressure_skips_cancelled_commands_and_closes_queued_waiters() {
        use super::bridge::{MAX_QUEUED, ReplyClosed, Step, SubmitError};
        use std::{
            future::Future,
            pin::Pin,
            task::{Context, Poll, Waker},
        };

        let selected = owner(1, 2);
        let writer = fixture(selected);
        let counts = writer.counts.clone();
        let mut workspace = LocalWorkspace::new(selected);
        workspace.admit_opened(writer).unwrap();
        let choice = workspace.list_inbox(None).unwrap().rows()[0]
            .choice()
            .unwrap()
            .clone();
        let (front, mut worker) = bridge::bounded(workspace);
        let cancelled = front.open(choice.clone()).unwrap();
        let mut queued = (1..MAX_QUEUED)
            .map(|_| front.open(choice.clone()).unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(front.open(choice), Err(SubmitError::Busy)));
        drop(cancelled);
        assert_eq!(worker.try_step(), Step::Cancelled);
        assert_eq!(counts.selects.get(), 0);
        worker.shutdown();
        assert_eq!(counts.dropped.get(), 1);
        assert_eq!(counts.selects.get(), 0);
        let mut cx = Context::from_waker(Waker::noop());
        for request in &mut queued {
            assert!(matches!(
                Pin::new(request).poll(&mut cx),
                Poll::Ready(Err(ReplyClosed))
            ));
        }
        assert!(matches!(front.list(None), Err(SubmitError::Closed)));
    }

    #[test]
    fn native_open_receipt_cannot_be_consumed_for_a_different_live_same_account_choice() {
        let selected = owner(1, 2);
        let writer = fixture(selected);
        let counts = writer.counts.clone();
        let mut workspace = LocalWorkspace::new(selected);
        workspace.admit_opened(writer).unwrap();
        let page = workspace.list_inbox(None).unwrap();
        let home = page.rows()[0].choice().unwrap();
        let other = page.rows()[1].choice().unwrap();

        assert_ne!(home, other);
        let mounted = workspace.open_choice(home).unwrap();
        assert!(mounted.into_matching_choice(other).is_none());
        assert_eq!(counts.selects.get(), 1);
        assert_eq!(counts.reads.get(), 0);

        let mounted = workspace.open_choice(home).unwrap();
        let (ticket, visit) = mounted.into_matching_choice(home).unwrap();
        assert!(workspace.accepts_mount(&ticket));
        assert_eq!(visit.scope(), route(selected, 3).scope());
        workspace.lock();
        assert!(!visit.is_current());
    }

    #[test]
    fn same_route_replacement_retires_the_old_visit_and_late_result() {
        let selected = owner(1, 2);
        let writer = fixture(selected);
        let counts = writer.counts.clone();
        let mut workspace = LocalWorkspace::new(selected);
        workspace.admit_opened(writer).unwrap();
        let page = workspace.list_inbox(None).unwrap();
        let choice = page.rows()[0].choice().unwrap();
        let (first_ticket, mut first) = workspace.open_choice(choice).unwrap().into_parts();
        let request = first.request(PageIntent::Latest).unwrap();
        let ready = workspace.load_thread_page(&first_ticket, request).unwrap();

        let (next_ticket, mut next) = workspace.open_choice(choice).unwrap().into_parts();
        assert_eq!(first.scope(), next.scope());
        assert!(!first.is_current());
        assert!(!workspace.accepts_mount(&first_ticket));
        assert!(!first_ticket.is_current());
        assert!(workspace.accepts_mount(&next_ticket));
        assert!(next_ticket.is_current());
        assert!(!workspace.close_thread(&first_ticket));
        let current = next.request(PageIntent::Latest).unwrap();
        assert!(next.accept(ready).is_none());
        assert!(next.request(PageIntent::Latest).is_none()); // late reply didn't clear next's own slot
        let reply = workspace.load_thread_page(&next_ticket, current).unwrap();
        assert_eq!(next.accept(reply).unwrap().unwrap().rows[0].id.get(), 3);
        assert_eq!(counts.reads.get(), 2);
        assert!(workspace.close_thread(&next_ticket));
        assert!(!next.is_current());
    }

    #[test]
    fn failed_selection_keeps_the_mount_and_mixed_tickets_and_lock_do_not_expose_a_page() {
        let selected = owner(1, 2);
        let writer = fixture(selected);
        let counts = writer.counts.clone();
        let deny_second = writer.deny_second.clone();
        let mut workspace = LocalWorkspace::new(selected);
        workspace.admit_opened(writer).unwrap();
        let page = workspace.list_inbox(None).unwrap();
        let choice_a = page.rows()[0].choice().unwrap();
        let choice_b = page.rows()[1].choice().unwrap();
        let (first_ticket, mut first) = workspace.open_choice(choice_a).unwrap().into_parts();
        let pending = first.request(PageIntent::Latest).unwrap();
        deny_second.set(true);
        assert!(matches!(
            workspace.open_choice(choice_b),
            Err(SavedInboxError::RouteNotSaved)
        ));
        assert!(first.is_current());
        deny_second.set(false);
        let (next_ticket, mut next) = workspace.open_choice(choice_b).unwrap().into_parts();
        assert!(!first.is_current());
        assert!(workspace.load_thread_page(&next_ticket, pending).is_none());
        assert_eq!(counts.reads.get(), 0);
        assert!(!workspace.close_thread(&first_ticket));

        let request = next.request(PageIntent::Latest).unwrap();
        let ready = workspace.load_thread_page(&next_ticket, request).unwrap();
        assert_eq!(counts.reads.get(), 1);
        workspace.lock();
        assert!(next.accept(ready).is_none());
        assert!(!next.is_current());
        assert!(!workspace.accept_inbox(&page));
        assert_eq!(counts.dropped.get(), 1);
    }
}
