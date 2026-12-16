//! Deliberate outgoing direct/group reaction or removal. Authorization reads an exact
//! received-row proof; only the matching owning window may hand it off.
use std::{collections::BTreeSet, sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::outgoing_reactions::{AuthorizedReaction, Emoji, ReactionReview},
};

use crate::{durable_text::DurableText, model::Model};

use super::{
    Session, Status,
    star_action::{Visit, fresh_activation},
    wire::{Mutation, Scope, SendOutcome},
};

const POLL: Duration = Duration::from_millis(45);
const HELD_LIMIT: usize = 64;
const GLYPHS: [(Emoji, &str); 8] = [
    (Emoji::Like, "👍 Like"),
    (Emoji::Love, "❤️ Love"),
    (Emoji::Laugh, "😂 Laugh"),
    (Emoji::Surprise, "😮 Surprise"),
    (Emoji::Sad, "😢 Sad"),
    (Emoji::Thanks, "🙏 Thanks"),
    (Emoji::Fire, "🔥 Fire"),
    (Emoji::Remove, "Remove my reaction"),
];

enum Phase {
    Read(Ticket<ReactionReview>),
    Pick(ReactionReview),
    Confirm(ReactionReview, Emoji),
    Authorize(Emoji, Ticket<AuthorizedReaction>),
    HandedOff,
    Note(&'static str),
}

struct View {
    visit: Visit,
    phase: Phase,
    armed: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    view: Option<View>,
    handing_off: Option<(u64, (u64, u64))>,
    unknown: BTreeSet<(u64, u64)>,
}

#[derive(Clone, Copy)]
enum Action {
    None,
    Close,
    Choose(Emoji),
    Confirm,
}

impl Panel {
    pub(super) fn available(
        &self,
        session: Option<&Session>,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        session.is_some_and(|worker| {
            worker.live.load(Ordering::Acquire)
                && matches!(worker.status(),Status::Linked(owner)
                if durable.whatsapp_chat_route(chat).is_some_and(|route|route.account==owner))
        }) && !durable.archived_locally(chat)
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
        message: u64,
    ) {
        let Some(visit) = session
            .and_then(|worker| Visit::capture_reaction(ctx, model, durable, worker, message))
        else {
            return;
        };
        let phase = if self.unknown.contains(&visit.row()) {
            Phase::Note("A reaction to this message has an unknown outcome. Wasabi won’t retry it.")
        } else {
            match durable.review_linked_reaction(visit.account, visit.chat, visit.message) {
                Ok(ticket) => Phase::Read(ticket),
                Err(_) => Phase::Note("Couldn’t load the protected WhatsApp message reference."),
            }
        };
        self.view = Some(View {
            visit,
            phase,
            armed: false,
        });
        ctx.request_repaint();
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn close(&mut self) {
        self.view = None;
    }

    pub(super) fn affected_by_lifecycle(&self, account: Scope, events: &[Mutation]) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.visit.account == account
                && events
                    .iter()
                    .any(|event| event.peer == view.visit.peer && event.group == view.visit.group())
        })
    }

    pub(super) fn revoke(&mut self, chat: u64, message: u64) {
        if self
            .view
            .as_ref()
            .is_some_and(|view| view.visit.row() == (chat, message))
        {
            self.close();
        }
    }

    pub(super) fn poll(&mut self, ctx: &Context, session: Option<&Session>) {
        let Some(worker) = session else {
            self.close();
            return;
        };
        if self.epoch != Some(worker.epoch) {
            self.epoch = Some(worker.epoch);
            self.close();
            self.handing_off = None;
            self.unknown.clear();
        }
        if let Ok((sequence, outcome)) = worker.reaction_results.try_recv()
            && let Some((expected, target)) = self.handing_off
            && expected == sequence
        {
            self.handing_off = None;
            let note = match outcome {
                SendOutcome::HandedToConnection => {
                    "Handed to the WhatsApp connection. Delivery isn’t confirmed."
                }
                SendOutcome::NotStarted => "The link worker did not start the reaction.",
                SendOutcome::Unknown => {
                    self.unknown.insert(target);
                    "The reaction outcome is unknown. Wasabi won’t retry it."
                }
            };
            if let Some(view) = self.view.as_mut().filter(|view| view.visit.row() == target) {
                view.phase = Phase::Note(note);
            }
            ctx.request_repaint();
        }
    }

    fn ready(&self, visit: Visit) -> bool {
        self.handing_off.is_none()
            && self.unknown.len() < HELD_LIMIT
            && !self.unknown.contains(&visit.row())
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
    ) {
        let Some(mut view) = self.view.take() else {
            return;
        };
        let Some(worker) = session.filter(|s| view.visit.current(ctx, model, durable, s)) else {
            ctx.request_repaint();
            return;
        };
        let visit = view.visit;
        if let Phase::Read(ticket) = &view.phase
            && let Some(result) = ticket.poll()
        {
            view.phase = match result {
                Ok(review) if i64::try_from(visit.message).ok() == Some(review.message) => {
                    Phase::Pick(review)
                }
                _ => Phase::Note(
                    "This saved message doesn’t have a supported exact WhatsApp reaction reference.",
                ),
            };
        }
        let modal=egui::Modal::new(Id::new(("linked-reaction-send",visit.window,visit.message))).show(ctx,|ui| {
            ui.set_width(414.0);
            ui.heading(if visit.group(){"React in WhatsApp group"}else{"React on WhatsApp"});
            ui.label(&model.selected().name);
            ui.weak(format!("Saved message #{}",visit.message));
            let mut action=Action::None;
            match &view.phase {
                Phase::Read(_) | Phase::Authorize(..) => {
                    ui.spinner();
                    ctx.request_repaint_after(POLL);
                }
                Phase::Note(note) => {ui.label(*note);}
                Phase::HandedOff => {ui.label("Handed to the link worker. Waiting for a local result.");}
                Phase::Pick(review) => {
                    preview(ui,review);
                    ui.label("Choose an emoji, or remove your reaction.");
                    ui.horizontal_wrapped(|ui| {
                        for (emoji,label) in GLYPHS {
                            if ui.button(label).clicked() {
                                action=Action::Choose(emoji);
                            }
                        }
                    });
                }
                Phase::Confirm(review,emoji) => {
                    preview(ui,review);
                    ui.strong(GLYPHS.iter().find(|(value,_)| value==emoji).map_or("Reaction",|(_,label)|*label));
                    if visit.group() {
                        ui.weak("This asks WhatsApp to change your reaction in this group. The group may see it.");
                    } else {
                        ui.weak("This changes your reaction to the displayed WhatsApp message.");
                    }
                    ui.weak("The visible count changes only when Wasabi observes a matching WhatsApp event.");
                    let button=ui.add_enabled(view.armed && self.ready(visit),egui::Button::new("Confirm on WhatsApp"));
                    if fresh_activation(ctx,&button) {action=Action::Confirm;}
                }
            }
            if ui.button("Close").clicked() {Action::Close} else {action}
        });
        if modal.should_close() || matches!(modal.inner, Action::Close) {
            ctx.request_repaint();
            return;
        }
        view.phase = match (modal.inner, view.phase) {
            (Action::Choose(emoji), Phase::Pick(review)) => {
                view.armed = false;
                ctx.request_repaint();
                Phase::Confirm(review, emoji)
            }
            (Action::Confirm, Phase::Confirm(review, emoji)) => {
                ctx.request_repaint_after(POLL);
                match durable.authorize_linked_reaction(
                    visit.account,
                    visit.chat,
                    review.choice,
                    emoji,
                ) {
                    Ok(ticket) => Phase::Authorize(emoji, ticket),
                    Err(_) => Phase::Note(
                        "Couldn’t authorize that saved message. The reaction was not submitted.",
                    ),
                }
            }
            (_, Phase::Authorize(emoji, ticket)) => match ticket.poll() {
                None => Phase::Authorize(emoji, ticket),
                Some(Ok(plan))
                    if visit.current(ctx, model, durable, worker)
                        && self.ready(visit)
                        && plan.peer == visit.peer
                        && plan.proof.group_actor.is_some() == visit.group()
                        && plan.emoji == emoji =>
                {
                    match worker.submit_reaction(plan) {
                        Some(sequence) => {
                            self.handing_off = Some((sequence, visit.row()));
                            ctx.request_repaint();
                            Phase::HandedOff
                        }
                        None => Phase::Note("Couldn’t hand off the reaction. It wasn’t submitted."),
                    }
                }
                Some(_) => Phase::Note(
                    "The selected message changed or isn’t available. The reaction wasn’t submitted.",
                ),
            },
            (_, phase) => phase,
        };
        if !view.armed
            && matches!(view.phase, Phase::Confirm(..))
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

fn preview(ui: &mut egui::Ui, review: &ReactionReview) {
    if let Some(author) = &review.group_caption {
        ui.weak(author);
    }
    egui::ScrollArea::vertical()
        .max_height(165.0)
        .show(ui, |ui| {
            ui.label(&review.body);
        });
}
