//! Source-only Studio controller proposal. No shell/route/schema wiring.
//! A cancel can only stop a still-pristine local delivery; the text stays.

use std::{num::NonZeroU64, time::Duration};

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, PointerButton, Response};
use wasabi_backend::{
    ConversationId, MessageId,
    application::{Error, LocalApplication, Ticket},
    queued_text_cancel::{
        CancelQueuedText, CancelQueuedTextOutcome as Outcome, CancelQueuedTextReadback as Readback,
        CancelQueuedTextVersion, CancelableQueuedText,
    },
};

const TICK: Duration = Duration::from_millis(30);

/// Ephemeral GUI ownership; the Store uses its own private profile token.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct CancelVisit {
    window: NonZeroU64,
    actor: u128,
    selection: u64,
    chat: ConversationId,
}

#[derive(Default)]
pub(crate) struct ForeignInput {
    pub(crate) edit: bool,
    pub(crate) media: bool,
    pub(crate) forward: bool,
    pub(crate) other: bool,
}

impl CancelVisit {
    // `ordinary_all` must include the real ViewSession-keyed Inbox All route,
    // latest visible chat and no Search/Find/history. Never infer from merely
    // nonarchived membership, or call with the cancel panel's own owner bit.
    pub(crate) fn current(
        window: NonZeroU64,
        actor: u128,
        selection: u64,
        chat: u64,
        ordinary_all: bool,
        input: ForeignInput,
    ) -> Option<Self> {
        let chat = ConversationId::try_from(chat).ok().filter(|id| *id > 0)?;
        (ordinary_all && !input.edit && !input.media && !input.forward && !input.other).then_some(
            Self {
                window,
                actor,
                selection,
                chat,
            },
        )
    }
}

/// Body-free cache hint only. Outbox/timeline/FTS must read the actual row;
/// an accepted request alone is not a projected cancellation or a receipt.
#[derive(Clone, Copy)]
pub(crate) struct RefreshCancelRow {
    visit: CancelVisit,
    pub(crate) chat: ConversationId,
    pub(crate) message: MessageId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Again {
    Changed,
    StillEligible,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Observed {
    Recorded,
    AlreadyRecorded,
    CheckedRecorded,
}

enum Stage {
    Preparing(Ticket<Option<CancelableQueuedText>>),
    PrepareFailed,
    Review(CancelableQueuedText),
    Submitting(CancelQueuedTextVersion, Ticket<Outcome>),
    Unknown(CancelQueuedTextVersion),
    Checking(CancelQueuedTextVersion, Ticket<Readback>),
    FreshReview(Again),
    Terminal(Observed),
    Unavailable,
}

#[derive(Clone, Copy)]
enum Intent {
    Confirm,
    Prepare,
    Check,
    Dismiss,
}

struct Session {
    target: RefreshCancelRow,
    widget: Id,
    stage: Stage,
    armed: bool,
    notice: Option<&'static str>,
}

impl Session {
    fn prepare(target: RefreshCancelRow, app: &LocalApplication) -> Stage {
        match app.prepare_queued_text_cancel(target.chat, target.message) {
            Ok(ticket) => Stage::Preparing(ticket),
            Err(_) => Stage::PrepareFailed,
        }
    }

    fn transition(&mut self, stage: Stage) {
        self.stage = stage;
        self.armed = false;
        self.notice = None;
    }

    fn confirm(&mut self, app: &LocalApplication, now: Option<i64>) -> bool {
        let Stage::Review(review) = &self.stage else {
            return false;
        };
        if !self.armed {
            return false;
        }
        let Some(now_ms) = now.filter(|now| *now >= 0) else {
            self.notice = Some("Couldn't read the local clock. Nothing was requested.");
            return false;
        };
        let expected = review.version;
        match app.cancel_queued_text(CancelQueuedText { expected, now_ms }) {
            Ok(ticket) => {
                // Discard visible text now; the ticket and opaque version
                // suffice for completion or body-free exact readback.
                self.transition(Stage::Submitting(expected, ticket));
                true
            }
            Err(error) => {
                self.armed = false;
                self.notice = Some(match error {
                    Error::QueueFull => "Local storage is busy. No cancellation was accepted.",
                    _ => "Couldn't request cancellation. Nothing was accepted.",
                });
                false
            }
        }
    }
}

struct Detached {
    target: RefreshCancelRow,
    response: Ticket<Outcome>,
}

#[derive(Default)]
pub(crate) struct QueuedCancelPanel {
    epoch: u64,
    modal: Option<Session>,
    detached: Option<Detached>,
    admitted: Option<RefreshCancelRow>,
    terminal: Option<RefreshCancelRow>,
}

impl QueuedCancelPanel {
    pub(crate) fn is_open(&self) -> bool {
        self.modal.is_some()
    }

    /// Invoke only for an explicit exact-row menu action. This starts a read,
    /// never a cancellation. The read may refuse even a cached Queued row.
    pub(crate) fn begin(
        &mut self,
        app: &LocalApplication,
        live: Option<CancelVisit>,
        message: u64,
    ) -> bool {
        let (Some(visit), Some(message), Some(epoch)) = (
            live,
            MessageId::try_from(message).ok().filter(|id| *id > 0),
            self.epoch.checked_add(1),
        ) else {
            return false;
        };
        if self.is_open() || self.detached.is_some() {
            return false;
        }
        self.epoch = epoch;
        let target = RefreshCancelRow {
            visit,
            chat: visit.chat,
            message,
        };
        self.modal = Some(Session {
            target,
            widget: Id::new(("cancel-queued-local-text", visit.window, visit.actor, epoch)),
            stage: Session::prepare(target, app),
            armed: false,
            notice: None,
        });
        true
    }

    /// Run before other overlay/input consumers. A revoked scope has no
    /// further UI effect. Do not poll those tickets in the new owner/window.
    pub(crate) fn retain_owner(&mut self, live: Option<CancelVisit>) -> bool {
        if self
            .detached
            .as_ref()
            .is_some_and(|job| Some(job.target.visit) != live)
        {
            self.detached = None;
        }
        if self.admitted.is_some_and(|hint| Some(hint.visit) != live) {
            self.admitted = None;
        }
        if self.terminal.is_some_and(|hint| Some(hint.visit) != live) {
            self.terminal = None;
        }
        if self
            .modal
            .as_ref()
            .is_some_and(|dialog| Some(dialog.target.visit) != live)
        {
            self.modal = None;
            return true;
        }
        false
    }

    /// Consume immediately after a rendered Confirm can enter the real actor.
    /// Mark a private same-actor/chat cache dirty, not a UI outcome. A result
    /// lost after admission must not leave old delivery/search data forever.
    pub(crate) fn take_admitted(&mut self, live: Option<CancelVisit>) -> Option<RefreshCancelRow> {
        self.admitted
            .take()
            .filter(|target| Some(target.visit) == live)
    }

    pub(crate) fn take_terminal_refresh(
        &mut self,
        live: Option<CancelVisit>,
    ) -> Option<RefreshCancelRow> {
        self.terminal
            .take()
            .filter(|target| Some(target.visit) == live)
    }

    pub(crate) fn poll(&mut self, ctx: &Context, live: Option<CancelVisit>) -> bool {
        if self.retain_owner(live) {
            return true;
        }
        if let Some(detached) = &self.detached {
            let Some(outcome) = detached.response.poll() else {
                ctx.request_repaint_after(TICK);
                return false;
            };
            if matches!(
                outcome,
                Ok(Outcome::CanceledLocally | Outcome::AlreadyCanceledLocally)
            ) {
                self.terminal = Some(detached.target);
            }
            self.detached = None;
            return true;
        }
        let Some(dialog) = &mut self.modal else {
            return false;
        };
        let next = match &dialog.stage {
            Stage::Preparing(ticket) => match ticket.poll() {
                Some(Ok(Some(review))) => Stage::Review(review),
                Some(Ok(None)) => Stage::Unavailable,
                Some(Err(_)) => Stage::PrepareFailed,
                None => {
                    ctx.request_repaint_after(TICK);
                    return false;
                }
            },
            Stage::Submitting(version, ticket) => match ticket.poll() {
                Some(Ok(Outcome::CanceledLocally)) => Stage::Terminal(Observed::Recorded),
                Some(Ok(Outcome::AlreadyCanceledLocally)) => {
                    Stage::Terminal(Observed::AlreadyRecorded)
                }
                Some(Ok(Outcome::Stale)) => Stage::FreshReview(Again::Changed),
                Some(Ok(Outcome::Unavailable)) => Stage::Unavailable,
                Some(Err(_)) => Stage::Unknown(*version),
                None => {
                    ctx.request_repaint_after(TICK);
                    return false;
                }
            },
            Stage::Checking(version, ticket) => match ticket.poll() {
                Some(Ok(Readback::CanceledLocally)) => Stage::Terminal(Observed::CheckedRecorded),
                Some(Ok(Readback::StillEligible)) => Stage::FreshReview(Again::StillEligible),
                Some(Ok(Readback::Stale)) => Stage::FreshReview(Again::Changed),
                Some(Ok(Readback::Unavailable)) => Stage::Unavailable,
                Some(Err(_)) => Stage::Unknown(*version),
                None => {
                    ctx.request_repaint_after(TICK);
                    return false;
                }
            },
            _ => return false,
        };
        if matches!(&next, Stage::Terminal(_)) {
            self.terminal = Some(dialog.target);
        }
        dialog.transition(next);
        true
    }

    fn handle(
        &mut self,
        app: &LocalApplication,
        live: Option<CancelVisit>,
        intent: Intent,
        now: Option<i64>,
    ) {
        if self.retain_owner(live) {
            return;
        }
        if matches!(intent, Intent::Dismiss) {
            if let Some(dialog) = self.modal.take()
                && let Stage::Submitting(_, response) = dialog.stage
            {
                self.detached = Some(Detached {
                    target: dialog.target,
                    response,
                });
            }
            return;
        }
        let Some(dialog) = &mut self.modal else {
            return;
        };
        if !dialog.armed {
            return;
        }
        match intent {
            Intent::Confirm => {
                if dialog.confirm(app, now) {
                    self.admitted = Some(dialog.target);
                }
            }
            Intent::Prepare
                if matches!(&dialog.stage, Stage::PrepareFailed | Stage::FreshReview(_)) =>
            {
                dialog.transition(Session::prepare(dialog.target, app));
            }
            Intent::Check => {
                let Stage::Unknown(version) = &dialog.stage else {
                    return;
                };
                let version = *version;
                match app.read_queued_text_cancel(version) {
                    Ok(ticket) => dialog.transition(Stage::Checking(version, ticket)),
                    Err(_) => {
                        dialog.armed = false;
                        dialog.notice = Some("Couldn't check local status. Nothing was retried.");
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn show(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        live: Option<CancelVisit>,
        now: Option<i64>,
    ) {
        if self.retain_owner(live) {
            return;
        }
        let Some(dialog) = &mut self.modal else {
            return;
        };
        // Strip repeat-generated fake clicks before any egui modal widgets.
        // Keep raw Escape, Tab, pointer events, and IME semantic events.
        ctx.input_mut(|input| input.events.retain(|event| !activation_repeat(event)));
        let fresh = fresh_keyboard_activation(ctx);
        let neutral = neutral_frame(ctx);
        let mut intent = None;
        let modal = egui::Modal::new(dialog.widget).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 60.).clamp(270., 398.));
            ui.heading("Cancel queued text?");
            ui.label("Cancel local delivery. The text stays in history.");
            ui.add_space(6.);
            if let Some(notice) = dialog.notice { ui.label(notice); }
            let action = match &dialog.stage {
                Stage::Preparing(_) => { ui.spinner(); ui.label("Checking the exact queued text…"); None }
                Stage::PrepareFailed => {
                    ui.label("Couldn't read the queued text. No cancellation was requested.");
                    Some(("prepare", "Review current text", Intent::Prepare))
                }
                Stage::Review(review) => {
                    ui.weak("Current local text");
                    egui::ScrollArea::vertical().max_height(180.).show(ui, |ui| { ui.label(&review.text); });
                    Some(("confirm", "Confirm cancellation", Intent::Confirm))
                }
                Stage::Submitting(_, _) => {
                    ui.spinner(); ui.label("Recording the cancellation locally. Closing won't stop an accepted request."); None
                }
                Stage::Unknown(_) => {
                    ui.label("Couldn't confirm whether the cancellation was recorded. Nothing was retried.");
                    Some(("check", "Check local cancellation", Intent::Check))
                }
                Stage::Checking(_, _) => { ui.spinner(); ui.label("Checking local status without changing anything…"); None }
                Stage::FreshReview(reason) => {
                    ui.label(match reason {
                        Again::Changed => "The queued text changed. Review it again before deciding.",
                        Again::StillEligible => "No cancellation was recorded at the last check. Review the current text before deciding again.",
                    });
                    Some(("prepare", "Review current text", Intent::Prepare))
                }
                Stage::Terminal(result) => {
                    ui.label(match result {
                        Observed::Recorded => "Local cancellation recorded. The text stays in history.",
                        Observed::AlreadyRecorded => "A local cancellation was already recorded for this text.",
                        Observed::CheckedRecorded => "Local storage shows this exact reviewed text was canceled.",
                    });
                    None
                }
                Stage::Unavailable => { ui.label("This text is no longer eligible for cancellation. No cancellation was confirmed here."); None }
            };
            ui.add_space(6.);
            ui.horizontal(|ui| {
                let close = match &dialog.stage {
                    Stage::Submitting(..) | Stage::Unknown(_) | Stage::Checking(..) => "Close",
                    Stage::Terminal(_) | Stage::Unavailable => "Done",
                    _ => "Keep queued",
                };
                if let Some((key, label, action)) = action {
                    // Check/Prepare and Confirm must never share a native
                    // focus ID when the modal changes stage.
                    let control = ui.push_id(key, |ui| {
                        ui.add_enabled(dialog.armed, egui::Button::new(label))
                    }).inner;
                    if activated(control, fresh) { intent = Some(action); }
                }
                if activated(ui.button(close), fresh) { intent = Some(Intent::Dismiss); }
            });
        });
        // Backdrop doesn't dismiss or confirm. A popup sees Escape first,
        // and genuine dismissal beats another widget action in this frame.
        if modal.is_top_modal
            && !modal.any_popup_open
            && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
        {
            intent = Some(Intent::Dismiss);
        }
        if let Some(intent) = intent {
            self.handle(app, live, intent, now);
            ctx.request_repaint();
        } else if !dialog.armed && neutral {
            dialog.armed = true;
            ctx.request_repaint();
        }
    }
}

fn activation_repeat(event: &Event) -> bool {
    matches!(
        event,
        Event::Key {
            key: Key::Enter | Key::Space,
            pressed: true,
            repeat: true,
            ..
        }
    )
}

fn fresh_keyboard_activation(ctx: &Context) -> bool {
    ctx.input(|input| {
        !input.key_pressed(Key::Tab)
            && !input.events.iter().any(|event| matches!(event, Event::Ime(_)))
            && input.events.iter().any(|event| matches!(
                event,
                Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat: false, modifiers, .. }
                    if modifiers.matches_exact(Modifiers::NONE)
            ))
    })
}

fn neutral_frame(ctx: &Context) -> bool {
    ctx.input(|input| {
        !input.key_down(Key::Enter)
            && !input.key_down(Key::Space)
            && !input.pointer.primary_down()
            && !input.pointer.secondary_down()
            && !input.events.iter().any(|event| {
                matches!(
                    event,
                    Event::Ime(_)
                        | Event::Key {
                            key: Key::Enter | Key::Space,
                            ..
                        }
                        | Event::PointerButton {
                            button: PointerButton::Primary | PointerButton::Secondary,
                            ..
                        }
                )
            })
    })
}

fn activated(response: Response, fresh: bool) -> bool {
    response.clicked_by(PointerButton::Primary)
        || (fresh && response.clicked() && response.has_focus() && !response.gained_focus())
}

/// Terminal row label comes only from a freshly decoded Store projection.
#[cfg(test)]
fn status_label(delivery: wasabi_backend::Delivery) -> Option<&'static str> {
    (delivery == wasabi_backend::Delivery::CanceledLocally).then_some("Canceled locally")
}

impl super::DurableText {
    pub(crate) fn queued_cancel_dialog_open(&self) -> bool {
        self.queued_cancel.is_open()
    }

    fn queued_cancel_visit(
        &self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
    ) -> Option<CancelVisit> {
        let chat = model.active_id()?;
        let window = NonZeroU64::new(crate::shell::view_session_id(ctx))?;
        let ordinary = ordinary_visible
            && crate::inbox::ordinary_all_route(ctx)
            && self.archive_contains(chat, false)
            && !self.broken
            && !self.controls.applying()
            && model.query.trim().is_empty()
            && model.jump_to.is_none()
            && self.context_chat(chat).is_none()
            && !self.history_pending(chat)
            && !crate::timeline::find_open(ctx, chat)
            && !ctx.input(|input| input.viewport().close_requested());
        CancelVisit::current(
            window,
            self.reading_scope_nonce(),
            crate::shell::selection_generation(ctx),
            chat,
            ordinary,
            ForeignInput {
                edit: self.queued_edit_dialog_open(),
                media: self.image_dialog_open(),
                forward: self.forward_dialog_open(),
                other: self.workspace_forward_batch_open()
                    || self.message_info_open()
                    || self.workspace_pin_set_open()
                    || self.local_reaction_open()
                    || self.rename_dialog_open()
                    || self.group_dialog_open()
                    || self.new_chat_dialog_open()
                    || self.message_stars_open()
                    || crate::timeline::dialog_open(ctx)
                    || crate::command_palette::is_open(ctx),
            },
        )
    }

    pub(crate) fn may_cancel_latest_text(
        &self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
    ) -> bool {
        !self.queued_cancel_dialog_open()
            && self
                .queued_cancel_visit(ctx, model, ordinary_visible)
                .is_some()
    }

    pub(crate) fn begin_queued_text_cancel(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
        message: u64,
    ) {
        let live = self.queued_cancel_visit(ctx, model, ordinary_visible);
        let exact_row = model.active_chat().is_some_and(|chat| {
            chat.messages
                .iter()
                .any(|row| row.id == message && self.is_queued_text_candidate(row))
        });
        if exact_row && self.queued_cancel.begin(&self.app, live, message) {
            ctx.memory_mut(|memory| memory.close_popup());
            ctx.request_repaint();
        }
    }

    pub(crate) fn prune_queued_text_cancel(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
    ) {
        let live = self.queued_cancel_visit(ctx, model, ordinary_visible);
        if self.queued_cancel.retain_owner(live) {
            ctx.request_repaint();
        }
    }

    pub(crate) fn finish_queued_text_cancel(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
    ) {
        let live = self.queued_cancel_visit(ctx, model, ordinary_visible);
        if self.queued_cancel.poll(ctx, live) {
            ctx.request_repaint();
        }
        if let Some(hint) = self.queued_cancel.take_terminal_refresh(live)
            && hint.message > 0
            && let Ok(chat) = u64::try_from(hint.chat)
            && self.chats.contains_key(&chat)
        {
            self.refresh_queued_text_history(chat);
            ctx.request_repaint();
        }
        self.queued_cancel
            .show(&self.app, ctx, live, super::now_millis());
        if let Some(hint) = self.queued_cancel.take_admitted(live)
            && hint.message > 0
            && let Ok(chat) = u64::try_from(hint.chat)
        {
            self.mark_queued_text_cache_dirty(chat);
        }
        if !self.queued_mutation_open()
            && let Some(visit) = live
            && let Ok(chat) = u64::try_from(visit.chat)
            && self
                .chats
                .get(&chat)
                .is_some_and(|state| state.queued_text_dirty)
        {
            self.refresh_queued_text_history(chat);
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests;
