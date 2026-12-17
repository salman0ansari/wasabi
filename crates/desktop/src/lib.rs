//! Native desktop views. Rendering only reads an already applied projection.

pub mod anchor;
pub mod composer;
pub mod thread;

use gpui::{Context, Div, Entity, IntoElement, Window, WindowAppearance, div, prelude::*, px, rgb};
use wasabi_application::{
    desktop::{DesktopAccess, DesktopRevision, DesktopSnapshot},
    desktop_thread::SavedThreadVisit,
};

use thread::{ReadSavedPage, SavedThreadView};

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
}

impl WorkspaceView {
    pub fn new(snapshot: DesktopSnapshot) -> Self {
        Self {
            snapshot,
            saved_thread: None,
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
        if expected != self.snapshot.revision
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
        if self.retire_saved_thread(cx) {
            cx.notify();
        }
    }

    fn retire_saved_thread(&mut self, cx: &mut Context<Self>) -> bool {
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

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window);
        let labels = copy_for(self.snapshot.access);
        let wide = window.viewport_size().width >= px(720.0);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.ink))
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
                            .text_sm()
                            .text_color(rgb(palette.accent))
                            .child(labels.badge),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .when(wide, |body| body.child(sidebar(&palette)))
                    .child(if let Some(thread) = &self.saved_thread {
                        div()
                            .flex()
                            .flex_1()
                            .min_h(px(0.0))
                            .min_w(px(0.0))
                            .child(thread.clone())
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
