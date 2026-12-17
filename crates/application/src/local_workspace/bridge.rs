//! Bounded transport for local saved Inbox commands. Submission never touches
//! the store. The caller schedules the single, already selected writer pump;
//! this module starts no worker, runtime, account, file or provider connection.

use std::{
    error::Error,
    fmt,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel},
    },
    task::{Context, Poll, Waker},
};

use crate::{
    desktop_thread::{PageReply, PageRequest},
    saved_inbox::{self, SavedDirectChoice, SavedInboxCursor, SavedInboxError},
};

use super::{
    AcceptedInboxPage, LocalWorkspace, LocalWorkspaceWriter, MountedThread, SelectionTicket,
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
}

/// Cheap clone for native delegates. It cannot read data or unlock an account
/// by itself and only accepts the typed local commands below.
#[derive(Clone)]
pub struct WorkspaceClient(SyncSender<Command>);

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
        match self.0.try_send(command) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(SubmitError::Busy),
            Err(TrySendError::Disconnected(_)) => Err(SubmitError::Closed),
        }
    }
}

/// Move to the intended serial writer owner. There is no access to the writer
/// from WorkspaceClient and no additional reader pool.
pub struct WorkspacePump<W: LocalWorkspaceWriter> {
    workspace: LocalWorkspace<W>,
    queue: Receiver<Command>,
}

pub fn bounded<W: LocalWorkspaceWriter>(
    workspace: LocalWorkspace<W>,
) -> (WorkspaceClient, WorkspacePump<W>) {
    let (sender, receiver) = sync_channel(MAX_QUEUED);
    (
        WorkspaceClient(sender),
        WorkspacePump {
            workspace,
            queue: receiver,
        },
    )
}

impl<W: LocalWorkspaceWriter> WorkspacePump<W> {
    /// On the writer owner only: handle one queued item without waiting for a
    /// new item. The dispatched SQL operation is synchronous.
    pub fn try_step(&mut self) -> Step {
        match self.queue.try_recv() {
            Ok(command) => self.run(command),
            Err(TryRecvError::Empty) => Step::Idle,
            Err(TryRecvError::Disconnected) => {
                self.workspace.lock();
                Step::Closed
            }
        }
    }

    /// Worker-only blocking wait. Dropping all client clones wakes the idle
    /// wait. Integrators that need separate priority/control should schedule
    /// try_step on the owner instead. Do not call this on the GPUI callback.
    pub fn wait_step(&mut self) -> Step {
        match self.queue.recv() {
            Ok(command) => self.run(command),
            Err(_) => {
                self.workspace.lock();
                Step::Closed
            }
        }
    }

    /// A terminal owner-side close, not a command in the read backlog.
    /// Retire the vault/visits and release the writer before queued results
    /// are closed. No reads are drained on shutdown.
    pub fn shutdown(mut self) {
        self.workspace.lock();
    }

    fn run(&mut self, command: Command) -> Step {
        match command {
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
