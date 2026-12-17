//! Explicit local owner runner. No default account, opener, keys or network.

use gpui::{Context, Window};
use std::{
    io,
    rc::Rc,
    thread::{self, JoinHandle},
};
use wasabi_application::{
    desktop::{DesktopAccess, DesktopAccount, DesktopRevision, DesktopSnapshot},
    local_workspace::{
        AcceptedInboxPage, LocalWorkspace, LocalWorkspaceWriter,
        bridge::{
            DraftRequests, PendingQueueBridge, PendingQueueRequests, QueueRequests, Step,
            WorkspaceClient, WorkspacePump, WorkspaceStop, bounded_with_stop,
            bounded_with_stop_and_drafts, bounded_with_stop_drafts_and_queue,
            bounded_with_stop_drafts_queue_and_pending,
        },
        enqueue::ReviewedDraftQueueStore,
        pending_queue::PendingQueueStore,
    },
    outbox::{DraftReadStore, OutboxStore},
};
use wasabi_domain::OperationId;

use super::{DesktopOwnerLease, SavedInboxPort, WorkspaceView};

/// An intentional composition can start one serial writer only after its
/// trusted selected-workspace opener has admitted and recovered that writer.
/// The default native app does not create this owner.
pub struct LocalWorkspaceOwner {
    front: WorkspaceClient,
    drafts: Option<DraftRequests>,
    reviewed_queue: Option<QueueRequests>,
    pending_outbox: Option<PendingQueueRequests>,
    stop: WorkspaceStop,
    thread: Option<JoinHandle<()>>,
    initial_requested: bool,
    viewport_owner: Rc<()>,
}

pub struct PreparedInbox {
    displayed: DesktopSnapshot,
    page: AcceptedInboxPage,
    port: SavedInboxPort,
    stop: WorkspaceStop,
}

impl PreparedInbox {
    /// Inspect the projection, never the accepted page and its owner port
    /// individually. Both are private to this exact mount.
    pub fn snapshot(&self) -> Option<DesktopSnapshot> {
        let account = self.displayed.access.account()?;
        (!self.stop.is_requested() && self.page.matches_displayed(account))
            .then_some(self.displayed)
    }

    /// Consume the original actor-issued page and its same-owner port
    /// together. An unrelated native root or stopped owner cannot attach it.
    pub fn mount(
        self,
        view: &mut WorkspaceView,
        window: &Window,
        cx: &mut Context<WorkspaceView>,
    ) -> bool {
        let Some(snapshot) = self.snapshot() else {
            return false;
        };
        if view.snapshot != snapshot {
            return false;
        }
        view.show_saved_inbox(snapshot.revision, self.page, self.port, window, cx)
    }
}

impl LocalWorkspaceOwner {
    pub fn start_read_only<W>(workspace: LocalWorkspace<W>) -> io::Result<Self>
    where
        W: LocalWorkspaceWriter + Send + 'static,
    {
        let (front, pump, stop) = bounded_with_stop(workspace);
        Self::start(front, None, None, None, pump, stop)
    }

    /// Explicitly opt into the draft commands on this same owner and queue.
    pub fn start_with_drafts<W>(workspace: LocalWorkspace<W>) -> io::Result<Self>
    where
        W: LocalWorkspaceWriter + OutboxStore + DraftReadStore + Send + 'static,
    {
        let (front, drafts, pump, stop) = bounded_with_stop_and_drafts(workspace);
        Self::start(front, Some(drafts), None, None, pump, stop)
    }

    /// Explicitly enable local review and queueing on this same serial
    /// writer. The owner must provide unique operation IDs. No provider,
    /// dispatch, or startup fallback is installed by this constructor.
    pub fn start_with_reviewed_queue<W>(
        workspace: LocalWorkspace<W>,
        allocate: impl FnMut() -> Option<OperationId> + Send + 'static,
    ) -> io::Result<Self>
    where
        W: LocalWorkspaceWriter
            + OutboxStore
            + DraftReadStore
            + ReviewedDraftQueueStore
            + Send
            + 'static,
    {
        let (front, drafts, reviewed_queue, pump, stop) =
            bounded_with_stop_drafts_and_queue(workspace, allocate);
        Self::start(front, Some(drafts), Some(reviewed_queue), None, pump, stop)
    }

    /// Enable the real pending local outbox on that same admitted writer.
    /// Nothing starts dispatch, opens a default vault, or obtains a key.
    pub fn start_with_local_outbox<W>(
        workspace: LocalWorkspace<W>,
        allocate: impl FnMut() -> Option<OperationId> + Send + 'static,
    ) -> io::Result<Self>
    where
        W: LocalWorkspaceWriter
            + OutboxStore
            + DraftReadStore
            + ReviewedDraftQueueStore
            + PendingQueueStore
            + Send
            + 'static,
    {
        let PendingQueueBridge {
            inbox,
            drafts,
            review,
            pending,
            pump,
            stop,
        } = bounded_with_stop_drafts_queue_and_pending(workspace, allocate);
        Self::start(inbox, Some(drafts), Some(review), Some(pending), pump, stop)
    }

    fn start<W>(
        front: WorkspaceClient,
        drafts: Option<DraftRequests>,
        reviewed_queue: Option<QueueRequests>,
        pending_outbox: Option<PendingQueueRequests>,
        mut pump: WorkspacePump<W>,
        stop: WorkspaceStop,
    ) -> io::Result<Self>
    where
        W: LocalWorkspaceWriter + Send + 'static,
    {
        let thread = thread::Builder::new()
            .name("wasabi-local-workspace".into())
            .spawn(move || while pump.wait_step() != Step::Closed {})?;
        Ok(Self {
            front,
            drafts,
            reviewed_queue,
            pending_outbox,
            stop,
            thread: Some(thread),
            initial_requested: false,
            viewport_owner: Rc::new(()),
        })
    }

    /// Use the exact account and generation already selected by the caller.
    /// A successful initial page is required even for an empty native Inbox.
    /// This is a local read only and does not auto-open a conversation.
    pub async fn prepare_inbox(&mut self, account: DesktopAccount) -> Option<PreparedInbox> {
        if self.initial_requested || self.stop.is_requested() {
            return None;
        }
        self.initial_requested = true;
        let page = self.front.list(None).ok()?.await.ok()?.ok()?;
        if self.stop.is_requested() || !page.matches_displayed(account) {
            return None;
        }
        let access = if page.rows().is_empty() && page.next().is_none() {
            DesktopAccess::EmptyInbox { account }
        } else {
            DesktopAccess::SavedInbox {
                account,
                selected: None,
            }
        };
        let mut port = SavedInboxPort::for_workspace(self.front.clone());
        port.owner = Some(DesktopOwnerLease {
            identity: self.viewport_owner.clone(),
            stop: self.stop.clone(),
        });
        if let Some(drafts) = self.drafts.clone() {
            port = port.with_drafts(drafts, self.reviewed_queue.clone());
        }
        port.pending_outbox = self.pending_outbox.clone();
        Some(PreparedInbox {
            displayed: DesktopSnapshot {
                revision: DesktopRevision::new(1),
                access,
            },
            page,
            port,
            stop: self.stop.clone(),
        })
    }

    /// Lock only the native root that carries this exact owner's identity,
    /// not whichever workspace happens to show the same account. Retire the
    /// input, receipts, draft, and thread synchronously before signalling
    /// terminal owner stop. No database operation runs on the foreground.
    pub fn lock_mounted(&self, view: &mut WorkspaceView, cx: &mut Context<WorkspaceView>) -> bool {
        view.lock_mounted_owner(&self.viewport_owner, cx)
    }

    /// After retiring this owner's window receipts, signal terminal stop
    /// without blocking the foreground. Already-admitted synchronous work
    /// may finish; queued requests do not drain and no result is committed
    /// to another view.
    pub fn request_stop(&self) {
        self.stop.request_stop();
    }

    /// Wait only off the GPUI foreground (for example during a local fixture
    /// or explicit shutdown). Joining is not required to retire native views.
    pub fn join_after_stop(mut self) -> thread::Result<()> {
        self.request_stop();
        self.thread.take().map_or(Ok(()), JoinHandle::join)
    }
}

impl Drop for LocalWorkspaceOwner {
    fn drop(&mut self) {
        self.request_stop();
    }
}

#[cfg(test)]
mod tests;
