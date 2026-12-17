//! Explicit draft reads and saves on the same bounded local workspace queue.

use super::{Command, Pending, SubmitError, WorkspaceClient, WorkspacePump, bounded, pending};
use crate::{
    desktop_draft::{SaveDraft, SaveDraftReply, actor::DraftPrefill},
    local_workspace::{LocalWorkspace, LocalWorkspaceWriter, SelectionTicket},
    outbox::{self, DraftReadStore, OutboxStore},
};

/// A capability to enqueue the two draft commands on the same WorkspaceClient
/// queue. Reader-only workspaces never expose this sender capability.
#[derive(Clone)]
pub struct DraftRequests(WorkspaceClient);

impl DraftRequests {
    /// The actor, at dequeue, rechecks the original current selection. The
    /// reply retains that selected writer/reader visit's revocable authority.
    pub fn try_prefill(
        &self,
        ticket: SelectionTicket,
    ) -> Result<Pending<outbox::Result<DraftPrefill>>, SubmitError> {
        let (pending, reply) = pending();
        self.0.enqueue(Command::PrefillDraft { ticket, reply })?;
        Ok(pending)
    }

    /// Queue one explicit, immutable Save intent. Submission is not a write
    /// or a successful acknowledgement; a retired ticket yields no receipt.
    pub fn try_save(
        &self,
        ticket: SelectionTicket,
        request: SaveDraft,
    ) -> Result<Pending<Option<SaveDraftReply>>, SubmitError> {
        let (pending, reply) = pending();
        self.0.enqueue(Command::SaveDraft {
            ticket,
            request,
            reply,
        })?;
        Ok(pending)
    }
}

pub(super) struct DraftHandlers<W: LocalWorkspaceWriter> {
    pub prefill: fn(&mut LocalWorkspace<W>, &SelectionTicket) -> outbox::Result<DraftPrefill>,
    pub save: fn(&mut LocalWorkspace<W>, &SelectionTicket, SaveDraft) -> Option<SaveDraftReply>,
}

/// The same single bounded actor as `bounded`, with draft commands enabled
/// only for a known admitted writer supporting the canonical draft ports.
pub fn bounded_with_drafts<W>(
    workspace: LocalWorkspace<W>,
) -> (WorkspaceClient, DraftRequests, WorkspacePump<W>)
where
    W: LocalWorkspaceWriter + OutboxStore + DraftReadStore,
{
    let (client, mut pump) = bounded(workspace);
    let drafts = attach_drafts(&client, &mut pump);
    (client, drafts, pump)
}

// Private: constructors inside the bridge call this only for a client and
// pump created together. The API never allows arbitrarily pairing owners.
pub(super) fn attach_drafts<W>(
    client: &WorkspaceClient,
    pump: &mut WorkspacePump<W>,
) -> DraftRequests
where
    W: LocalWorkspaceWriter + OutboxStore + DraftReadStore,
{
    pump.draft_handlers = Some(DraftHandlers {
        prefill: LocalWorkspace::prefill_selected_draft,
        save: LocalWorkspace::save_selected_draft,
    });
    DraftRequests(client.clone())
}
