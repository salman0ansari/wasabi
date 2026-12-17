//! Deliberate linked message reactions and Pin/Unpin, using the same
//! exact received-row proof and separate confirmation.
use std::{collections::BTreeSet, sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::outgoing_reactions::{
        AuthorizedMessageAction, Emoji, MessageAction, MessageReview, PinAction,
    },
};

use crate::{durable_text::DurableText, model::Model};

use super::{
    Session, Status,
    star_action::{Visit, fresh_activation},
    wire::{Mutation, Reaction, Scope, SendOutcome},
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

const PIN_OPTIONS: [(PinAction, &str); 4] = [
    (PinAction::Hours24, "Pin for 24 hours"),
    (PinAction::Days7, "Pin for 7 days"),
    (PinAction::Days30, "Pin for 30 days"),
    (PinAction::Unpin, "Unpin message"),
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Mode {
    React,
    Pin,
}

type ActionKey = (u64, u64, Mode);

fn action_key(visit: Visit, mode: Mode) -> ActionKey {
    (visit.chat, visit.message, mode)
}

enum Phase {
    Read(Ticket<MessageReview>),
    Pick(MessageReview),
    Confirm(MessageReview, MessageAction),
    Authorize(MessageAction, Ticket<AuthorizedMessageAction>),
    HandedOff,
    Note(&'static str),
}

struct View {
    visit: Visit,
    mode: Mode,
    phase: Phase,
    armed: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    view: Option<View>,
    handing_off: Option<(u64, ActionKey)>,
    unknown: BTreeSet<ActionKey>,
}

#[derive(Clone, Copy)]
enum Action {
    None,
    Close,
    Choose(MessageAction),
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
        self.open_for(ctx, durable, model, session, message, Mode::React);
    }

    pub(super) fn open_pin(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
        message: u64,
    ) {
        self.open_for(ctx, durable, model, session, message, Mode::Pin);
    }

    fn open_for(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
        message: u64,
        mode: Mode,
    ) {
        let Some(worker) = session else {
            return;
        };
        let own_pin = mode == Mode::Pin
            && durable.is_linked_own_text(message)
            && model
                .active_id()
                .is_some_and(|chat| !durable.is_whatsapp_group(chat));
        let visit = if own_pin {
            Visit::capture_own_pin(ctx, model, durable, worker, message)
        } else {
            Visit::capture_reaction(ctx, model, durable, worker, message)
        };
        let Some(visit) = visit else {
            return;
        };
        let direct_reactor = if mode == Mode::React && !visit.group() {
            worker.direct_reactor(visit.account)
        } else {
            None
        };
        let phase = if self.unknown.contains(&action_key(visit, mode)) {
            Phase::Note(
                "A previous action on this message has an unknown outcome. Wasabi won’t retry it.",
            )
        } else {
            match durable.review_linked_message_action(
                visit.account,
                visit.chat,
                visit.message,
                direct_reactor,
            ) {
                Ok(ticket) => Phase::Read(ticket),
                Err(_) => Phase::Note("Couldn’t load the protected WhatsApp message reference."),
            }
        };
        self.view = Some(View {
            visit,
            mode,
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

    pub(super) fn affected_by_own_direct(
        &self,
        account: Scope,
        actor: Scope,
        rows: &[Reaction],
    ) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.mode == Mode::React
                && !view.visit.group()
                && view.visit.account == account
                && rows.iter().any(|row| {
                    !row.group
                        && row.peer == view.visit.peer
                        && row.actor == actor
                        && !row.target.outgoing
                })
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
        if let Ok((sequence, outcome)) = worker.message_action_results.try_recv()
            && let Some((expected, target)) = self.handing_off
            && expected == sequence
        {
            self.handing_off = None;
            let note = match outcome {
                SendOutcome::HandedToConnection if target.2 == Mode::Pin => {
                    "Pin request handed to WhatsApp. Wasabi hasn’t confirmed the current pinned list."
                }
                SendOutcome::HandedToConnection => {
                    "Request handed to WhatsApp. The displayed reactions change only when WhatsApp reports the result."
                }
                SendOutcome::NotStarted => "Wasabi didn’t hand this action to WhatsApp.",
                SendOutcome::Unknown => {
                    self.unknown.insert(target);
                    "The outcome is unknown. Wasabi won’t retry this action."
                }
            };
            if let Some(view) = self
                .view
                .as_mut()
                .filter(|view| action_key(view.visit, view.mode) == target)
            {
                view.phase = Phase::Note(note);
            }
            ctx.request_repaint();
        }
    }

    fn ready(&self, visit: Visit, mode: Mode) -> bool {
        self.handing_off.is_none()
            && self.unknown.len() < HELD_LIMIT
            && !self.unknown.contains(&action_key(visit, mode))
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
        let mode = view.mode;
        if let Phase::Read(ticket) = &view.phase
            && let Some(result) = ticket.poll()
        {
            view.phase = match result {
                Ok(review) if i64::try_from(visit.message).ok() == Some(review.message) => {
                    Phase::Pick(review)
                }
                _ => Phase::Note(
                    "Wasabi couldn’t verify an exact WhatsApp reference for this saved message.",
                ),
            };
        }
        let modal=egui::Modal::new(Id::new(("linked-message-action",visit.window,visit.message,mode==Mode::Pin))).show(ctx,|ui| {
            ui.set_width(414.0);
            ui.heading(match mode {
                Mode::Pin=>"Pin or unpin on WhatsApp",
                Mode::React if visit.group()=>"React in WhatsApp group",
                Mode::React=>"React on WhatsApp",
            });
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
                    observed_pin(ui, worker, visit, mode, review);
                    match mode{
                        Mode::React=>{
                            let can_remove = visit.group() || review.own_direct_emoji.is_some();
                            ui.label(if can_remove {
                                "Choose an emoji, or remove your reaction."
                            } else {
                                "Choose an emoji. Wasabi only offers removal for a supported reaction it has verified from your account."
                            });
                            ui.horizontal_wrapped(|ui|{
                                for (emoji,label) in GLYPHS {
                                    if emoji == Emoji::Remove && !can_remove {
                                        continue;
                                    }
                                    if fresh_activation(ctx,&ui.button(label)) {
                                        action=Action::Choose(MessageAction::Reaction(emoji));
                                    }
                                }
                            });
                        }
                        Mode::Pin=>{
                            ui.label("Choose a pin duration or request to unpin this exact message.");
                            ui.horizontal_wrapped(|ui|{
                                for (pin,label) in PIN_OPTIONS {
                                    if ui.button(label).clicked(){action=Action::Choose(MessageAction::Pin(pin));}
                                }
                            });
                        }
                    }
                }
                Phase::Confirm(review,choice) => {
                    preview(ui,review);
                    observed_pin(ui, worker, visit, mode, review);
                    match choice {
                        MessageAction::Reaction(emoji)=>{
                            ui.strong(GLYPHS.iter().find(|(value,_)|value==emoji).map_or("Reaction",|(_,label)|*label));
                            if *emoji == Emoji::Remove && !visit.group()
                                && let Some(observed) = review.own_direct_emoji
                            {
                                if let Some((_, label)) = GLYPHS.iter().find(|(value,_)| *value == observed) {
                                    ui.weak(format!("Your last observed reaction: {label}"));
                                }
                                ui.weak("This asks WhatsApp to remove only your own reaction to this message.");
                            } else {
                                ui.weak(if visit.group(){
                                    "This asks WhatsApp to change your reaction in this group. The group may see it."
                                }else{"This asks WhatsApp to change your reaction to the displayed message."});
                            }
                            ui.weak("The visible count changes only on a matching WhatsApp event.");
                        }
                        MessageAction::Pin(pin)=>{
                            ui.strong(PIN_OPTIONS.iter().find(|(value,_)|value==pin).map_or("Pin request",|(_,label)|*label));
                            ui.weak("This requests a change for everyone in this WhatsApp chat. It doesn’t change your local Wasabi pins.");
                        }
                    }
                    let button=ui.add_enabled(view.armed && self.ready(visit,mode),egui::Button::new("Confirm on WhatsApp"));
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
            (Action::Choose(choice), Phase::Pick(review)) => {
                view.armed = false;
                ctx.request_repaint();
                Phase::Confirm(review, choice)
            }
            (Action::Confirm, Phase::Confirm(review, choice)) => {
                ctx.request_repaint_after(POLL);
                match durable.authorize_linked_message_action(
                    visit.account,
                    visit.chat,
                    review.choice,
                    choice,
                ) {
                    Ok(ticket) => Phase::Authorize(choice, ticket),
                    Err(_) => Phase::Note(
                        "Couldn’t authorize that saved message. The action was not submitted.",
                    ),
                }
            }
            (_, Phase::Authorize(choice, ticket)) => match ticket.poll() {
                None => Phase::Authorize(choice, ticket),
                Some(Ok(plan))
                    if visit.current(ctx, model, durable, worker)
                        && self.ready(visit, mode)
                        && plan.peer == visit.peer
                        && match &plan.proof {
                            wasabi_backend::whatsapp_text::outgoing_reactions::MessageProof::Received(proof) =>
                                !visit.own_pin() && proof.group_actor.is_some() == visit.group(),
                            wasabi_backend::whatsapp_text::outgoing_reactions::MessageProof::OwnDirectPin { .. } =>
                                visit.own_pin() && mode == Mode::Pin,
                        }
                        && plan.action == choice =>
                {
                    match worker.submit_message_action(visit.account, plan) {
                        Some(sequence) => {
                            self.handing_off = Some((sequence, action_key(visit, mode)));
                            ctx.request_repaint();
                            Phase::HandedOff
                        }
                        None => Phase::Note(
                            "Couldn’t hand off the message action. It wasn’t submitted.",
                        ),
                    }
                }
                Some(_) => Phase::Note(
                    "The selected message changed or isn’t available. The action wasn’t submitted.",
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

fn observed_pin(
    ui: &mut egui::Ui,
    worker: &Session,
    visit: Visit,
    mode: Mode,
    review: &MessageReview,
) {
    use super::wire::PinObservedAction::*;
    if mode != Mode::Pin || !visit.own_pin() {
        return;
    }
    let observed = review
        .own_pin_key()
        .and_then(|key| worker.observed_own_pin(visit.account, visit.peer, key));
    let Some(observed) = observed else {
        return;
    };
    ui.weak(match observed {
        Hours24 => "Last observed this session: 24-hour pin.",
        Days7 => "Last observed this session: 7-day pin.",
        Days30 => "Last observed this session: 30-day pin.",
        Unpinned => "Last observed this session: unpin.",
    });
    ui.weak("This doesn’t confirm the chat’s current pinned list or any Wasabi request.");
}

fn preview(ui: &mut egui::Ui, review: &MessageReview) {
    if let Some(author) = &review.group_caption {
        ui.weak(author);
    }
    egui::ScrollArea::vertical()
        .max_height(165.0)
        .show(ui, |ui| {
            ui.label(&review.body);
        });
}
