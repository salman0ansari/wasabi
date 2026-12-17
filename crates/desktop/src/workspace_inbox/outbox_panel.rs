//! Explicit pending outbox for only the exact native saved thread and owner.

use std::rc::Rc;

use gpui::{
    Context, Div, Entity, EntityId, Role, Subscription, Window, WindowId, div, prelude::*, px, rgb,
};
use wasabi_application::desktop::{DesktopAccess, DesktopRevision};

use crate::{
    Palette, WorkspaceView,
    local_outbox::{LocalOutboxClosed, LocalOutboxView},
};

#[derive(Clone)]
struct Binding {
    owner: Rc<()>,
    navigator: EntityId,
    thread: EntityId,
    revision: DesktopRevision,
    window: WindowId,
}

impl Binding {
    fn matches(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.owner, &other.owner)
            && self.navigator == other.navigator
            && self.thread == other.thread
            && self.revision == other.revision
            && self.window == other.window
    }
}

pub(crate) struct MountedOutbox {
    binding: Binding,
    panel: Entity<LocalOutboxView>,
    _closed: Subscription,
}

impl WorkspaceView {
    fn outbox_binding(&self, window: &Window, cx: &Context<Self>) -> Option<Binding> {
        if self.draft_departure.is_some()
            || !matches!(
                self.snapshot.access,
                DesktopAccess::SavedInbox {
                    selected: Some(_),
                    ..
                }
            )
            || !self
                .saved_selection
                .as_ref()
                .is_some_and(|ticket| ticket.is_current())
        {
            return None;
        }
        let inbox = self.saved_inbox.as_ref()?;
        if !inbox.current(self.snapshot.access, window, cx) || inbox.opening_thread() {
            return None;
        }
        let thread = self.saved_thread.as_ref()?;
        let owner = inbox.port.owner.as_ref()?;
        inbox.port.pending_outbox.as_ref()?;
        Some(Binding {
            owner: owner.identity.clone(),
            navigator: inbox.navigator.entity_id(),
            thread: thread.entity_id(),
            revision: self.snapshot.revision,
            window: window.window_handle().window_id(),
        })
    }

    pub(crate) fn local_outbox_control(
        &mut self,
        palette: &Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if self
            .saved_draft
            .as_ref()
            .is_some_and(|draft| draft.owns_marked_input(window, cx))
        {
            return None;
        }
        let binding = self.outbox_binding(window, cx)?;
        let focus = self
            .local_outbox_focus
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true));
        Some(
            div()
                .flex()
                .flex_none()
                .justify_end()
                .border_b_1()
                .border_color(rgb(palette.border))
                .px_4()
                .py_2()
                .child(
                    div()
                        .id("open-saved-local-outbox")
                        .track_focus(focus)
                        .role(Role::Button)
                        .aria_label("Local outbox")
                        .cursor_pointer()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(palette.border))
                        .focus_visible(|style| style.border_color(rgb(palette.accent)))
                        .px(px(9.))
                        .py_1()
                        .text_sm()
                        .child("Local outbox")
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.open_local_outbox(&binding, window, cx);
                        })),
                ),
        )
    }

    fn open_local_outbox(
        &mut self,
        binding: &Binding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.local_outbox.is_some()
            || !self
                .outbox_binding(window, cx)
                .is_some_and(|current| binding.matches(&current))
            || self
                .saved_draft
                .as_ref()
                .is_some_and(|draft| draft.owns_marked_input(window, cx))
        {
            return;
        }
        let Some((ticket, inbox)) = self.saved_selection.clone().zip(self.saved_inbox.as_ref())
        else {
            return;
        };
        let Some((request, owner)) = inbox
            .port
            .pending_outbox
            .clone()
            .zip(inbox.port.owner.as_ref())
        else {
            return;
        };
        let Some(panel) = LocalOutboxView::open(ticket, request, owner.stop.clone(), window, cx)
        else {
            return;
        };
        let closed = cx.subscribe_in(
            &panel,
            window,
            |view, panel, _: &LocalOutboxClosed, window, cx| {
                if view
                    .local_outbox
                    .as_ref()
                    .is_some_and(|mounted| mounted.panel.entity_id() == panel.entity_id())
                {
                    view.close_local_outbox(window, cx);
                }
            },
        );
        self.local_outbox = Some(MountedOutbox {
            binding: binding.clone(),
            panel,
            _closed: closed,
        });
        cx.notify();
    }

    pub(crate) fn current_local_outbox(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<LocalOutboxView>> {
        let mounted = self.local_outbox.as_ref()?;
        if self
            .outbox_binding(window, cx)
            .is_some_and(|current| mounted.binding.matches(&current))
            && mounted.panel.read(cx).is_current(window)
        {
            Some(mounted.panel.clone())
        } else {
            self.retire_local_outbox(cx);
            None
        }
    }

    pub(crate) fn close_local_outbox(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mounted) = &self.local_outbox else {
            return false;
        };
        let binding = mounted.binding.clone();
        self.retire_local_outbox(cx);
        if let Some(focus) = &self.local_outbox_focus
            && self
                .outbox_binding(window, cx)
                .is_some_and(|current| binding.matches(&current))
        {
            focus.focus(window, cx);
        }
        true
    }

    pub(crate) fn retire_local_outbox(&mut self, cx: &mut Context<Self>) {
        if let Some(mounted) = self.local_outbox.take() {
            mounted.panel.update(cx, |panel, cx| panel.retire(cx));
            cx.notify();
        }
    }
}
