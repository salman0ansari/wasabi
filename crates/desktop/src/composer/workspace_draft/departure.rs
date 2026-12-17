//! Deliberate navigation warning only. No storage, auto-save or dispatch.

use std::rc::{Rc, Weak};

use gpui::{App, CursorStyle, Div, FocusHandle, Role, Window, div, prelude::*, px, rgb};

use super::{WorkspaceDraftApproval, WorkspaceDraftMount};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftDepartureKind {
    Unsaved,
    Composing,
    Saving,
    SaveUnconfirmed,
    Queueing,
    QueueUnconfirmed,
}

impl DraftDepartureKind {
    fn detail(self) -> &'static str {
        match self {
            Self::Unsaved => "Leaving drops edits you haven’t saved.",
            Self::Composing => "Leaving drops unfinished text and any unsaved edits.",
            Self::Saving => {
                "An active save may finish. Leaving drops edits that save didn’t include."
            }
            Self::SaveUnconfirmed => {
                "The save wasn’t confirmed. Leaving drops edits that exist only in this window."
            }
            Self::Queueing => {
                "The local queue action may still finish. Leaving drops edits that exist only in this window."
            }
            Self::QueueUnconfirmed => {
                "The saved draft needs a fresh read. Leaving drops edits that exist only in this window."
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftDepartureChoice {
    KeepEditing,
    DiscardLocalEdits,
}

/// A presentation snapshot, not permission to discard or change a draft.
/// Keep only one for the pending native Back/Open. Do not reuse it after
/// another keystroke, writer acknowledgement or viewport replacement.
#[derive(Clone)]
pub struct DraftDepartureReview {
    approval: Weak<WorkspaceDraftApproval>,
    epoch: u64,
    kind: DraftDepartureKind,
}

impl DraftDepartureReview {
    pub fn kind(&self) -> DraftDepartureKind {
        self.kind
    }

    /// Two explicit choices whose callbacks are required to recheck this
    /// exact review against the current mount. Rendering never changes data.
    pub fn panel(
        &self,
        window: &Window,
        chosen: impl Fn(DraftDepartureChoice, &DraftDepartureReview, &mut Window, &mut App) + 'static,
    ) -> Div {
        self.panel_with_focus(window, None, chosen)
    }

    pub(crate) fn panel_with_focus(
        &self,
        window: &Window,
        focus: Option<(&FocusHandle, &FocusHandle)>,
        chosen: impl Fn(DraftDepartureChoice, &DraftDepartureReview, &mut Window, &mut App) + 'static,
    ) -> Div {
        let colors = crate::Palette::for_window(window);
        let chosen = Rc::new(chosen);
        let pick = |id: &'static str, label: &'static str, choice| {
            let chosen = chosen.clone();
            let review = self.clone();
            let accent = colors.accent;
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .focusable()
                .tab_stop(true)
                .when_some(
                    focus.map(|(keep, discard)| match choice {
                        DraftDepartureChoice::KeepEditing => keep,
                        DraftDepartureChoice::DiscardLocalEdits => discard,
                    }),
                    |button, handle| button.track_focus(handle),
                )
                .cursor(CursorStyle::PointingHand)
                .px_2()
                .py_1()
                .border_1()
                .rounded_md()
                .border_color(rgb(colors.border))
                .focus_visible(move |style| style.border_color(rgb(accent)))
                .child(label)
                .on_click(move |_, window, cx| chosen(choice, &review, window, cx))
        };
        div().w_full().flex_none().child(
            div()
                .id("wasabi-draft-departure-review")
                .role(Role::Group)
                .aria_label("Leave this draft?")
                .bg(rgb(colors.panel))
                .border_1()
                .border_color(rgb(colors.border))
                .rounded_md()
                .p(px(10.))
                .flex()
                .flex_col()
                .gap_2()
                .child(div().child("Leave this draft?"))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(colors.muted))
                        .child(self.kind.detail()),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(pick(
                            "keep-editing-draft",
                            "Keep editing",
                            DraftDepartureChoice::KeepEditing,
                        ))
                        .child(pick(
                            "discard-local-draft-edits",
                            "Discard local edits",
                            DraftDepartureChoice::DiscardLocalEdits,
                        )),
                ),
        )
    }
}

impl WorkspaceDraftMount {
    /// Read only the exact active editor/viewport. Lock or authority loss
    /// takes the ordinary retirement path without a leave prompt.
    pub fn departure_review(&self, cx: &App) -> Option<DraftDepartureReview> {
        if !self.approval.current(cx) {
            return None;
        }
        let editor = self.editor.as_ref()?.read(cx);
        let kind = editor.draft_save.as_ref()?.departure_kind(&editor.buffer)?;
        Some(DraftDepartureReview {
            approval: Rc::downgrade(&self.approval),
            epoch: editor.input_epoch,
            kind,
        })
    }

    /// Validate a deliberate response immediately before the root enqueues
    /// Open or performs Back. A changed review stays local; it does not
    /// authorize discarding new edits or a separately mounted draft.
    pub fn matches_departure_review(&self, review: &DraftDepartureReview, cx: &App) -> bool {
        let Some(original) = review.approval.upgrade() else {
            return false;
        };
        if !Rc::ptr_eq(&original, &self.approval) || !original.current(cx) {
            return false;
        }
        let Some(editor) = self.editor.as_ref().map(|entity| entity.read(cx)) else {
            return false;
        };
        editor.input_epoch != u64::MAX
            && editor.input_epoch == review.epoch
            && editor
                .draft_save
                .as_ref()
                .and_then(|save| save.departure_kind(&editor.buffer))
                == Some(review.kind)
    }
}
