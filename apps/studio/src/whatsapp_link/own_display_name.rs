//! Explicit review of the connected own-account display name. The only
//! displayed authority is a typed app-state observation from the companion.
use std::sync::atomic::Ordering;

use crate::shell;
use eframe::egui::{self, Context, Id, Key};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{
        DisplayNameAccess, DisplayNameAction, DisplayNameOutcome, DisplayNameSnapshot,
        DisplayNameTicket, MAX_DISPLAY_NAME, Scope, valid_display_name,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Review,
    Replace,
}

struct Review {
    ticket: DisplayNameTicket,
    snapshot: DisplayNameSnapshot,
    proposed: String,
}

impl Review {
    fn can_replace(&self) -> bool {
        self.snapshot.access.remaining().is_some()
            && valid_display_name(&self.proposed)
            && self.snapshot.name.as_deref() != Some(self.proposed.as_str())
    }

    fn last_observed(&self, ui: &mut egui::Ui) {
        if let Some(name) = &self.snapshot.name {
            ui.label("Last observed on this connection:");
            name_label(ui, name);
        } else {
            ui.label("No display name was observed on this connection.");
        }
    }
}

enum Phase {
    Waiting,
    Edit(Review),
    Confirm(Review),
    Observed(String),
    Note(&'static str),
}

struct View {
    ctx: Context,
    editor: Id,
    window: u64,
    epoch: u64,
    scope: Scope,
    armed: bool,
    phase: Phase,
}

impl View {
    fn current(&self, ctx: &Context, worker: &Session) -> bool {
        self.window == shell::view_session_id(ctx)
            && self.epoch == worker.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(), Status::Linked(scope) if scope == self.scope)
            && !ctx.input(|input| input.viewport().close_requested())
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.ctx
            .data_mut(|data| data.remove::<egui::text_edit::TextEditState>(self.editor));
        self.ctx
            .memory_mut(|memory| memory.surrender_focus(self.editor));
    }
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    pending: Option<(DisplayNameTicket, Request)>,
    view: Option<View>,
}

enum Click {
    None,
    Read,
    Review,
    Confirm,
    Back,
}

impl Panel {
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn close(&mut self) {
        self.view = None;
    }

    fn request(&mut self, worker: &Session, scope: Scope, action: DisplayNameAction) -> Phase {
        let kind = match &action {
            DisplayNameAction::Read => Request::Review,
            DisplayNameAction::Replace { .. } => Request::Replace,
        };
        if self.pending() {
            return Phase::Waiting;
        }
        let Some(ticket) = worker.own_display_name(scope, action) else {
            return Phase::Note(
                "Couldn’t send this request to the linked session. Wasabi won’t retry it.",
            );
        };
        self.pending = Some((ticket, kind));
        Phase::Waiting
    }

    pub(super) fn open(&mut self, ctx: &Context, worker: &Session) {
        let Status::Linked(scope) = worker.status() else {
            return;
        };
        if self.pending()
            || self.is_open()
            || !worker.live.load(Ordering::Acquire)
            || ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
        {
            return;
        }
        let window = shell::view_session_id(ctx);
        self.epoch = Some(worker.epoch);
        self.view = Some(View {
            ctx: ctx.clone(),
            editor: Id::new(("own-whatsapp-display-name-editor", window, worker.epoch)),
            window,
            epoch: worker.epoch,
            scope,
            armed: false,
            phase: self.request(worker, scope, DisplayNameAction::Read),
        });
        ctx.request_repaint();
    }

    pub(super) fn poll(&mut self, ctx: &Context, worker: Option<&Session>) {
        let epoch = worker.map(|session| session.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.pending = None;
            self.close();
        }
        let Some(worker) = worker else {
            return;
        };
        let Ok(reply) = worker.display_name_results.try_recv() else {
            return;
        };
        let Some((ticket, kind)) = self.pending.filter(|(ticket, _)| *ticket == reply.ticket)
        else {
            return;
        };
        self.pending = None;
        if let Some(view) = self.view.as_mut()
            && view.scope == ticket.scope
            && view.current(ctx, worker)
            && !ctx.input(|input| input.key_pressed(Key::Escape))
            && matches!(view.phase, Phase::Waiting)
        {
            view.armed = false;
            view.phase = match (kind, reply.outcome) {
                (Request::Review, DisplayNameOutcome::Reviewed(snapshot)) => Phase::Edit(Review {
                    ticket,
                    snapshot,
                    proposed: String::new(),
                }),
                (Request::Replace, DisplayNameOutcome::Observed(name)) => Phase::Observed(name),
                (Request::Replace, DisplayNameOutcome::Stale) => {
                    Phase::Note("This review is out of date. No replacement was started.")
                }
                (_, DisplayNameOutcome::NotStarted) => {
                    Phase::Note("No WhatsApp display-name request was started.")
                }
                _ => Phase::Note(
                    "The change isn’t confirmed. Wasabi won’t repeat it. Check your profile in WhatsApp on your phone.",
                ),
            };
        }
        ctx.request_repaint();
    }

    pub(super) fn show(&mut self, ctx: &Context, worker: Option<&Session>) {
        let (Some(mut view), Some(worker)) = (self.view.take(), worker) else {
            return;
        };
        if !view.current(ctx, worker) || ctx.input(|input| input.key_pressed(Key::Escape)) {
            return;
        }
        let modal = egui::Modal::new(Id::new((
            "own-whatsapp-display-name",
            view.window,
            view.epoch,
        )))
        .show(ctx, |ui| {
            ui.set_width(414.0);
            ui.heading("My WhatsApp display name");
            let mut action = Click::None;
            match &mut view.phase {
                Phase::Waiting => {
                    ui.label("Waiting for the linked session. Closing this panel doesn’t undo an accepted request.");
                }
                Phase::Edit(review) => {
                    review.last_observed(ui);
                    ui.weak("This name is for your WhatsApp account, not the name of this device.");
                    match (review.snapshot.access, review.snapshot.access.remaining()) {
                        (DisplayNameAccess::Ready(_), Some(remaining)) => {
                            ctx.request_repaint_after(remaining);
                            ui.add(egui::TextEdit::singleline(&mut review.proposed)
                                .id(view.editor)
                                .desired_width(390.0)
                                .char_limit(MAX_DISPLAY_NAME)
                                .hint_text("New display name"));
                            let proceed = ui.add_enabled(review.can_replace(),
                                egui::Button::new("Review new display name"));
                            if fresh_activation(ctx, &proceed) {
                                action = Click::Review;
                            }
                        }
                        (DisplayNameAccess::Ready(_), None) => {
                            ui.label("This review expired. Check the latest observation before making a change.");
                        }
                        (DisplayNameAccess::Pending, _) => {
                            ui.label("An earlier change isn’t confirmed. Wasabi won’t send another change from this link. Check your profile in WhatsApp.");
                        }
                        (DisplayNameAccess::Unavailable, _) => {
                            ui.label("Changing this name is unavailable from the current link.");
                        }
                    }
                }
                Phase::Confirm(review) => {
                    if let Some(remaining) = review.snapshot.access.remaining() {
                        ctx.request_repaint_after(remaining);
                    }
                    review.last_observed(ui);
                    ui.label("Replace the display name on this WhatsApp account with:");
                    name_label(ui, &review.proposed);
                    ui.weak("People on WhatsApp may see this name. No other profile setting will change.");
                    if !review.can_replace() {
                        ui.label("This review expired. Check the latest observation again.");
                    }
                    let confirm = ui.add_enabled(view.armed && review.can_replace() && !self.pending(),
                        egui::Button::new("Confirm display-name change"));
                    if fresh_activation(ctx, &confirm) {
                        action = Click::Confirm;
                    }
                }
                Phase::Observed(name) => {
                    ui.label("WhatsApp reported this display name on the linked account:");
                    name_label(ui, name);
                }
                Phase::Note(note) => { ui.label(*note); }
            }
            if !self.pending()
                && fresh_activation(ctx, &ui.button("Check latest observation"))
                && matches!(action, Click::None)
            {
                action = Click::Read;
            }
            if ui.button("Back to connection").clicked() { Click::Back } else { action }
        });
        if modal.should_close() || matches!(modal.inner, Click::Back) {
            return;
        }
        let phase = std::mem::replace(
            &mut view.phase,
            Phase::Note("No display-name change was submitted."),
        );
        view.phase = match (modal.inner, phase) {
            (Click::Read, _) if view.current(ctx, worker) => {
                view.armed = false;
                self.request(worker, view.scope, DisplayNameAction::Read)
            }
            (Click::Review, Phase::Edit(review)) if review.can_replace() => {
                view.armed = false;
                ctx.request_repaint();
                Phase::Confirm(review)
            }
            (Click::Confirm, Phase::Confirm(review))
                if view.current(ctx, worker) && view.armed && review.can_replace() =>
            {
                view.armed = false;
                self.request(
                    worker,
                    view.scope,
                    DisplayNameAction::Replace {
                        reviewed: review.ticket.sequence,
                        name: review.proposed,
                    },
                )
            }
            (_, phase) => phase,
        };
        if !view.armed
            && matches!(view.phase, Phase::Confirm(_))
            && ctx.input(|i| {
                i.raw.events.is_empty()
                    && !i.pointer.any_down()
                    && !i.key_down(Key::Enter)
                    && !i.key_down(Key::Space)
            })
        {
            view.armed = true;
            ctx.request_repaint();
        }
        self.view = Some(view);
    }
}

fn name_label(ui: &mut egui::Ui, name: &str) {
    ui.add(egui::Label::new(egui::RichText::new(name).strong()).selectable(false));
}
