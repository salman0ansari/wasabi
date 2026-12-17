//! Bounded transport for local saved Inbox commands. Submission never touches
//! the store. The caller schedules the single, already selected writer pump;
//! this module starts no worker, runtime, account, file or provider connection.

mod drafts;
mod pending_queue;
mod reviewed_queue;

pub use drafts::{DraftRequests, bounded_with_drafts};
pub use pending_queue::{
    PendingQueueBridge, PendingQueueRequests, bounded_with_stop_drafts_queue_and_pending,
};
pub use reviewed_queue::{QueueRequests, ReviewedDraftReply, bounded_with_stop_drafts_and_queue};

use std::{
    error::Error,
    fmt,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel},
    },
    task::{Context, Poll, Waker},
};

use wasabi_domain::{DirectText, DraftRevision};

use crate::{
    desktop_draft::{SaveDraft, SaveDraftReply, actor::DraftPrefill},
    desktop_thread::{PageReply, PageRequest},
    outbox,
    saved_inbox::{self, SavedDirectChoice, SavedInboxCursor, SavedInboxError},
};

use super::{
    AcceptedInboxPage, LocalWorkspace, LocalWorkspaceWriter, MountedThread, SelectionTicket,
    enqueue::{DraftQueueReview, QueueReceipt},
    pending_queue::{CancelledLocal, QueueChoice, QueueCursor, QueuedPage},
};

/// Buffered items only: one additional operation can already be executing on
/// the writer, and accepted responses are later owned by the caller.
pub const MAX_QUEUED: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitError {
    Busy,
    Closed,
}

impl fmt::Display for SubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "the local workspace already has pending requests",
            Self::Closed => "the local workspace is closed",
        })
    }
}

impl Error for SubmitError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplyClosed;

impl fmt::Display for ReplyClosed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the local workspace reply closed")
    }
}

impl Error for ReplyClosed {}

pub enum PageResult {
    Current(PageReply),
    StaleSelection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Ran,
    Cancelled,
    Idle,
    Closed,
}

/// One inbox/page reader may await its own reply without polling the writer.
/// Dropping a pending result before the pump starts that operation cancels
/// it. If the writer already began, an operation may settle normally; its
/// response is discarded and the UI still checks its exact request/mount.
#[must_use = "dropping the pending reply cancels any not-yet-started request"]
pub struct Pending<T> {
    state: Arc<Mutex<ReplyState<T>>>,
}

enum ReplyState<T> {
    Waiting(Option<Waker>),
    Ready(T),
    Closed,
}

struct Complete<T> {
    state: Arc<Mutex<ReplyState<T>>>,
}

impl<T> Future for Pending<T> {
    type Output = Result<T, ReplyClosed>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // Clone and release custom wakers outside the small state lock.
        let wake = cx.waker().clone();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *state {
            ReplyState::Waiting(slot) => {
                let older = slot.replace(wake);
                drop(state);
                drop(older);
                Poll::Pending
            }
            ReplyState::Ready(_) => {
                let ReplyState::Ready(value) = std::mem::replace(&mut *state, ReplyState::Closed)
                else {
                    unreachable!("state was matched under the lock")
                };
                drop(state);
                Poll::Ready(Ok(value))
            }
            ReplyState::Closed => {
                drop(state);
                Poll::Ready(Err(ReplyClosed))
            }
        }
    }
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        let old = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *state, ReplyState::Closed)
        };
        drop(old);
    }
}

impl<T> Complete<T> {
    fn can_start(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(*state, ReplyState::Waiting(_))
    }

    fn finish(self, value: T) {
        let wake = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let ReplyState::Waiting(waiting) = &mut *state {
                let wake = waiting.take();
                *state = ReplyState::Ready(value);
                wake
            } else {
                // Move any unobserved response out of the critical section.
                drop(state);
                drop(value);
                return;
            }
        };
        if let Some(wake) = wake {
            wake.wake();
        }
    }
}

impl<T> Drop for Complete<T> {
    fn drop(&mut self) {
        let wake = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let ReplyState::Waiting(waiting) = &mut *state {
                let wake = waiting.take();
                *state = ReplyState::Closed;
                wake
            } else {
                None
            }
        };
        if let Some(wake) = wake {
            wake.wake();
        }
    }
}

fn pending<T>() -> (Pending<T>, Complete<T>) {
    let state = Arc::new(Mutex::new(ReplyState::Waiting(None)));
    (
        Pending {
            state: state.clone(),
        },
        Complete { state },
    )
}

enum Command {
    /// This marker performs no operations. The terminal bit is the authority,
    /// including when a full work queue makes sending this marker unnecessary.
    StopWake,
    Inbox {
        after: Option<SavedInboxCursor>,
        reply: Complete<saved_inbox::Result<AcceptedInboxPage>>,
    },
    Open {
        choice: SavedDirectChoice,
        reply: Complete<saved_inbox::Result<MountedThread>>,
    },
    Read {
        ticket: SelectionTicket,
        request: PageRequest,
        reply: Complete<PageResult>,
    },
    PrefillDraft {
        ticket: SelectionTicket,
        reply: Complete<outbox::Result<DraftPrefill>>,
    },
    SaveDraft {
        ticket: SelectionTicket,
        request: SaveDraft,
        reply: Complete<Option<SaveDraftReply>>,
    },
    ReviewQueueDraft {
        ticket: SelectionTicket,
        revision: DraftRevision,
        reply: Complete<ReviewedDraftReply>,
    },
    ConfirmQueueDraft {
        ticket: SelectionTicket,
        review: DraftQueueReview,
        confirmed: DirectText,
        reply: Complete<outbox::Result<QueueReceipt>>,
    },
    ListNeverStarted {
        ticket: SelectionTicket,
        after: Option<QueueCursor>,
        reply: Complete<outbox::Result<QueuedPage>>,
    },
    CancelNeverStarted {
        ticket: SelectionTicket,
        choice: QueueChoice,
        reply: Complete<outbox::Result<CancelledLocal>>,
    },
}

/// Cheap clone for native delegates. It cannot read data or unlock an account
/// by itself and only accepts the typed local commands below.
#[derive(Clone)]
pub struct WorkspaceClient {
    sender: Arc<SyncSender<Command>>,
    stopping: Arc<AtomicBool>,
}

/// Opt-in terminal wake for the composition owner. This holds no writer and
/// its weak queue reference cannot keep an idle worker alive after the last
/// frontend client goes away.
#[derive(Clone)]
pub struct WorkspaceStop {
    sender: Weak<SyncSender<Command>>,
    stopping: Arc<AtomicBool>,
}

impl WorkspaceStop {
    /// Set the terminal flag before trying to wake the receiver. A full queue
    /// already wakes it, so the private stop marker need not be enqueued.
    /// This cannot interrupt a synchronous SQL action already admitted.
    pub fn request_stop(&self) {
        if !self.stopping.swap(true, SeqCst)
            && let Some(sender) = self.sender.upgrade()
        {
            let _ = sender.try_send(Command::StopWake);
        }
    }

    pub fn is_requested(&self) -> bool {
        self.stopping.load(SeqCst)
    }
}

impl WorkspaceClient {
    pub fn list(
        &self,
        after: Option<SavedInboxCursor>,
    ) -> Result<Pending<saved_inbox::Result<AcceptedInboxPage>>, SubmitError> {
        let (pending, reply) = pending();
        self.enqueue(Command::Inbox { after, reply })?;
        Ok(pending)
    }

    pub fn open(
        &self,
        choice: SavedDirectChoice,
    ) -> Result<Pending<saved_inbox::Result<MountedThread>>, SubmitError> {
        let (pending, reply) = pending();
        self.enqueue(Command::Open { choice, reply })?;
        Ok(pending)
    }

    pub fn read(
        &self,
        ticket: SelectionTicket,
        request: PageRequest,
    ) -> Result<Pending<PageResult>, SubmitError> {
        let (pending, reply) = pending();
        self.enqueue(Command::Read {
            ticket,
            request,
            reply,
        })?;
        Ok(pending)
    }

    fn enqueue(&self, command: Command) -> Result<(), SubmitError> {
        if self.stopping.load(SeqCst) {
            return Err(SubmitError::Closed);
        }
        match self.sender.try_send(command) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(SubmitError::Busy),
            Err(TrySendError::Disconnected(_)) => Err(SubmitError::Closed),
        }
    }
}

/// Move to the intended serial writer owner. There is no access to the writer
/// from WorkspaceClient and no additional reader pool.
pub struct WorkspacePump<W: LocalWorkspaceWriter> {
    draft_handlers: Option<drafts::DraftHandlers<W>>,
    queue_handlers: Option<reviewed_queue::QueueHandlers<W>>,
    pending_queue_handlers: Option<pending_queue::PendingQueueHandlers<W>>,
    workspace: LocalWorkspace<W>,
    queue: Option<Receiver<Command>>,
    stopping: Arc<AtomicBool>,
}

pub fn bounded<W: LocalWorkspaceWriter>(
    workspace: LocalWorkspace<W>,
) -> (WorkspaceClient, WorkspacePump<W>) {
    let (client, pump, _) = bounded_with_stop(workspace);
    (client, pump)
}

/// Keeps authority for terminal stop separate from typed frontend commands.
/// It does not spawn work; an intentional owner still drives the exact pump.
pub fn bounded_with_stop<W: LocalWorkspaceWriter>(
    workspace: LocalWorkspace<W>,
) -> (WorkspaceClient, WorkspacePump<W>, WorkspaceStop) {
    let (sender, queue) = sync_channel(MAX_QUEUED);
    let sender = Arc::new(sender);
    let stopping = Arc::new(AtomicBool::new(false));
    let stop = WorkspaceStop {
        sender: Arc::downgrade(&sender),
        stopping: stopping.clone(),
    };
    let client = WorkspaceClient {
        sender,
        stopping: stopping.clone(),
    };
    let pump = WorkspacePump {
        draft_handlers: None,
        queue_handlers: None,
        pending_queue_handlers: None,
        workspace,
        queue: Some(queue),
        stopping,
    };
    (client, pump, stop)
}

/// Draft and Inbox requests are issued by the exact same bounded owner.
/// Stop retains its separate wake and wins before dequeued work is admitted.
pub fn bounded_with_stop_and_drafts<W>(
    workspace: LocalWorkspace<W>,
) -> (
    WorkspaceClient,
    DraftRequests,
    WorkspacePump<W>,
    WorkspaceStop,
)
where
    W: LocalWorkspaceWriter + crate::outbox::OutboxStore + crate::outbox::DraftReadStore,
{
    let (client, mut pump, stop) = bounded_with_stop(workspace);
    let drafts = drafts::attach_drafts(&client, &mut pump);
    (client, drafts, pump, stop)
}

impl<W: LocalWorkspaceWriter> WorkspacePump<W> {
    /// On the writer owner only: handle one queued item without waiting for a
    /// new item. The dispatched SQL operation is synchronous.
    pub fn try_step(&mut self) -> Step {
        if self.stopping.load(SeqCst) {
            return self.close();
        }
        let Some(queue) = self.queue.as_ref() else {
            return Step::Closed;
        };
        match queue.try_recv() {
            Ok(command) => self.after_receive(command),
            Err(TryRecvError::Empty) => {
                if self.stopping.load(SeqCst) {
                    self.close()
                } else {
                    Step::Idle
                }
            }
            Err(TryRecvError::Disconnected) => self.close(),
        }
    }

    /// Worker-only blocking wait. A terminal stop or dropping all client
    /// clones wakes idle wait, and a full queue already makes it runnable.
    /// Do not call this on a GPUI callback.
    pub fn wait_step(&mut self) -> Step {
        if self.stopping.load(SeqCst) {
            return self.close();
        }
        let Some(queue) = self.queue.as_ref() else {
            return Step::Closed;
        };
        match queue.recv() {
            Ok(command) => self.after_receive(command),
            Err(_) => self.close(),
        }
    }

    /// A terminal owner-side close, not a command in the read backlog.
    /// Retire the vault/visits and release the writer before queued results
    /// are closed. No reads are drained on shutdown.
    pub fn shutdown(mut self) {
        let _ = self.close();
    }

    fn close(&mut self) -> Step {
        self.stopping.store(true, SeqCst);
        self.workspace.lock();
        self.queue = None;
        Step::Closed
    }

    fn after_receive(&mut self, command: Command) -> Step {
        // A flagged stop wins even if recv found a work item before the
        // inert wake. This is the admission boundary for one synchronous
        // operation; a stop after admission cannot interrupt that operation.
        if self.stopping.load(SeqCst) {
            let closed = self.close();
            drop(command);
            return closed;
        }
        self.run(command)
    }

    fn run(&mut self, command: Command) -> Step {
        match command {
            Command::StopWake => return self.close(),
            Command::Inbox { after, reply } => {
                if !reply.can_start() {
                    return Step::Cancelled;
                }
                let result = self.workspace.list_inbox(after.as_ref()).and_then(|page| {
                    self.workspace
                        .accept_inbox_owned(page)
                        .ok_or(SavedInboxError::StaleAuthority)
                });
                reply.finish(result);
            }
            Command::Open { choice, reply } => {
                if !reply.can_start() {
                    return Step::Cancelled;
                }
                let result = self.workspace.open_choice(&choice).and_then(|mounted| {
                    self.workspace
                        .accepts_mount(&mounted.ticket)
                        .then_some(mounted)
                        .ok_or(SavedInboxError::StaleAuthority)
                });
                reply.finish(result);
            }
            Command::Read {
                ticket,
                request,
                reply,
            } => {
                if !reply.can_start() {
                    return Step::Cancelled;
                }
                let result = match self.workspace.load_thread_page(&ticket, request) {
                    Some(page) => PageResult::Current(page),
                    None => PageResult::StaleSelection,
                };
                reply.finish(result);
            }
            Command::PrefillDraft { ticket, reply } => {
                if !reply.can_start() {
                    return Step::Cancelled;
                }
                let Some(handler) = self.draft_handlers.as_ref() else {
                    return Step::Cancelled;
                };
                reply.finish((handler.prefill)(&mut self.workspace, &ticket));
            }
            Command::SaveDraft {
                ticket,
                request,
                reply,
            } => {
                if !reply.can_start() {
                    return Step::Cancelled;
                }
                let Some(handler) = self.draft_handlers.as_ref() else {
                    return Step::Cancelled;
                };
                reply.finish((handler.save)(&mut self.workspace, &ticket, request));
            }
            Command::ReviewQueueDraft {
                ticket,
                revision,
                reply,
            } => {
                if !reply.can_start() {
                    return Step::Cancelled;
                }
                let Some(handler) = self.queue_handlers.as_mut() else {
                    return Step::Cancelled;
                };
                reply.finish(handler.prepare(&mut self.workspace, &ticket, revision));
            }
            Command::ConfirmQueueDraft {
                ticket,
                review,
                confirmed,
                reply,
            } => {
                if !reply.can_start() {
                    return Step::Cancelled;
                }
                let Some(handler) = self.queue_handlers.as_ref() else {
                    return Step::Cancelled;
                };
                reply.finish(handler.confirm(&mut self.workspace, &ticket, review, confirmed));
            }
            Command::ListNeverStarted {
                ticket,
                after,
                reply,
            } => {
                if !reply.can_start() {
                    return Step::Cancelled;
                }
                let Some(handler) = self.pending_queue_handlers.as_ref() else {
                    return Step::Cancelled;
                };
                reply.finish((handler.list)(&mut self.workspace, &ticket, after.as_ref()));
            }
            Command::CancelNeverStarted {
                ticket,
                choice,
                reply,
            } => {
                if !reply.can_start() {
                    return Step::Cancelled;
                }
                let Some(handler) = self.pending_queue_handlers.as_ref() else {
                    return Step::Cancelled;
                };
                reply.finish((handler.cancel)(&mut self.workspace, &ticket, &choice));
            }
        }
        Step::Ran
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        task::Wake,
    };

    use super::*;

    #[derive(Default)]
    struct WakeCount(AtomicUsize);

    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn idle_terminal_wake_is_exact_inert_and_does_not_keep_a_producer_alive() {
        let (tx, rx) = sync_channel(1);
        let tx = Arc::new(tx);
        let stop = WorkspaceStop {
            sender: Arc::downgrade(&tx),
            stopping: Arc::new(AtomicBool::new(false)),
        };
        assert!(!stop.is_requested());
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        stop.request_stop();
        stop.request_stop();
        assert!(stop.is_requested());
        assert!(matches!(rx.try_recv(), Ok(Command::StopWake)));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        drop(tx);
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected)));
    }

    #[test]
    fn oneshot_wakes_on_completion_or_close_and_never_requires_the_writer_to_be_polled() {
        let wake = Arc::new(WakeCount::default());
        let waker = Waker::from(wake.clone());
        let mut cx = Context::from_waker(&waker);
        let (mut pending_once, complete) = pending::<u8>();
        assert_eq!(Pin::new(&mut pending_once).poll(&mut cx), Poll::Pending);
        complete.finish(9);
        assert_eq!(wake.0.load(Ordering::Relaxed), 1);
        assert_eq!(
            Pin::new(&mut pending_once).poll(&mut cx),
            Poll::Ready(Ok(9))
        );

        let (mut closed, complete) = pending::<u8>();
        assert_eq!(Pin::new(&mut closed).poll(&mut cx), Poll::Pending);
        drop(complete);
        assert_eq!(wake.0.load(Ordering::Relaxed), 2);
        assert_eq!(
            Pin::new(&mut closed).poll(&mut cx),
            Poll::Ready(Err(ReplyClosed))
        );

        let (cancelled, complete) = pending::<u8>();
        drop(cancelled);
        assert!(!complete.can_start());
    }
}
