//! Mount the native editor only under the exact live saved-thread viewport.

mod departure;
mod queue;

pub use departure::{DraftDepartureChoice, DraftDepartureKind, DraftDepartureReview};
pub use queue::{DraftQueuePort, WorkspaceDraftQueue};

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Div, Entity, EntityId, Focusable, Task, WeakEntity, Window, WindowId, div, prelude::*,
};
use wasabi_application::{
    desktop::{DesktopAccess, DesktopRevision, DesktopSnapshot},
    desktop_draft::{
        SaveDraft, SaveDraftReply,
        actor::{DraftPrefill, DraftPrefillAuthority},
    },
    local_workspace::SelectionTicket,
};
use wasabi_domain::Scope;

use super::{Composer, DraftSavePort};
use crate::thread::SavedThreadView;

/// The workspace tags a request with its actual selected read viewport before
/// asking its serial actor. A late reply cannot retarget itself to a new viewport.
pub struct WorkspaceDraftSeed {
    expected: DesktopRevision,
    viewport: EntityId,
    prefill: DraftPrefill,
}

impl WorkspaceDraftSeed {
    pub fn for_requested_view(
        expected: DesktopRevision,
        viewport: EntityId,
        prefill: DraftPrefill,
    ) -> Self {
        Self {
            expected,
            viewport,
            prefill,
        }
    }
}

pub(super) struct WorkspaceDraftApproval {
    alive: Cell<bool>,
    authority: DraftPrefillAuthority,
    window: WindowId,
    viewport_id: EntityId,
    viewport: WeakEntity<SavedThreadView>,
}

impl WorkspaceDraftApproval {
    pub(super) fn current(&self, cx: &App) -> bool {
        self.alive.get()
            && self.authority.is_current()
            && self.viewport.upgrade().is_some_and(|viewport| {
                viewport
                    .read(cx)
                    .owns_current_scope(self.authority.scope(), self.window)
            })
    }
}

/// One mounted child. Do not retain this object across workspace reselection,
/// lock or saved-thread closure. The composing parent retires it first.
pub struct WorkspaceDraftMount {
    approval: Rc<WorkspaceDraftApproval>,
    editor: Option<Entity<Composer>>,
    local_queue: Option<Entity<WorkspaceDraftQueue>>,
}

impl WorkspaceDraftMount {
    /// Bind a real actor-created/versioned prefill to exactly the original
    /// viewport. A duplicate response cannot replace a dirty mounted editor.
    pub fn install(
        slot: &mut Option<Self>,
        snapshot: DesktopSnapshot,
        viewport: &Entity<SavedThreadView>,
        seed: WorkspaceDraftSeed,
        post: impl Fn(SaveDraft, &mut App) -> Task<Option<SaveDraftReply>> + 'static,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if slot.is_some()
            || snapshot.revision != seed.expected
            || viewport.entity_id() != seed.viewport
        {
            return false;
        }
        let (authority, saved) = seed.prefill.into_parts();
        let scope = authority.scope();
        if selected_scope(snapshot) != Some(scope) {
            return false;
        }
        let approval = Rc::new(WorkspaceDraftApproval {
            alive: Cell::new(true),
            window: window.window_handle().window_id(),
            authority,
            viewport_id: viewport.entity_id(),
            viewport: viewport.downgrade(),
        });
        if !approval.current(cx) {
            return false;
        }

        // The actor gate still validates its current exact route, vault and
        // attempt. This additional foreground guard prevents even posting a
        // Save through a retired originally selected read viewport.
        let effect = approval.clone();
        let port = DraftSavePort::new(scope, approval.authority.visit(), move |request, cx| {
            if !effect.current(cx)
                || request.key().scope != effect.authority.scope()
                || request.key().visit != effect.authority.visit()
            {
                return Task::ready(None);
            }
            post(request, cx)
        });
        let Some(editor) = Composer::open_with_draft_save(port, saved, window, cx) else {
            return false;
        };
        editor.update(cx, |editor, _cx| {
            editor.workspace_approval = Some(approval.clone())
        });
        *slot = Some(Self {
            approval,
            editor: Some(editor),
            local_queue: None,
        });
        true
    }

    /// Attach only the real composing owner's bound local queue capability.
    /// The exact workspace Prefill/selection and the child guard are unchanged.
    pub fn install_local_queue(
        &mut self,
        ticket: SelectionTicket,
        port: DraftQueuePort,
        window: &Window,
        cx: &mut App,
    ) -> bool {
        // Keep the slot under this approval with only one bounded review.
        if self.local_queue.is_some() {
            return false;
        }
        let mut slot = None;
        if !WorkspaceDraftQueue::install(&mut slot, self, ticket, port, window, cx) {
            return false;
        }
        self.local_queue = slot;
        true
    }

    /// This builds only a child element. It never opens a DB or performs an
    /// effect. Once revoked this instance cannot become current again.
    pub fn pane(
        &mut self,
        snapshot: DesktopSnapshot,
        viewport: EntityId,
        window: &Window,
        cx: &mut App,
    ) -> Option<Div> {
        if self.approval.viewport_id != viewport
            || self.approval.window != window.window_handle().window_id()
            || selected_scope(snapshot) != Some(self.approval.authority.scope())
            || !self.approval.current(cx)
        {
            self.retire(cx);
            return None;
        }
        Some(
            div()
                .w_full()
                .flex_none()
                .child(self.editor.as_ref()?.clone())
                .children(self.local_queue.clone()),
        )
    }

    #[cfg(test)]
    pub(super) fn test_editor(&self) -> Entity<Composer> {
        self.editor.as_ref().unwrap().clone()
    }

    pub(crate) fn owns_marked_input(&self, window: &Window, cx: &App) -> bool {
        self.editor.as_ref().is_some_and(|editor| {
            let editor = editor.read(cx);
            editor.active(window, cx) && editor.buffer.marked_range().is_some()
        })
    }

    pub(crate) fn restore_focus(&self, window: &mut Window, cx: &mut App) {
        if self.approval.window != window.window_handle().window_id() || !self.approval.current(cx)
        {
            return;
        }
        if let Some(editor) = self.editor.as_ref() {
            let handle = editor.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
    }

    pub fn retire(&mut self, cx: &mut App) {
        self.approval.alive.set(false);
        self.local_queue = None;
        if let Some(editor) = self.editor.take() {
            editor.update(cx, |editor, cx| {
                editor.clear_retired();
                cx.notify();
            });
        }
    }
}

impl Drop for WorkspaceDraftMount {
    fn drop(&mut self) {
        self.approval.alive.set(false);
    }
}

fn selected_scope(snapshot: DesktopSnapshot) -> Option<Scope> {
    let DesktopAccess::SavedInbox {
        account,
        selected: Some(chat),
    } = snapshot.access
    else {
        return None;
    };
    Some(Scope {
        account: account.account,
        generation: account.generation,
        chat,
    })
}
