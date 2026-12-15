//! Detached source: local Workspace pinned-message banner and read-only cover.
//! This controller does not own `Model`, the main timeline, or actor I/O.
use eframe::egui::{self, Context, Id, Key, Modifiers, RichText, Ui};
use std::num::NonZeroU128;
use wasabi_backend::{ConversationId, MessageContext, MessageId};

pub(super) const CONTEXT_RADIUS: usize = 8;
pub(super) const SUMMARY_BYTES: usize = 160;
const PREVIEW_BYTES: usize = 640;

/// All identities are issued by the app, not reconstructed from row positions.
/// actor_epoch changes even if reopening the same profile in the same view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PinVisit {
    pub actor_epoch: NonZeroU128,
    pub view_session: u64,
    pub selection: u64,
    pub chat: ConversationId,
    pub pane: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PinTarget {
    None,
    Saved(MessageId),
    Unavailable,
}

pub(super) struct PinState<V> {
    pub version: V,
    pub target: PinTarget,
}

pub(super) struct PinSnapshot<V> {
    pub state: PinState<V>,
    pub summary: Option<String>,
}

pub(super) enum RevealAnswer<V> {
    Exact {
        state: PinState<V>,
        context: MessageContext,
    },
    Stale(PinState<V>),
    Unavailable(PinState<V>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadFailure {
    Busy,
    Unavailable,
}

/// App derives this before actor-result adoption and again before paint.
/// Its own inspector is not a foreign owner. While pending, never consume
/// input to compute this predicate: let the current editor handle its event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Foreground {
    Free,
    OtherOwner,
}

/// Owned former focus only. The host may restore it after explicit close
/// only if this visit and widget ownership still hold, with no competing
/// focus or modal. A revoked/stale inspector never restores focus.
#[derive(Clone, Copy)]
pub(super) struct FocusBookmark {
    pub visit: PinVisit,
    pub widget: Id,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    pub visit: PinVisit,
    serial: u64,
}

pub(super) struct ClosedInspector {
    pub restore_focus: Option<FocusBookmark>,
    cover_focus: Option<[Id; 2]>,
}

pub(super) struct RevealRequest<V> {
    pub stamp: Stamp,
    pub expected_version: V,
}

pub(super) enum BannerIntent<V> {
    Retry(PinVisit),
    Reveal {
        visit: PinVisit,
        expected_version: V,
        target: MessageId,
    },
    Remove {
        visit: PinVisit,
        expected_version: V,
    },
}

enum Marker<V> {
    Inactive,
    Pending(Stamp, bool),
    Known(PinSnapshot<V>),
    Failed(ReadFailure),
}

struct Pending<V> {
    stamp: Stamp,
    version: V,
    target: MessageId,
    focus: Option<FocusBookmark>,
}

struct PreviewRow {
    ordering: std::cmp::Ordering,
    text: String,
}

struct Inspector {
    stamp: Stamp,
    rows: Vec<PreviewRow>,
    focus: Option<FocusBookmark>,
}

enum Reveal<V> {
    Idle,
    Pending(Pending<V>),
    Open(Inspector),
}

pub(super) struct WorkspaceMessagePin<V> {
    visit: Option<PinVisit>,
    serial: u64,
    marker: Marker<V>,
    reveal: Reveal<V>,
}

impl<V> Default for WorkspaceMessagePin<V> {
    fn default() -> Self {
        Self {
            visit: None,
            serial: 0,
            marker: Marker::Inactive,
            reveal: Reveal::Idle,
        }
    }
}

impl<V: Clone + Eq> WorkspaceMessagePin<V> {
    fn stamp(&mut self, visit: PinVisit) -> Option<Stamp> {
        self.serial = self.serial.checked_add(1)?;
        Some(Stamp {
            visit,
            serial: self.serial,
        })
    }

    /// Supply None outside the owned explicit SQLite Workspace/direct/latest
    /// route; the backend still proves local creation origin. No call on
    /// identical idle frames; never reuse a matching numeric chat on reentry.
    pub(super) fn sync_visit(&mut self, next: Option<PinVisit>) -> Option<Stamp> {
        let next = next.filter(|visit| visit.chat > 0 && visit.view_session != 0);
        if self.visit == next {
            return None;
        }
        self.visit = next;
        self.marker = Marker::Inactive;
        self.reveal = Reveal::Idle;
        self.request_read(next?)
    }

    fn request_read(&mut self, visit: PinVisit) -> Option<Stamp> {
        let Some(stamp) = self.stamp(visit) else {
            self.marker = Marker::Failed(ReadFailure::Unavailable);
            return None;
        };
        self.marker = Marker::Pending(stamp, self.has_banner(visit));
        Some(stamp)
    }

    pub(super) fn retry(&mut self, visit: PinVisit, foreground: Foreground) -> Option<Stamp> {
        if self.visit != Some(visit)
            || foreground != Foreground::Free
            || !matches!(self.marker, Marker::Failed(_))
        {
            return None;
        }
        self.request_read(visit)
    }

    /// Only after the current profile accepts a real explicit CAS ticket,
    /// or reports an authoritative external pin change. Actor code schedules
    /// one ordered read after the mutation if the acknowledgement is unsure.
    /// Never call this for a rejected queue or an optimistic click.
    pub(super) fn invalidate_after_accepted_change(&mut self, visit: PinVisit) -> Option<Stamp> {
        if self.visit != Some(visit) {
            return None;
        }
        self.reveal = Reveal::Idle;
        self.request_read(visit)
    }

    pub(super) fn finish_read(
        &mut self,
        stamp: Stamp,
        answer: Result<PinSnapshot<V>, ReadFailure>,
    ) {
        if self.visit != Some(stamp.visit)
            || !matches!(self.marker, Marker::Pending(pending, _) if pending == stamp)
        {
            return;
        }
        self.marker = match answer {
            Ok(snapshot) if snapshot_valid(&snapshot) => Marker::Known(snapshot),
            Ok(_) => Marker::Failed(ReadFailure::Unavailable),
            Err(error) => Marker::Failed(error),
        };
    }

    /// Old activations do not become a fresh command, even if the active
    /// conversation and the requested target have the same numeric IDs.
    pub(super) fn begin_reveal(
        &mut self,
        visit: PinVisit,
        expected: &V,
        target: MessageId,
        foreground: Foreground,
        previous_focus: Option<FocusBookmark>,
    ) -> Option<RevealRequest<V>> {
        let Marker::Known(snapshot) = &self.marker else {
            return None;
        };
        if self.visit != Some(visit)
            || foreground != Foreground::Free
            || !matches!(self.reveal, Reveal::Idle)
            || snapshot.state.version != *expected
            || snapshot.state.target != PinTarget::Saved(target)
        {
            return None;
        }
        let stamp = self.stamp(visit)?;
        self.reveal = Reveal::Pending(Pending {
            stamp,
            version: expected.clone(),
            target,
            focus: previous_focus.filter(|focus| focus.visit == visit),
        });
        Some(RevealRequest {
            stamp,
            expected_version: expected.clone(),
        })
    }

    /// Call before polling or showing on inputs owned by another layer.
    /// In-flight reads can finish at the actor, but they lose UI authority.
    pub(super) fn yield_foreground(&mut self, foreground: Foreground) {
        if foreground == Foreground::OtherOwner {
            self.reveal = Reveal::Idle;
        }
    }

    pub(super) fn finish_reveal(
        &mut self,
        stamp: Stamp,
        answer: Result<RevealAnswer<V>, ReadFailure>,
        foreground: Foreground,
    ) {
        self.yield_foreground(foreground);
        let Reveal::Pending(pending) = &self.reveal else {
            return;
        };
        if self.visit != Some(stamp.visit) || pending.stamp != stamp {
            return;
        }

        let Reveal::Pending(pending) = std::mem::replace(&mut self.reveal, Reveal::Idle) else {
            unreachable!("stamp checked above")
        };
        match answer {
            Ok(RevealAnswer::Exact { state, context })
                if state.version == pending.version
                    && state.target == PinTarget::Saved(pending.target) =>
            {
                if let Some((rows, summary)) =
                    project_exact(context, stamp.visit.chat, pending.target)
                {
                    self.marker = Marker::Known(PinSnapshot { state, summary });
                    self.reveal = Reveal::Open(Inspector {
                        stamp,
                        rows,
                        focus: pending.focus,
                    });
                } else {
                    self.marker = Marker::Failed(ReadFailure::Unavailable);
                }
            }
            Ok(RevealAnswer::Unavailable(state))
                if state.version == pending.version && state.target == PinTarget::Unavailable =>
            {
                self.marker = Marker::Known(PinSnapshot {
                    state,
                    summary: None,
                });
            }
            // A summary-free definitive absence or unavailable state is
            // useful, but a different saved pin requires its own read.
            // No old body or automatic reveal is carried across this change.
            Ok(RevealAnswer::Stale(state)) if !matches!(state.target, PinTarget::Saved(_)) => {
                self.marker = Marker::Known(PinSnapshot {
                    state,
                    summary: None,
                });
            }
            Ok(_) => self.marker = Marker::Failed(ReadFailure::Unavailable),
            Err(error) => self.marker = Marker::Failed(error),
        }
    }

    /// Shell uses this only for the distinct read-only cover. Pending is
    /// intentionally false: no suppression of editing or reading samples.
    pub(super) fn covers_chat(&self, visit: PinVisit) -> bool {
        self.visit == Some(visit)
            && matches!(&self.reveal, Reveal::Open(inspector) if inspector.stamp.visit == visit)
    }

    /// Respects the old chat and leaves its Model, viewport, reading and
    /// composer untouched. No call to Return to latest or any store command.
    pub(super) fn close(&mut self, visit: PinVisit) -> Option<ClosedInspector> {
        if !self.covers_chat(visit) {
            return None;
        }
        let Reveal::Open(inspector) = std::mem::replace(&mut self.reveal, Reveal::Idle) else {
            unreachable!("cover checked above")
        };
        Some(ClosedInspector {
            restore_focus: inspector.focus,
            cover_focus: None,
        })
    }

    /// Paint nothing for No pin. The stable owned workspace header extent
    /// stays fixed as a read or cover opens/closes; do not collapse that
    /// extent in response to this predicate.
    pub(super) fn has_banner(&self, visit: PinVisit) -> bool {
        self.visit == Some(visit)
            && !matches!(
                &self.marker,
                Marker::Inactive
                    | Marker::Pending(_, false)
                    | Marker::Known(PinSnapshot {
                        state: PinState {
                            target: PinTarget::None,
                            ..
                        },
                        ..
                    })
            )
    }

    pub(super) fn allows_removal(
        &self,
        visit: PinVisit,
        expected: &V,
        foreground: Foreground,
    ) -> bool {
        self.visit == Some(visit)
            && foreground == Foreground::Free
            && matches!(self.reveal, Reveal::Idle)
            && matches!(&self.marker, Marker::Known(snapshot)
                if snapshot.state.version == *expected && snapshot.state.target != PinTarget::None)
    }

    pub(super) fn banner(
        &self,
        ui: &mut Ui,
        visit: PinVisit,
        foreground: Foreground,
        allow_remove: bool,
        reveal_pressed: &mut bool,
    ) -> Option<BannerIntent<V>> {
        if !self.has_banner(visit) {
            return None;
        }
        let ready = foreground == Foreground::Free && matches!(self.reveal, Reveal::Idle);
        ui.push_id(("workspace-message-pin", visit), |ui| {
            ui.horizontal(|ui| match &self.marker {
                Marker::Known(snapshot) => match snapshot.state.target {
                    PinTarget::Saved(target) => {
                        let reveal =
                            ui.add_enabled(ready, egui::Button::new("View pinned message"));
                        *reveal_pressed = reveal.is_pointer_button_down_on();
                        if reveal.clicked() {
                            return Some(BannerIntent::Reveal {
                                visit,
                                expected_version: snapshot.state.version.clone(),
                                target,
                            });
                        }
                        if allow_remove
                            && ui
                                .add_enabled(ready, egui::Button::new("Remove pin").frame(false))
                                .clicked()
                        {
                            return Some(BannerIntent::Remove {
                                visit,
                                expected_version: snapshot.state.version.clone(),
                            });
                        }
                        if matches!(self.reveal, Reveal::Pending(_)) {
                            ui.spinner();
                            ui.label("Opening…");
                        }
                        if let Some(label) = &snapshot.summary {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(excerpt(label, SUMMARY_BYTES)).weak(),
                                )
                                .truncate(),
                            );
                        }
                        None
                    }
                    PinTarget::Unavailable => {
                        ui.label("Pinned message unavailable");
                        (allow_remove
                            && ui
                                .add_enabled(ready, egui::Button::new("Remove pin"))
                                .clicked())
                        .then(|| BannerIntent::Remove {
                            visit,
                            expected_version: snapshot.state.version.clone(),
                        })
                    }
                    PinTarget::None => None,
                },
                Marker::Pending(_, _) => {
                    ui.spinner();
                    ui.label("Checking pin…");
                    None
                }
                Marker::Failed(error) => {
                    ui.label(match error {
                        ReadFailure::Busy => "Pinned message check is busy",
                        ReadFailure::Unavailable => "Couldn't read the pinned message",
                    });
                    ui.add_enabled(ready, egui::Button::new("Retry pinned message"))
                        .clicked()
                        .then_some(BannerIntent::Retry(visit))
                }
                Marker::Inactive => None,
            })
            .inner
        })
        .inner
    }

    /// Host calls only after establishing the exclusive foreground scope.
    /// No autofocus, global Enter binding, context jump, or body actions.
    pub(super) fn inspector(
        &mut self,
        ctx: &Context,
        visit: PinVisit,
        foreground: Foreground,
    ) -> Option<ClosedInspector> {
        self.yield_foreground(foreground);
        let Reveal::Open(inspector) = &self.reveal else {
            return None;
        };
        if self.visit != Some(visit) || inspector.stamp.visit != visit {
            return None;
        }
        let id = Id::new((
            "workspace-pinned-message-inspector",
            visit,
            inspector.stamp.serial,
        ));
        let modal = egui::Modal::new(id).show(ctx, |ui| {
            ui.set_max_width(410.);
            ui.heading("Pinned message");
            ui.label(RichText::new("Saved in this workspace").weak());
            ui.separator();
            if let Some(anchor) = inspector.rows.iter().find(|row| row.ordering.is_eq()) {
                ui.label(RichText::new("Pinned").strong());
                egui::ScrollArea::vertical()
                    .id_salt(id.with("pin"))
                    .max_height(140.)
                    .show(ui, |ui| {
                        ui.label(RichText::new(&anchor.text).strong());
                    });
            }
            egui::ScrollArea::vertical()
                .id_salt(id.with("context"))
                .max_height(220.)
                .show(ui, |ui| {
                    for (ordering, label) in [
                        (std::cmp::Ordering::Less, "Before"),
                        (std::cmp::Ordering::Greater, "After"),
                    ] {
                        let mut rows = inspector
                            .rows
                            .iter()
                            .filter(|row| row.ordering == ordering)
                            .peekable();
                        if rows.peek().is_some() {
                            ui.label(RichText::new(label).strong());
                        }
                        for row in rows {
                            ui.label(RichText::new(&row.text).weak());
                            ui.add_space(5.);
                        }
                    }
                });
            ui.separator();
            let close = ui.button("Close pinned message");
            (close.clicked(), close.id)
        });
        let explicit_close = modal.is_top_modal
            && !modal.any_popup_open
            && (modal.inner.0
                || modal
                    .backdrop_response
                    .clicked_by(egui::PointerButton::Primary)
                || ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)));
        let mut closed = explicit_close.then(|| self.close(visit)).flatten()?;
        closed.cover_focus = Some([modal.inner.1, modal.backdrop_response.id]);
        Some(closed)
    }
}

fn snapshot_valid<V>(snapshot: &PinSnapshot<V>) -> bool {
    match snapshot.state.target {
        PinTarget::Saved(id) => {
            id > 0
                && snapshot
                    .summary
                    .as_ref()
                    .is_none_or(|text| text.len() <= SUMMARY_BYTES && !text.trim().is_empty())
        }
        PinTarget::None | PinTarget::Unavailable => snapshot.summary.is_none(),
    }
}

fn project_exact(
    context: MessageContext,
    chat: ConversationId,
    target: MessageId,
) -> Option<(Vec<PreviewRow>, Option<String>)> {
    if context.anchor != target
        || context.rows.len() > 2 * CONTEXT_RADIUS + 1
        || context
            .rows
            .iter()
            .any(|row| row.id <= 0 || row.conversation != chat)
        || !context.rows.windows(2).all(|pair| pair[0].id < pair[1].id)
    {
        return None;
    }
    let index = context.rows.iter().position(|row| row.id == target)?;
    let row = &context.rows[index];
    if index > CONTEXT_RADIUS
        || context.rows.len() - index - 1 > CONTEXT_RADIUS
        || row.body.trim().is_empty()
    {
        return None;
    }
    #[cfg(target_os = "linux")]
    if row.image.is_some() {
        return None;
    }
    let summary = excerpt(&row.body, SUMMARY_BYTES);
    let summary = (!summary.trim().is_empty()).then_some(summary);
    Some((
        context
            .rows
            .into_iter()
            .map(|row| {
                #[cfg(target_os = "linux")]
                let text = if row.image.is_some() {
                    "Saved image".into()
                } else {
                    excerpt(&row.body, PREVIEW_BYTES)
                };
                #[cfg(not(target_os = "linux"))]
                let text = excerpt(&row.body, PREVIEW_BYTES);
                PreviewRow {
                    ordering: row.id.cmp(&target),
                    text,
                }
            })
            .collect(),
        summary,
    ))
}

/// Bound before painting, flatten controls/newlines without splitting UTF-8.
fn excerpt(text: &str, limit: usize) -> String {
    let mut out = String::new();
    for ch in text.chars().map(|ch| {
        if ch.is_whitespace() || ch.is_control() {
            ' '
        } else {
            ch
        }
    }) {
        if out.len() + ch.len_utf8() > limit {
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests;

mod actor;
pub(crate) use actor::BANNER_HEIGHT;
pub(super) use actor::WorkspacePinUi;
