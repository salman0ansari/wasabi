//! Typed review and explicit local confirmation on the original serial
//! workspace queue. No writer, thread, dispatcher or provider is started here.

use wasabi_domain::{DirectText, DraftRevision, OperationId};

use crate::{
    local_workspace::{
        LocalWorkspace, LocalWorkspaceWriter, SelectionTicket,
        enqueue::{DraftQueueReview, QueueReceipt, ReviewedDraftQueueStore},
    },
    outbox::{self, DraftReadStore, OutboxStore},
};

use super::{
    Command, DraftRequests, Pending, SubmitError, WorkspaceClient, WorkspacePump, WorkspaceStop,
    bounded_with_stop_and_drafts, pending,
};

/// The operation is allocated by the exact owner and bound immediately to
/// this one sealed preview. It is not caller input or a dispatch receipt.
pub type ReviewedDraftReply = outbox::Result<(OperationId, DraftQueueReview)>;

/// Opt-in capability for only the two reviewed-draft commands. This clone
/// shares the original bounded FIFO, writer admission, and priority Stop.
#[derive(Clone)]
pub struct QueueRequests(WorkspaceClient);

impl QueueRequests {
    /// Request a read of the exact already-saved populated revision. The
    /// writer qualifies the ticket and saved revision before allocating.
    pub fn try_review(
        &self,
        ticket: SelectionTicket,
        revision: DraftRevision,
    ) -> Result<Pending<ReviewedDraftReply>, SubmitError> {
        let (pending, reply) = pending();
        self.0.enqueue(Command::ReviewQueueDraft {
            ticket,
            revision,
            reply,
        })?;
        Ok(pending)
    }

    /// Call only after deliberate approval of the sealed preview. The body
    /// must match the reviewed bytes. This never performs a provider handoff.
    pub fn try_confirm(
        &self,
        ticket: SelectionTicket,
        review: DraftQueueReview,
        confirmed: DirectText,
    ) -> Result<Pending<outbox::Result<QueueReceipt>>, SubmitError> {
        let (pending, reply) = pending();
        self.0.enqueue(Command::ConfirmQueueDraft {
            ticket,
            review,
            confirmed,
            reply,
        })?;
        Ok(pending)
    }
}

type Allocate = dyn FnMut() -> Option<OperationId> + Send;
type Prepare<W> = fn(
    &mut LocalWorkspace<W>,
    &SelectionTicket,
    DraftRevision,
    &mut Allocate,
) -> ReviewedDraftReply;
type Confirm<W> = fn(
    &mut LocalWorkspace<W>,
    &SelectionTicket,
    DraftQueueReview,
    DirectText,
) -> outbox::Result<QueueReceipt>;

pub(super) struct QueueHandlers<W: LocalWorkspaceWriter> {
    allocate: Box<Allocate>,
    prepare: Prepare<W>,
    confirm: Confirm<W>,
}

impl<W: LocalWorkspaceWriter> QueueHandlers<W> {
    pub(super) fn prepare(
        &mut self,
        workspace: &mut LocalWorkspace<W>,
        ticket: &SelectionTicket,
        revision: DraftRevision,
    ) -> ReviewedDraftReply {
        (self.prepare)(workspace, ticket, revision, &mut *self.allocate)
    }

    pub(super) fn confirm(
        &self,
        workspace: &mut LocalWorkspace<W>,
        ticket: &SelectionTicket,
        review: DraftQueueReview,
        confirmed: DirectText,
    ) -> outbox::Result<QueueReceipt> {
        (self.confirm)(workspace, ticket, review, confirmed)
    }
}

/// Opt in to reviewed draft commands on that same writer. The composing
/// owner supplies a local bounded, never-reusing allocator; None fails closed
/// without fallback or retry. No allocator is in any frontend handle.
pub fn bounded_with_stop_drafts_and_queue<W>(
    workspace: LocalWorkspace<W>,
    allocate: impl FnMut() -> Option<OperationId> + Send + 'static,
) -> (
    WorkspaceClient,
    DraftRequests,
    QueueRequests,
    WorkspacePump<W>,
    WorkspaceStop,
)
where
    W: LocalWorkspaceWriter + OutboxStore + DraftReadStore + ReviewedDraftQueueStore,
{
    let (client, drafts, mut pump, stop) = bounded_with_stop_and_drafts(workspace);
    pump.queue_handlers = Some(QueueHandlers {
        allocate: Box::new(allocate),
        prepare: |workspace, ticket, revision, allocate| {
            workspace.review_selected_draft_with(ticket, revision, allocate)
        },
        confirm: LocalWorkspace::queue_reviewed_draft,
    });
    let queue = QueueRequests(client.clone());
    (client, drafts, queue, pump, stop)
}
