//! Separate, exact review for edits of own direct text or a sender revoke. The
//! user's unsent composer draft and saved row are not edited by this view.
use eframe::egui::{self, Context, Id, Key};
use std::{sync::atomic::Ordering, time::Duration};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::own_mutations::{Action, Authorized, Kind, Review},
};

use super::{
    Session, Status,
    star_action::{Visit, fresh_activation},
    wire::{Mutation, Scope, SendOutcome},
};
use crate::{durable_text::DurableText, model::Model};

enum Phase {
    Reading(Ticket<Review>),
    Draft(Review, String),
    Confirm(Review, Action),
    Authorizing(Ticket<Authorized>),
    Sent,
    Note(&'static str),
}

struct PrivateEditor {
    ctx: Context,
    id: Id,
}

impl Drop for PrivateEditor {
    fn drop(&mut self) {
        self.ctx
            .data_mut(|data| data.remove::<egui::text_edit::TextEditState>(self.id));
        self.ctx
            .memory_mut(|memory| memory.surrender_focus(self.id));
    }
}

struct View {
    visit: Visit,
    editor: PrivateEditor,
    kind: Kind,
    target: Option<Scope>,
    armed: bool,
    phase: Phase,
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    view: Option<View>,
    pending: Option<u64>,
}

#[derive(Clone, Copy)]
enum Gesture {
    None,
    Close,
    Review,
    Confirm,
}

impl Panel {
    pub(super) fn available(
        &self,
        worker: Option<&Session>,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        self.pending.is_none()
            && worker.is_some_and(|session| {
                session.live.load(Ordering::Acquire)
                    && !durable.archived_locally(chat)
                    && matches!(session.status(), Status::Linked(owner)
                    if durable.whatsapp_chat_route(chat).is_some_and(|r| r.account==owner))
            })
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn close(&mut self) {
        self.view = None;
    }

    pub(super) fn affected(&self, scope: Scope, events: &[Mutation]) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.visit.account == scope
                && view.target.is_some_and(|target| {
                    events.iter().any(|event| {
                        event.own
                            && event.group == view.visit.group()
                            && event.peer == view.visit.peer
                            && event.target == target
                    })
                })
        })
    }

    pub(super) fn changed(&mut self, chat: u64, id: u64) {
        if self
            .view
            .as_ref()
            .is_some_and(|view| view.visit.row() == (chat, id))
        {
            self.close();
        }
    }

    pub(super) fn poll(&mut self, ctx: &Context, worker: Option<&Session>) {
        let epoch = worker.map(|session| session.epoch);
        if epoch != self.epoch {
            self.epoch = epoch;
            self.view = None;
            self.pending = None;
            return;
        }
        let (Some(held), Some(worker)) = (self.pending, worker) else {
            return;
        };
        let outcome = match worker.own_results.try_recv() {
            Ok((sequence, outcome)) if sequence == held => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => {
                ctx.request_repaint_after(Duration::from_millis(65));
                return;
            }
            _ => SendOutcome::Unknown,
        };
        self.pending = None;
        if let Some(view) = self.view.as_mut()
            && matches!(view.phase, Phase::Sent)
        {
            view.phase = Phase::Note(match outcome {
                SendOutcome::HandedToConnection => {
                    "Handed to WhatsApp. This saved message changes only after a matching authenticated update."
                }
                SendOutcome::NotStarted => {
                    "The worker didn’t start the request. Nothing was changed in the saved message."
                }
                SendOutcome::Unknown => {
                    "The result is unknown. The saved message hasn’t been changed by this request. Wasabi won’t repeat it."
                }
            });
        }
        ctx.request_repaint();
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: Option<&Session>,
        target: (u64, Kind),
    ) {
        let Some(worker) = worker else {
            return;
        };
        let (id, kind) = target;
        let Some(visit) = Visit::capture_own(ctx, model, durable, worker, id) else {
            return;
        };
        if self.view.is_some()
            || !self.available(Some(worker), durable, visit.chat)
            || (visit.group() && kind != Kind::DeleteForEveryone)
        {
            return;
        }
        let phase = match durable.review_linked_own(visit.account, visit.chat, id, kind) {
            Ok(ticket) => Phase::Reading(ticket),
            Err(_) => Phase::Note("This message can’t be reviewed for that WhatsApp action."),
        };
        self.view = Some(View {
            visit,
            editor: PrivateEditor {
                ctx: ctx.clone(),
                id: Id::new(("linked-edit-text", visit.window, visit.chat, visit.message)),
            },
            kind,
            target: None,
            armed: false,
            phase,
        });
        ctx.request_repaint();
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: Option<&Session>,
    ) {
        let (Some(mut view), Some(worker)) = (self.view.take(), worker) else {
            return;
        };
        let visit = view.visit;
        if !visit.current(ctx, model, durable, worker) {
            return;
        }
        if let Phase::Reading(ticket) = &view.phase
            && let Some(result) = ticket.poll()
        {
            view.phase = match result {
                Ok(review)
                    if i64::try_from(visit.message).ok() == Some(review.message)
                        && review.choice.is_group() == visit.group() =>
                {
                    view.target = Some(review.choice.target());
                    view.armed = false;
                    match view.kind {
                        Kind::Edit => {
                            let draft = review.body.clone();
                            Phase::Draft(review, draft)
                        }
                        Kind::DeleteForEveryone => {
                            Phase::Confirm(review, Action::DeleteForEveryone)
                        }
                    }
                }
                _ => Phase::Note(
                    "This exact revision isn’t eligible, or it already has an unresolved request.",
                ),
            };
        }
        let kind = view.kind;
        let armed = view.armed;
        let win = egui::Modal::new(Id::new(("linked-own-text", visit.window, visit.message))).show(ctx, |ui| {
            ui.set_width(438.0);
            ui.heading(match kind {
                Kind::Edit => "Edit on WhatsApp",
                Kind::DeleteForEveryone => "Delete for everyone on WhatsApp",
            });
            ui.label(&model.selected().name);
            ui.weak(if visit.group() {
                format!("Saved group message #{}",visit.message)
            }else{
                format!("Saved direct message #{}",visit.message)
            });
            let mut gesture = Gesture::None;
            match &mut view.phase {
                Phase::Reading(_) | Phase::Authorizing(_) => {
                    ui.spinner();
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
                Phase::Note(note) => { ui.label(*note); }
                Phase::Sent => { ui.label("Handed to the link worker. Waiting for its result…"); }
                Phase::Draft(review, body) => {
                    preview(ui,"Current text",&review.body);
                    ui.add(egui::TextEdit::multiline(body)
                        .id(view.editor.id)
                        .desired_rows(3).desired_width(424.0).char_limit(super::wire::MAX_TEXT));
                    let ready = super::wire::valid_text(body) && *body != review.body;
                    let review = ui.add_enabled(ready, egui::Button::new("Review edit"));
                    if fresh_activation(ctx,&review) { gesture = Gesture::Review; }
                }
                Phase::Confirm(review, action) => {
                    preview(ui,"Saved message",&review.body);
                    if let Action::Edit(body) = action { preview(ui,"Replacement text",body); }
                    ui.weak(match kind {
                        Kind::Edit => "This sends a request to change the exact saved message. Closing does not edit the message.",
                        Kind::DeleteForEveryone if visit.group() => "This asks WhatsApp to remove your message for everyone in this group. It can’t be undone here.",
                        Kind::DeleteForEveryone => "This requests removal for both sides, not just in this workspace. It can’t be undone here.",
                    });
                    let confirm = ui.add_enabled(armed && self.pending.is_none(),egui::Button::new(match kind {
                        Kind::Edit => "Confirm edit on WhatsApp",
                        Kind::DeleteForEveryone => "Confirm delete for everyone",
                    }));
                    if fresh_activation(ctx,&confirm) { gesture = Gesture::Confirm; }
                }
            }
            if ui.button("Close").clicked() { Gesture::Close } else { gesture }
        });
        if win.should_close() || matches!(win.inner, Gesture::Close) {
            return;
        }
        view.phase = match (win.inner, view.phase) {
            (Gesture::Review, Phase::Draft(review, body)) => {
                view.armed = false;
                ctx.request_repaint();
                Phase::Confirm(review, Action::Edit(body))
            }
            (Gesture::Confirm, Phase::Confirm(review, action)) => {
                ctx.request_repaint_after(Duration::from_millis(50));
                match durable.authorize_linked_own(visit.account, visit.chat, review.choice, action)
                {
                    Ok(ticket) => Phase::Authorizing(ticket),
                    Err(_) => Phase::Note(
                        "Couldn’t authorize this exact revision. The worker received no request.",
                    ),
                }
            }
            (_, Phase::Authorizing(ticket)) => match ticket.poll() {
                None => Phase::Authorizing(ticket),
                Some(Ok(plan))
                    if visit.current(ctx, model, durable, worker)
                        && self.pending.is_none()
                        && plan.peer == visit.peer
                        && plan.group == visit.group()
                        && Some(plan.key) == view.target =>
                {
                    if let Some(sequence) = worker.mutate_own(plan) {
                        self.pending = Some(sequence);
                        ctx.request_repaint_after(Duration::from_millis(65));
                        Phase::Sent
                    } else {
                        Phase::Note(
                            "Couldn’t hand this request to the worker. The saved message wasn’t changed.",
                        )
                    }
                }
                Some(_) => Phase::Note(
                    "The message changed, expired, or already has a request. Nothing else was submitted.",
                ),
            },
            (_, phase) => phase,
        };
        if !view.armed
            && matches!(view.phase, Phase::Confirm(..))
            && ctx.input(|input| {
                input.raw.events.is_empty()
                    && !input.pointer.any_down()
                    && !input.key_down(Key::Enter)
                    && !input.key_down(Key::Space)
            })
        {
            view.armed = true;
            ctx.request_repaint();
        }
        self.view = Some(view);
    }
}

fn preview(ui: &mut egui::Ui, label: &str, body: &str) {
    ui.strong(label);
    egui::ScrollArea::vertical()
        .id_salt(label)
        .max_height(115.0)
        .show(ui, |ui| {
            ui.label(body);
        });
}
