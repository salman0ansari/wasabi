//! Native desktop views. Rendering only reads an already applied projection.

pub mod anchor;
pub mod composer;
mod local_outbox;
pub mod saved_inbox;
pub mod thread;
pub mod workspace_inbox;

use gpui::{
    Context, Div, Entity, FocusHandle, IntoElement, KeyDownEvent, Window, WindowAppearance, div,
    prelude::*, px, rgb,
};
use wasabi_application::{
    desktop::{DesktopAccess, DesktopRevision, DesktopSnapshot},
    desktop_thread::SavedThreadVisit,
    local_workspace::SelectionTicket,
};

use composer::workspace_draft::WorkspaceDraftMount;
use thread::{ReadSavedPage, SavedThreadView};
use workspace_inbox::{
    NativeInbox, current_selection, departure::PendingDeparture, outbox_panel::MountedOutbox,
    prefill::DraftLoad, saved_account,
};

struct Palette {
    panel: u32,
    canvas: u32,
    border: u32,
    ink: u32,
    muted: u32,
    accent: u32,
}

impl Palette {
    fn for_window(window: &Window) -> Self {
        if matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ) {
            Self {
                panel: 0x1b201e,
                canvas: 0x171b19,
                border: 0x343d37,
                ink: 0xe4ebe6,
                muted: 0xa4b1a8,
                accent: 0x92cca7,
            }
        } else {
            Self {
                panel: 0xf0f4f0,
                canvas: 0xf9fbf9,
                border: 0xd7e1d9,
                ink: 0x1b2921,
                muted: 0x506258,
                accent: 0x316946,
            }
        }
    }
}

struct SurfaceCopy {
    badge: &'static str,
    title: &'static str,
    detail: &'static str,
}

fn copy_for(access: DesktopAccess) -> SurfaceCopy {
    match access {
        DesktopAccess::Unlinked => SurfaceCopy {
            badge: "Not linked",
            title: "No account linked",
            detail: "Wasabi opens locally without connecting to WhatsApp. Account linking isn’t available in this build.",
        },
        DesktopAccess::VaultLocked { .. } => SurfaceCopy {
            badge: "Locked",
            title: "Workspace locked",
            detail: "Conversations aren’t visible while the workspace is locked.",
        },
        DesktopAccess::EmptyInbox { .. } => SurfaceCopy {
            badge: "Chats",
            title: "No conversations yet",
            detail: "Messages will appear here when they’re available.",
        },
        DesktopAccess::SavedInbox { .. } => SurfaceCopy {
            badge: "Saved chats",
            title: "Open a saved conversation",
            detail: "Only messages already saved in this workspace are available here.",
        },
    }
}

/// The window's only root entity for the account-gate milestone. A future
/// composition owner can deliver committed read-model snapshots on the
/// foreground; the view never reads a store or performs protocol work itself.
pub struct WorkspaceView {
    snapshot: DesktopSnapshot,
    saved_thread: Option<Entity<SavedThreadView>>,
    saved_selection: Option<SelectionTicket>,
    saved_draft: Option<WorkspaceDraftMount>,
    saved_draft_task: Option<gpui::Task<()>>,
    draft_load: Option<DraftLoad>,
    draft_load_serial: u64,
    draft_departure: Option<PendingDeparture>,
    draft_departure_serial: u64,
    finish_composing_notice: bool,
    saved_inbox: Option<NativeInbox>,
    inbox_return_focus: Option<FocusHandle>,
    local_outbox: Option<MountedOutbox>,
    local_outbox_focus: Option<FocusHandle>,
    keyboard_anchor: Option<FocusHandle>,
}

impl WorkspaceView {
    pub fn new(snapshot: DesktopSnapshot) -> Self {
        Self {
            snapshot,
            saved_thread: None,
            saved_selection: None,
            saved_draft: None,
            saved_draft_task: None,
            draft_load: None,
            draft_load_serial: 0,
            draft_departure: None,
            draft_departure_serial: 0,
            finish_composing_notice: false,
            saved_inbox: None,
            inbox_return_focus: None,
            local_outbox: None,
            local_outbox_focus: None,
            keyboard_anchor: None,
        }
    }

    /// The application actor owns the encrypted reader. It has already
    /// selected the actual saved ordinary route in this opened vault.
    /// There is no route discovery or network operation behind this mount.
    pub fn show_saved_thread(
        &mut self,
        expected: DesktopRevision,
        visit: SavedThreadVisit,
        read_page: ReadSavedPage,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let DesktopAccess::SavedInbox {
            account,
            selected: Some(chat),
        } = self.snapshot.access
        else {
            return false;
        };
        let scope = visit.scope();
        if self.saved_inbox.is_some()
            || expected != self.snapshot.revision
            || scope.account != account.account
            || scope.generation != account.generation
            || scope.chat != chat
        {
            return false;
        }
        let Some(next) = SavedThreadView::open(visit, window, read_page, cx) else {
            return false;
        };
        self.retire_saved_thread(cx);
        self.saved_thread = Some(next);
        cx.notify();
        true
    }

    pub fn close_saved_thread(&mut self, cx: &mut Context<Self>) {
        if let Some(inbox) = &mut self.saved_inbox {
            inbox.cancel(cx);
        }
        if self.retire_saved_thread(cx) {
            cx.notify();
        }
    }

    fn retire_saved_thread(&mut self, cx: &mut Context<Self>) -> bool {
        self.retire_local_outbox(cx);
        self.saved_selection = None;
        self.cancel_draft_departure(cx);
        self.saved_draft_task.take();
        self.draft_load = None;
        self.finish_composing_notice = false;
        if let Some(mut draft) = self.saved_draft.take() {
            draft.retire(cx);
        }
        if let Some(inbox) = &self.saved_inbox {
            inbox.navigator.update(cx, |list, cx| list.clear_open(cx));
        }
        if let Some(thread) = self.saved_thread.take() {
            thread.update(cx, |thread, cx| thread.retire(cx));
            true
        } else {
            false
        }
    }

    /// Apply a committed snapshot from this view's existing subscription.
    /// Calling this from a late or different account's task cannot advance it.
    pub fn apply_snapshot(&mut self, snapshot: DesktopSnapshot, cx: &mut Context<Self>) -> bool {
        let previous = self.snapshot.access;
        if !self.snapshot.advance(snapshot) {
            return false;
        }
        self.cancel_draft_departure(cx);
        self.supersede_pending_draft_load();
        if let Some(inbox) = &mut self.saved_inbox {
            inbox.cancel(cx);
        }
        if saved_account(self.snapshot.access) != saved_account(previous)
            || (matches!(self.snapshot.access, DesktopAccess::EmptyInbox { .. })
                && self.snapshot.access != previous)
        {
            self.retire_saved_inbox(cx);
        }
        if !matches!(
            self.snapshot.access,
            DesktopAccess::SavedInbox { selected: Some(_), .. } if self.snapshot.access == previous
        ) {
            self.retire_saved_thread(cx);
        }
        cx.notify();
        true
    }
}

fn sidebar(palette: &Palette) -> Div {
    div()
        .w(px(246.0))
        .h_full()
        .flex_none()
        .bg(rgb(palette.panel))
        .border_r_1()
        .border_color(rgb(palette.border))
        .p(px(24.0))
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .text_lg()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child("Chats"),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child("Conversations appear here when they’re available."),
        )
}

impl WorkspaceView {
    fn traverse_focus(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        if event.keystroke.key != "tab"
            || event.prefer_character_input
            || window.default_prevented()
            || modifiers.control
            || modifiers.alt
            || modifiers.platform
            || modifiers.function
            || self
                .saved_draft
                .as_ref()
                .is_some_and(|draft| draft.owns_marked_input(window, cx))
        {
            return;
        }

        // Only this root's unclaimed, ordinary Tab moves focus. An open
        // departure review replaces the normal traversal with its two choices.
        if self.draft_departure.is_some() {
            if !event.is_held {
                self.tab_draft_departure(window, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if modifiers.shift {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        if window
            .focused(cx)
            .is_some_and(|focused| Some(&focused) != self.keyboard_anchor.as_ref())
        {
            window.prevent_default();
            cx.stop_propagation();
        }
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self
            .saved_inbox
            .as_ref()
            .is_some_and(|inbox| !inbox.current(self.snapshot.access, window, cx))
        {
            self.retire_saved_inbox(cx);
            self.retire_saved_thread(cx);
        }
        if self.saved_selection.is_some() && !current_selection(self.saved_selection.as_ref()) {
            self.retire_saved_thread(cx);
        }
        let keyboard_anchor = self
            .keyboard_anchor
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        // GPUI dispatches a key with no focused node above the rendered root.
        // Enter this workspace's key scope without moving a child's focus.
        if self.draft_departure.is_none()
            && window
                .focused(cx)
                .is_none_or(|focus| !focus.is_rendered(window))
        {
            let anchor = keyboard_anchor.clone();
            cx.defer_in(window, move |view, window, cx| {
                if view.draft_departure.is_none()
                    && anchor.is_rendered(window)
                    && window
                        .focused(cx)
                        .is_none_or(|focus| !focus.is_rendered(window))
                {
                    anchor.focus(window, cx);
                }
            });
        }
        let navigator = self
            .saved_inbox
            .as_ref()
            .map(|mount| mount.navigator.clone());
        let outbox = self.current_local_outbox(window, cx);
        let composing_message = self.finish_composing_message(window, cx);
        let draft_pane = if self.draft_departure.is_some() {
            self.draft_departure_panel(window, cx)
        } else if outbox.is_some()
            || self
                .saved_inbox
                .as_ref()
                .is_some_and(NativeInbox::opening_thread)
        {
            None
        } else {
            self.saved_thread
                .as_ref()
                .and_then(|thread| {
                    self.saved_draft
                        .as_mut()?
                        .pane(self.snapshot, thread.entity_id(), window, cx)
                })
                .or_else(|| self.draft_load_status(cx))
        };
        let palette = Palette::for_window(window);
        let labels = copy_for(self.snapshot.access);
        let wide = window.viewport_size().width >= px(720.0);
        let lock = self.mounted_lock_control(&palette, window, cx);
        let outbox_control = outbox
            .is_none()
            .then(|| self.local_outbox_control(&palette, window, cx))
            .flatten();
        let return_button =
            (!wide && navigator.is_some() && self.saved_thread.is_some()).then(|| {
                let focus = self
                    .inbox_return_focus
                    .get_or_insert_with(|| cx.focus_handle().tab_stop(true));
                div()
                    .id("return-to-saved-inbox")
                    .track_focus(focus)
                    .px_2()
                    .py_1()
                    .border_1()
                    .rounded_md()
                    .border_color(rgb(palette.border))
                    .focus_visible(|style| style.border_color(rgb(palette.accent)))
                    .child("Back to chats")
                    .on_click(
                        cx.listener(|view, _, window, cx| view.request_saved_back(window, cx)),
                    )
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.ink))
            .on_key_down(cx.listener(Self::traverse_focus))
            .child(
                div()
                    .id("workspace-keyboard-entry")
                    .aria_label("Wasabi workspace")
                    .size(px(0.))
                    .flex_none()
                    .track_focus(&keyboard_anchor),
            )
            .child(
                div()
                    .h(px(58.0))
                    .px(px(24.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(rgb(palette.panel))
                    .border_b_1()
                    .border_color(rgb(palette.border))
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Wasabi"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(return_button)
                            .children(lock)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.accent))
                                    .child(labels.badge),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .when(wide, |body| {
                        body.child(if let Some(list) = &navigator {
                            div()
                                .w(px(246.0))
                                .h_full()
                                .min_h(px(0.0))
                                .flex_none()
                                .border_r_1()
                                .border_color(rgb(palette.border))
                                .bg(rgb(palette.panel))
                                .child(list.clone())
                        } else {
                            sidebar(&palette)
                        })
                    })
                    .child(if let Some(thread) = &self.saved_thread {
                        div()
                            .flex()
                            .flex_1()
                            .min_h(px(0.0))
                            .min_w(px(0.0))
                            .flex_col()
                            .children(outbox_control)
                            .child(div().flex_1().min_h(px(0.0)).min_w(px(0.0)).child(
                                outbox.map_or_else(
                                    || thread.clone().into_any_element(),
                                    |panel| panel.into_any_element(),
                                ),
                            ))
                            .children(composing_message)
                            .children(draft_pane)
                    } else if let Some(list) = navigator.filter(|_| !wide) {
                        div().flex_1().min_w(px(0.0)).min_h(px(0.0)).child(list)
                    } else {
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .p(px(28.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .max_w(px(390.0))
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .text_size(px(24.0))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(labels.title),
                                    )
                                    .child(
                                        div()
                                            .text_base()
                                            .text_color(rgb(palette.muted))
                                            .child(labels.detail),
                                    ),
                            )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use wasabi_application::desktop::DesktopRevision;

    #[gpui::test]
    fn headless_window_applies_a_later_lock_without_reviving_prior_state(cx: &mut TestAppContext) {
        let handle = cx.add_window(|_, _| WorkspaceView::new(DesktopSnapshot::unlinked()));
        let locked = DesktopSnapshot {
            revision: DesktopRevision::new(1),
            access: DesktopAccess::VaultLocked { account: None },
        };
        handle
            .update(cx, |view, _, cx| {
                assert_eq!(copy_for(view.snapshot.access).title, "No account linked");
                assert!(view.apply_snapshot(locked, cx));
                assert!(!view.apply_snapshot(DesktopSnapshot::unlinked(), cx));
                assert_eq!(copy_for(view.snapshot.access).title, "Workspace locked");
            })
            .unwrap();
    }
}
