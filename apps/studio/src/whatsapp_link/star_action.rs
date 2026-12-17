//! Deliberate Star/Unstar for eligible received direct and app-authored text.
//! No mutation of Studio's local stars and no inferred remote success.
use std::{collections::BTreeMap, sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, PointerButton, Response};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::stars::{AuthorizedStar, StarChoice, StarReview},
};

use crate::{durable_text::DurableText, inbox, model::Model, shell, timeline};

use super::{
    Session, Status,
    wire::{Scope, SettingOutcome},
};

const POLL: Duration = Duration::from_millis(45);
const MAX_PENDING: usize = 64;

#[derive(Clone, Copy)]
enum Kind {
    ReceivedDirect,
    OwnDirectStar,
    OwnDirectPin,
    GroupOwnStar,
    Own { group: bool },
    GroupReaction,
    ReactionDetails { group: bool },
}

#[derive(Clone, Copy)]
pub(super) struct Visit {
    pub(super) account: Scope,
    pub(super) peer: Scope,
    epoch: u64,
    pub(super) window: u64,
    actor: u128,
    selection: u64,
    pub(super) chat: u64,
    pub(super) message: u64,
    kind: Kind,
}

impl Visit {
    pub(super) fn capture(
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
        message: u64,
    ) -> Option<Self> {
        Self::capture_kind(ctx, model, durable, worker, message, Kind::ReceivedDirect)
    }

    pub(super) fn capture_own(
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
        message: u64,
    ) -> Option<Self> {
        let group = durable.is_whatsapp_group(model.active_id()?);
        Self::capture_kind(ctx, model, durable, worker, message, Kind::Own { group })
    }

    pub(super) fn capture_reaction(
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
        message: u64,
    ) -> Option<Self> {
        let kind = if durable.is_whatsapp_group(model.active_id()?) {
            Kind::GroupReaction
        } else {
            Kind::ReceivedDirect
        };
        Self::capture_kind(ctx, model, durable, worker, message, kind)
    }

    pub(super) fn capture_own_pin(
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
        message: u64,
    ) -> Option<Self> {
        Self::capture_kind(ctx, model, durable, worker, message, Kind::OwnDirectPin)
    }

    pub(super) fn own_pin(self) -> bool {
        matches!(self.kind, Kind::OwnDirectPin)
    }

    pub(super) fn capture_reaction_details(
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
        message: u64,
    ) -> Option<Self> {
        let group = durable.is_whatsapp_group(model.active_id()?);
        Self::capture_kind(
            ctx,
            model,
            durable,
            worker,
            message,
            Kind::ReactionDetails { group },
        )
    }

    pub(super) fn group(self) -> bool {
        matches!(
            self.kind,
            Kind::GroupOwnStar
                | Kind::GroupReaction
                | Kind::Own { group: true }
                | Kind::ReactionDetails { group: true }
        )
    }

    fn capture_kind(
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
        message: u64,
        kind: Kind,
    ) -> Option<Self> {
        let chat = model.active_id()?;
        let route = durable.whatsapp_chat_route(chat)?;
        let visit = Self {
            account: route.account,
            peer: route.peer,
            epoch: worker.epoch,
            window: shell::view_session_id(ctx),
            actor: durable.reading_scope_nonce(),
            selection: shell::selection_generation(ctx),
            chat,
            message,
            kind,
        };
        visit.current(ctx, model, durable, worker).then_some(visit)
    }

    pub(super) fn current(
        self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
    ) -> bool {
        self.epoch == worker.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(), Status::Linked(owner) if owner==self.account)
            && self.window == shell::view_session_id(ctx)
            && self.actor == durable.reading_scope_nonce()
            && self.selection == shell::selection_generation(ctx)
            && model.active_id() == Some(self.chat)
            && model.query.trim().is_empty()
            && !timeline::find_open(ctx, self.chat)
            && inbox::ordinary_linked_route(ctx, durable, self.chat)
            && !durable.archived_locally(self.chat)
            && durable.context_chat(self.chat).is_none()
            && match self.kind {
                Kind::Own { .. } => {
                    !durable.history_pending(self.chat) && durable.is_linked_own_text(self.message)
                }
                Kind::ReceivedDirect => durable.is_linked_incoming_text(self.message),
                Kind::OwnDirectStar | Kind::OwnDirectPin | Kind::GroupOwnStar => {
                    !durable.history_pending(self.chat)
                        && model
                            .active_chat()
                            .and_then(|chat| {
                                chat.messages.iter().find(|row| row.id == self.message)
                            })
                            .is_some_and(|row| {
                                if matches!(self.kind, Kind::OwnDirectStar | Kind::OwnDirectPin) {
                                    durable.linked_own_copy_candidate(self.chat, row)
                                } else {
                                    durable.linked_intact_own_group_text(self.chat, row)
                                }
                            })
                }
                Kind::ReactionDetails { .. } => {
                    !durable.history_pending(self.chat)
                        && model
                            .active_chat()
                            .and_then(|chat| {
                                chat.messages.iter().find(|row| row.id == self.message)
                            })
                            .is_some_and(|row| durable.linked_reaction_details_candidate(row))
                }
                Kind::GroupReaction => {
                    !durable.history_pending(self.chat)
                        && model
                            .active_chat()
                            .and_then(|chat| {
                                chat.messages.iter().find(|row| row.id == self.message)
                            })
                            .is_some_and(|row| {
                                row.linked_group_reply && durable.can_linked_reply(row)
                            })
                }
            }
            && durable.whatsapp_chat_route(self.chat).is_some_and(|r| {
                r.account == self.account && r.peer == self.peer && r.group == self.group()
            })
            && !ctx.input(|i| i.viewport().close_requested())
    }

    pub(super) fn row(self) -> (u64, u64) {
        (self.chat, self.message)
    }
}

enum Phase {
    Read(Ticket<StarReview>),
    Select(StarReview),
    Confirm(StarReview, bool),
    Authorize(StarChoice, bool, Ticket<AuthorizedStar>),
    Waiting,
    Refused(&'static str),
}

struct View {
    visit: Visit,
    revision: u64,
    armed: bool,
    phase: Phase,
}

struct Held {
    before: StarChoice,
    sequence: u64,
    wanted: bool,
    note: &'static str,
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    view: Option<View>,
    held: BTreeMap<(u64, u64), Held>,
    in_flight: Option<(u64, (u64, u64))>,
}

#[derive(Clone, Copy)]
enum Action {
    None,
    Close,
    Choose(bool),
    Confirm,
    ReadLocal,
}

impl Panel {
    pub(super) fn available(
        &self,
        worker: Option<&Session>,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        let Some(worker) = worker else {
            return false;
        };
        worker.live.load(Ordering::Acquire)
            && !worker.stars_incomplete.load(Ordering::Acquire)
            && !durable.archived_locally(chat)
            && matches!(worker.status(), Status::Linked(owner)
                if durable.whatsapp_chat_route(chat).is_some_and(|r| r.account==owner))
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
        message: u64,
        revision: u64,
    ) {
        let Some(worker) = worker else {
            return;
        };
        let Some(chat) = model.active_id() else {
            return;
        };
        let kind = if durable.is_whatsapp_group(chat) {
            Kind::GroupOwnStar
        } else if durable.is_linked_own_text(message) {
            Kind::OwnDirectStar
        } else {
            Kind::ReceivedDirect
        };
        let Some(visit) = Visit::capture_kind(ctx, model, durable, worker, message, kind) else {
            return;
        };
        if self.available(Some(worker), durable, visit.chat) {
            self.view = Some(View {
                visit,
                revision,
                armed: false,
                phase: read(durable, visit),
            });
            ctx.request_repaint();
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn close(&mut self) {
        self.view = None;
    }
    pub(super) fn group_facts_changed(
        &mut self,
        account: Scope,
        rows: &[super::wire::GroupChange],
    ) {
        if self.view.as_ref().is_some_and(|view| {
            view.visit.group()
                && view.visit.account == account
                && rows.iter().any(|row| {
                    row.peer == view.visit.peer
                        && matches!(
                            &row.fact,
                            super::wire::GroupFact::Disappearing(_)
                                | super::wire::GroupFact::Subject(_)
                        )
                })
        }) {
            self.close();
        }
    }

    pub(super) fn affected_by_lifecycle(
        &self,
        account: Scope,
        events: &[super::wire::Mutation],
    ) -> bool {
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
            self.view = None;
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
            self.held.clear();
            self.in_flight = None;
        }
        if let Ok((sequence, outcome)) = worker.star_action_results.try_recv()
            && let Some((expected, row)) = self.in_flight
            && sequence == expected
        {
            self.in_flight = None;
            if matches!(outcome, SettingOutcome::NotStarted) {
                self.held.remove(&row);
                if let Some(view) = self.view.as_mut().filter(|view| view.visit.row() == row) {
                    view.phase = Phase::Refused("The link worker didn’t start the star request.");
                }
            } else if let Some(held) = self
                .held
                .get_mut(&row)
                .filter(|held| held.sequence == sequence)
            {
                held.note = match outcome {
                    SettingOutcome::AwaitObservation => {
                        "Request finished; waiting for the observed WhatsApp star."
                    }
                    _ => "Outcome unknown. Wasabi won’t retry this request.",
                };
            }
            ctx.request_repaint();
        }
    }

    fn ready_to_send(&self, visit: Visit) -> bool {
        self.in_flight.is_none()
            && self.held.len() < MAX_PENDING
            && !self.held.contains_key(&visit.row())
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
        revision: u64,
    ) {
        let Some(mut view) = self.view.take() else {
            return;
        };
        let Some(worker) = session.filter(|s| {
            view.visit.current(ctx, model, durable, s)
                && !s.stars_incomplete.load(Ordering::Acquire)
        }) else {
            ctx.request_repaint();
            return;
        };
        let visit = view.visit;
        if view.revision != revision {
            view.revision = revision;
            view.armed = false;
            view.phase = read(durable, visit);
        }
        if let Phase::Read(ticket) = &view.phase
            && let Some(result) = ticket.poll()
        {
            view.phase = match result {
                Ok(review) if i64::try_from(visit.message).ok() == Some(review.message) => {
                    if self.held.get(&visit.row()).is_some_and(|held| {
                        review.choice.newer_observation(held.before)
                            && (matches!(visit.kind, Kind::ReceivedDirect)
                                || review.starred == Some(held.wanted))
                    }) {
                        self.held.remove(&visit.row());
                    }
                    Phase::Select(review)
                }
                _ => Phase::Refused(
                    "This saved message has no currently usable WhatsApp star reference.",
                ),
            };
        }
        let chat = &model.selected().name;
        let modal = egui::Modal::new(Id::new(("linked-star-action",visit.window,visit.message))).show(ctx, |ui| {
            ui.set_width(408.0);
            ui.heading("WhatsApp star");
            ui.label(chat);
            ui.weak(format!("Saved message #{}",visit.message));
            ui.weak("This changes the star on your linked WhatsApp account, not Studio’s local star.");
            let mut action = Action::None;
            match &view.phase {
                Phase::Read(_) | Phase::Authorize(..) => {
                    ui.spinner();
                    ctx.request_repaint_after(POLL);
                }
                Phase::Refused(note) => { ui.label(*note); }
                Phase::Waiting => {
                    ui.label(self.held.get(&visit.row()).map_or("Waiting for an observed WhatsApp update.",|held|held.note));
                }
                Phase::Select(review) => {
                    preview(ui,review);
                    if let Some(held) = self.held.get(&visit.row()) {
                        ui.label(held.note);
                    } else if self.ready_to_send(visit) {
                        ui.horizontal_wrapped(|ui| {
                            if review.starred!=Some(true) && ui.button("Star on WhatsApp…").clicked() {
                                action = Action::Choose(true);
                            }
                            if (review.starred == Some(true)
                                 || (!matches!(visit.kind, Kind::OwnDirectStar) && review.starred.is_none()))
                                 && ui.button("Unstar on WhatsApp…").clicked() {
                                action = Action::Choose(false);
                            }
                        });
                    } else {
                        ui.label("Another star request is pending or the pending list is full.");
                    }
                }
                Phase::Confirm(review,starred) => {
                    preview(ui,review);
                    ui.strong(if *starred { "Star this message on WhatsApp" } else { "Unstar this message on WhatsApp" });
                    if visit.group() {
                        ui.weak("Wasabi checks your current membership in this group first. This star belongs to your WhatsApp account, not the group.");
                    }
                    ui.weak("Only an observed WhatsApp update changes the Starred view. Wasabi won’t retry an unknown result.");
                    let button = ui.add_enabled(view.armed && self.ready_to_send(visit),egui::Button::new("Confirm on WhatsApp"));
                    if fresh_activation(ctx,&button) {
                        action = Action::Confirm;
                    }
                }
            }
            if matches!(view.phase,Phase::Refused(_) | Phase::Waiting | Phase::Select(_))
                && ui.button("Refresh observed status locally").clicked() && matches!(action,Action::None)
            {
                action = Action::ReadLocal;
            }
            if ui.button("Close").clicked() { Action::Close } else { action }
        });
        if modal.should_close() || matches!(modal.inner, Action::Close) {
            ctx.request_repaint();
            return;
        }
        match (modal.inner, view.phase) {
            (Action::Choose(starred), Phase::Select(review)) => {
                view.armed = false;
                view.phase = Phase::Confirm(review, starred);
                ctx.request_repaint();
            }
            (Action::Confirm, Phase::Confirm(review, starred)) => {
                let choice = review.choice;
                view.phase =
                    match durable.authorize_linked_star(visit.account, visit.chat, choice, starred)
                    {
                        Ok(ticket) => Phase::Authorize(choice, starred, ticket),
                        Err(_) => Phase::Refused(
                            "Couldn’t read the current star reference. Nothing was submitted.",
                        ),
                    };
                ctx.request_repaint_after(POLL);
            }
            (Action::ReadLocal, _) => view.phase = read(durable, visit),
            (_, Phase::Authorize(choice, starred, ticket)) => {
                view.phase = match ticket.poll() {
                    None => Phase::Authorize(choice, starred, ticket),
                    Some(Ok(plan))
                        if visit.current(ctx, model, durable, worker)
                            && !worker.stars_incomplete.load(Ordering::Acquire)
                            && self.ready_to_send(visit)
                            && plan.peer == visit.peer
                            && matches!(
                                (&plan.proof, visit.kind),
                                (
                                    wasabi_backend::whatsapp_text::stars::StarProof::OwnGroup { .. },
                                    Kind::GroupOwnStar
                                ) | (
                                    wasabi_backend::whatsapp_text::stars::StarProof::OwnDirect { .. },
                                    Kind::OwnDirectStar
                                ) | (
                                    wasabi_backend::whatsapp_text::stars::StarProof::ReceivedDirect(
                                        _
                                    ),
                                    Kind::ReceivedDirect
                                )
                            )
                            && plan.starred == starred =>
                    {
                        if let Some(sequence) = worker.change_message_star(plan) {
                            self.in_flight = Some((sequence, visit.row()));
                            self.held.insert(visit.row(),Held {
                                before:choice,sequence,wanted:starred,note:"Handed to the link worker; waiting for an observed star.",
                            });
                            ctx.request_repaint();
                            Phase::Waiting
                        } else {
                            Phase::Refused("Couldn’t hand off the request. Nothing was submitted.")
                        }
                    }
                    Some(_) => Phase::Refused(
                        "The message or its observed star changed. Nothing was submitted.",
                    ),
                };
            }
            (_, phase) => view.phase = phase,
        }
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

fn read(durable: &DurableText, visit: Visit) -> Phase {
    match durable.review_linked_star(visit.account, visit.chat, visit.message) {
        Ok(ticket) => Phase::Read(ticket),
        Err(_) => Phase::Refused("Couldn’t load the saved WhatsApp message."),
    }
}

fn preview(ui: &mut egui::Ui, review: &StarReview) {
    ui.label(match review.starred {
        Some(true) => "Last observed: starred",
        Some(false) => "Last observed: unstarred",
        None => "No star setting observed",
    });
    egui::ScrollArea::vertical()
        .max_height(165.0)
        .show(ui, |ui| {
            ui.label(&review.body);
        });
}

pub(super) fn fresh_activation(ctx: &Context, button: &Response) -> bool {
    button.enabled() && (button.clicked_by(PointerButton::Primary)
        || (button.has_focus() && !button.gained_focus() && ctx.input(|input| {
            input.events.iter().any(|event|matches!(event,
                Event::Key {key:Key::Enter | Key::Space,pressed:true,repeat:false,modifiers,..} if *modifiers==Modifiers::NONE))
        })))
}
