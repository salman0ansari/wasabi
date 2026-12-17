use std::{num::NonZeroU64, rc::Rc};

use gpui::{App, Task};
use wasabi_application::{
    desktop_draft::{DraftSaveKey, DraftVisit, SaveDraft, SaveDraftReply},
    outbox::{Draft, OutboxError},
};
use wasabi_domain::outbox::{DirectText, Scope};

use super::{buffer::Buffer, workspace_draft::DraftDepartureKind};

type Submit = dyn Fn(SaveDraft, &mut App) -> Task<Option<SaveDraftReply>>;

/// Wire this to a writer actor after it registers the exact current selected
/// visit. This callback should enqueue once, not perform I/O on the UI thread.
pub struct DraftSavePort {
    scope: Scope,
    visit: DraftVisit,
    submit: Rc<Submit>,
}

impl DraftSavePort {
    pub fn new(
        scope: Scope,
        visit: DraftVisit,
        submit: impl Fn(SaveDraft, &mut App) -> Task<Option<SaveDraftReply>> + 'static,
    ) -> Self {
        Self {
            scope,
            visit,
            submit: Rc::new(submit),
        }
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }
}

pub(super) struct DraftSave {
    port: DraftSavePort,
    known: Option<Draft>,
    next: u64,
    pending: Option<SaveDraft>,
    state: State,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum State {
    Ready,
    Saved,
    Conflict,
    Inactive,
    Unconfirmed,
}

impl DraftSave {
    pub fn new(port: DraftSavePort, known: Option<Draft>) -> Self {
        Self {
            port,
            known,
            next: 0,
            pending: None,
            state: State::Ready,
        }
    }

    pub fn suspend(&mut self) {
        self.pending = None;
        self.state = State::Inactive;
    }

    fn known_body(&self) -> Option<&DirectText> {
        self.known.as_ref().and_then(|draft| draft.body.as_ref())
    }

    pub fn can_begin(&self, buffer: &Buffer) -> bool {
        matches!(self.state, State::Ready | State::Saved)
            && self.pending.is_none()
            && buffer.marked_range().is_none()
            && !buffer.committed_text().trim().is_empty()
            && self
                .known_body()
                .is_none_or(|body| body.as_str() != buffer.committed_text())
    }

    pub fn begin(&mut self, buffer: &Buffer) -> Option<(SaveDraft, Rc<Submit>)> {
        if !self.can_begin(buffer) {
            return None;
        }
        let body = buffer.draft()?;
        let next = self.next.checked_add(1).and_then(NonZeroU64::new)?;
        self.next = next.get();
        let key = DraftSaveKey {
            scope: self.port.scope,
            visit: self.port.visit,
            attempt: next,
            expected: self.known.as_ref().map(|draft| draft.revision),
        };
        let request = SaveDraft::new(key, body);
        self.pending = Some(request.clone());
        Some((request, self.port.submit.clone()))
    }

    pub fn finish(&mut self, key: DraftSaveKey, reply: Option<SaveDraftReply>) -> bool {
        if !self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.key() == key)
        {
            return false;
        }
        let pending = self.pending.take().expect("matching pending request");
        self.state = match reply.and_then(|reply| reply.match_request(key)) {
            Some(Ok(revision)) => {
                self.known = Some(Draft {
                    revision,
                    body: Some(pending.body().clone()),
                });
                State::Saved
            }
            Some(Err(OutboxError::StaleDraft | OutboxError::Conflict)) => State::Conflict,
            Some(Err(OutboxError::StaleScope)) => State::Inactive,
            _ => State::Unconfirmed,
        };
        true
    }

    /// Departure reviews compare exact local and committed bytes. An empty
    /// local edit of a non-empty saved draft remains an unsaved edit; the
    /// leave guard never creates an implicit clearing or saving action.
    pub fn departure_kind(&self, buffer: &Buffer) -> Option<DraftDepartureKind> {
        if self.pending.is_some() {
            return Some(DraftDepartureKind::Saving);
        }
        if self.state == State::Unconfirmed {
            return Some(DraftDepartureKind::SaveUnconfirmed);
        }
        if buffer.marked_range().is_some() {
            return Some(DraftDepartureKind::Composing);
        }
        let saved = self.known_body().map_or("", DirectText::as_str);
        (buffer.committed_text() != saved).then_some(DraftDepartureKind::Unsaved)
    }

    pub fn status(&self, buffer: &Buffer) -> &'static str {
        match self.state {
            State::Conflict => return "Draft changed elsewhere. Your edits are still here.",
            State::Inactive => return "Draft save unavailable. Your edits are still here.",
            State::Unconfirmed => return "Save unconfirmed. Your edits are still here.",
            State::Ready | State::Saved => {}
        }
        if self.pending.is_some() {
            return "Saving draft…";
        }
        if buffer.marked_range().is_some() {
            return "Finish composing before saving.";
        }
        let current = buffer.committed_text();
        match (current.trim().is_empty(), self.known_body()) {
            (true, Some(_)) => "An empty edit cannot replace a saved draft here.",
            (true, None) => "",
            (false, Some(saved)) if current == saved.as_str() => {
                if self.state == State::Saved {
                    "Draft saved"
                } else {
                    ""
                }
            }
            _ => "Unsaved draft",
        }
    }
}
