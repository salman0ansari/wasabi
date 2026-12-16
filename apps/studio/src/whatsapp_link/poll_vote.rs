//! Vote on an exact ordinary received poll. Review is local; a group
//! vote verifies current posting rights only after explicit confirmation.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{application::Ticket, whatsapp_text::polls::VoteReview};

use crate::{durable_text::DurableText, inbox, model::Model, shell, timeline};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{
        MEMBER_REVIEW_NS, Mutation, MutationAction, Poll, PollVoteOutcome, PollVoteTarget, Scope,
        boot_ns, member_review_live,
    },
};

const POLL_INTERVAL: Duration = Duration::from_millis(55);
const UNAVAILABLE: &str = "This poll isn’t available for voting in this connection. Only supported polls received and saved during this connection can be used.";
const UNKNOWN: &str = "Couldn’t confirm what happened to this vote. Wasabi won’t retry it.";

#[derive(Clone, Copy)]
struct Visit {
    account: Scope,
    peer: Scope,
    epoch: u64,
    actor: u128,
    window: u64,
    selection: u64,
    chat: u64,
    message: u64,
    group: bool,
}

impl Visit {
    fn current(
        self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
    ) -> bool {
        self.epoch == worker.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(), Status::Linked(account) if account==self.account)
            && self.actor == durable.reading_scope_nonce()
            && self.window == shell::view_session_id(ctx)
            && self.selection == shell::selection_generation(ctx)
            && model.active_id() == Some(self.chat)
            && model.query.trim().is_empty()
            && !timeline::find_open(ctx, self.chat)
            && inbox::ordinary_linked_route(ctx, durable, self.chat)
            && !durable.archived_locally(self.chat)
            && durable.context_chat(self.chat).is_none()
            && !durable.history_pending(self.chat)
            && durable.whatsapp_chat_route(self.chat).is_some_and(|route| {
                route.group == self.group
                    && route.account == self.account
                    && route.peer == self.peer
            })
            && model.active_chat().is_some_and(|chat| {
                chat.messages.iter().any(|row| {
                    row.id == self.message
                        && row.is_linked_poll()
                        && !row.mine
                        && !row.edited_on_whatsapp
                })
            })
            && !ctx.input(|i| i.viewport().close_requested())
    }

    fn read(self, durable: &DurableText, group_title: Option<&str>) -> Option<Ticket<VoteReview>> {
        if self.group {
            durable
                .review_group_poll_vote(
                    self.account,
                    self.peer,
                    self.chat,
                    self.message,
                    group_title?,
                )
                .ok()
        } else {
            durable
                .review_direct_poll_vote(self.account, self.peer, self.chat, self.message)
                .ok()
        }
    }

    fn target(self, review: &VoteReview) -> PollVoteTarget {
        PollVoteTarget {
            account: self.account,
            peer: self.peer,
            identity: review.identity,
            group_author: review.group.as_ref().map(|group| group.author),
        }
    }
}

enum Stage {
    Read(Ticket<VoteReview>),
    Checking(VoteReview),
    Choose(VoteReview, u16),
    Confirm(VoteReview, u16, u64),
    Recheck(VoteReview, u16, u64, Ticket<VoteReview>),
    Sending,
    Note(&'static str),
}

impl Stage {
    fn review(&self) -> Option<&VoteReview> {
        match self {
            Self::Checking(review)
            | Self::Choose(review, _)
            | Self::Confirm(review, _, _)
            | Self::Recheck(review, _, _, _) => Some(review),
            _ => None,
        }
    }
}

struct View {
    visit: Visit,
    group_title: Option<String>,
    stage: Stage,
    armed: bool,
}
#[derive(Clone, Copy)]
struct Pending {
    sequence: u64,
    target: PollVoteTarget,
    sending: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    view: Option<View>,
    pending: Option<Pending>,
}

fn wire_poll(review: &VoteReview) -> Poll {
    Poll {
        question: review.definition.question.clone(),
        options: review.definition.options.clone(),
        selectable: review.definition.selectable,
    }
}

impl Panel {
    pub(super) fn available(
        &self,
        session: Option<&Session>,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        self.view.is_none()
            && self.pending.is_none()
            && !durable.archived_locally(chat)
            && session.is_some_and(|worker| {
                worker.live.load(Ordering::Acquire)
                    && matches!(worker.status(), Status::Linked(account) if
                    durable.whatsapp_chat_route(chat).is_some_and(|r| r.account==account))
            })
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
        message: u64,
    ) {
        let (Some(worker), Some(chat)) = (session, model.active_id()) else {
            return;
        };
        let Some(route) = durable.whatsapp_chat_route(chat) else {
            return;
        };
        let visit = Visit {
            account: route.account,
            peer: route.peer,
            epoch: worker.epoch,
            actor: durable.reading_scope_nonce(),
            window: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            chat,
            message,
            group: route.group,
        };
        if self.available(session, durable, chat) && visit.current(ctx, model, durable, worker) {
            let group_title = route.group.then(|| model.selected().name.clone());
            let stage = visit
                .read(durable, group_title.as_deref())
                .map_or(Stage::Note(UNAVAILABLE), Stage::Read);
            self.view = Some(View {
                visit,
                group_title,
                stage,
                armed: false,
            });
            ctx.request_repaint();
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn close(&mut self) {
        self.view = None;
    }

    pub(super) fn revoke(&mut self, chat: u64, message: u64) {
        if self
            .view
            .as_ref()
            .is_some_and(|view| view.visit.chat == chat && view.visit.message == message)
        {
            self.close();
        }
    }

    pub(super) fn affected(&self, account: Scope, events: &[Mutation]) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.visit.account == account
                && events.iter().any(|item| {
                    item.group == view.visit.group
                        && !item.own
                        && item.peer == view.visit.peer
                        && matches!(&item.action, MutationAction::Revoke)
                        && view
                            .stage
                            .review()
                            .is_none_or(|review| review.identity == item.target)
                })
        })
    }

    fn request(
        &mut self,
        worker: &Session,
        visit: Visit,
        review: &VoteReview,
        choices: u16,
        until_ns: u64,
    ) -> bool {
        if self.pending.is_some() {
            return false;
        }
        let target = visit.target(review);
        if target.is_group() != visit.group {
            return false;
        }
        let subject = review
            .group
            .as_ref()
            .and_then(|group| group.subject.as_deref());
        let Some(sequence) =
            worker.request_poll_vote(target, choices, wire_poll(review), subject, until_ns)
        else {
            return false;
        };
        self.pending = Some(Pending {
            sequence,
            target,
            sending: choices != 0,
        });
        true
    }

    pub(super) fn poll(&mut self, ctx: &Context, session: Option<&Session>) {
        let epoch = session.map(|worker| worker.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.close();
            self.pending = None;
        }
        let (Some(worker), Some(pending)) = (session, self.pending) else {
            return;
        };
        let outcome = match worker.poll_vote_results.try_recv() {
            Ok(reply) if reply.sequence == pending.sequence && reply.target == pending.target => {
                reply.outcome
            }
            Err(std::sync::mpsc::TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => {
                ctx.request_repaint_after(POLL_INTERVAL);
                return;
            }
            _ => PollVoteOutcome::Unknown,
        };
        self.pending = None;
        if let Some(view) = &mut self.view {
            view.armed = false;
            let previous = std::mem::replace(&mut view.stage, Stage::Note(UNAVAILABLE));
            view.stage = match (previous, pending.sending, outcome) {
                (Stage::Checking(review), false, PollVoteOutcome::Available)
                    if view.visit.target(&review) == pending.target =>
                {
                    Stage::Choose(review, 0)
                }
                (Stage::Sending, true, PollVoteOutcome::HandedToConnection) => Stage::Note(
                    "Vote handed to the WhatsApp connection. Acceptance and results aren’t confirmed.",
                ),
                (Stage::Sending, true, PollVoteOutcome::Unknown | PollVoteOutcome::Available) => {
                    Stage::Note(UNKNOWN)
                }
                (Stage::Checking(_), false, _) | (Stage::Sending, true, _) => {
                    Stage::Note(UNAVAILABLE)
                }
                (stage, _, _) => stage,
            };
        }
        ctx.request_repaint();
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
        let visit = view.visit;
        let Some(worker) = session.filter(|worker| visit.current(ctx, model, durable, worker))
        else {
            return;
        };
        if ctx.input(|i| i.key_pressed(Key::Escape))
            || view
                .group_title
                .as_deref()
                .is_some_and(|name| model.selected().name != name)
        {
            return;
        }
        let mut advance = false;
        let mut close = false;
        let dialog=egui::Modal::new(Id::new(("linked-poll-vote",visit.window,visit.chat,visit.message)))
            .show(ctx,|ui| {
                ui.set_width(420.);
                ui.heading(if visit.group { "Vote in WhatsApp group" } else { "Vote on WhatsApp" });
                ui.label(&model.selected().name);
                if visit.group {
                    ui.weak(format!("Saved group #{}", visit.chat));
                }
                match &mut view.stage {
                    Stage::Read(_) | Stage::Checking(_) | Stage::Recheck(..) => {
                        ui.spinner();
                        ui.weak("Checking the exact saved poll…");
                        ctx.request_repaint_after(POLL_INTERVAL);
                    }
                    Stage::Sending => { ui.label("Waiting for the handoff result…"); }
                    Stage::Note(note) => { ui.label(*note); }
                    Stage::Choose(review, mask) => {
                        ui.label(&review.definition.question);
                        ui.weak(if review.definition.selectable==1 { "Choose one option.".to_owned() }
                            else { format!("Choose up to {} options.",review.definition.selectable) });
                        egui::ScrollArea::vertical().max_height(220.).show(ui, |ui| {
                            for (index, label) in review.definition.options.iter().enumerate() {
                                let bit=1u16 << index;
                                let selected=*mask & bit!=0;
                                let cap=u32::from(review.definition.selectable);
                                let allowed=view.armed && (selected || cap==1 || mask.count_ones()<cap);
                                let mut shown = selected;
                                let response=ui.add_enabled(allowed,egui::Checkbox::new(&mut shown,label));
                                if fresh_activation(ctx,&response) {
                                    if selected { *mask &= !bit; }
                                    else if cap==1 { *mask=bit; }
                                    else { *mask|=bit; }
                                }
                            }
                        });
                        let review=ui.add_enabled(view.armed && *mask!=0,egui::Button::new("Review vote"));
                        advance=fresh_activation(ctx,&review);
                    }
                    Stage::Confirm(review, mask, until_ns) => {
                        if visit.group && let Some(remaining) = boot_ns().and_then(|now| until_ns.checked_sub(now)) {
                            ctx.request_repaint_after(Duration::from_nanos(remaining));
                        }
                        ui.label(&review.definition.question);
                        egui::ScrollArea::vertical().max_height(175.).show(ui, |ui| {
                            for (index, label) in review.definition.options.iter().enumerate() {
                                if *mask & (1u16 << index)!=0 {
                                    ui.label(label);
                                }
                            }
                        });
                        ui.label(if visit.group {
                            "This shares your selected answers with this WhatsApp group. Wasabi won’t send another vote for this poll."
                        } else {
                            "This shares your selected answers on WhatsApp. Wasabi won’t send another vote for this poll."
                        });
                        let confirm=ui.add_enabled(
                            view.armed && (!visit.group || member_review_live(*until_ns)),
                            egui::Button::new(if visit.group { "Confirm group vote" } else { "Confirm vote" }),
                        );
                        advance=fresh_activation(ctx,&confirm);
                    }
                }
                close = ui.button("Close").clicked();
            });
        if close || dialog.should_close() {
            return;
        }
        view.stage = match view.stage {
            Stage::Read(ticket) => match ticket.poll() {
                None => Stage::Read(ticket),
                Some(Ok(review)) if self.request(worker, visit, &review, 0, 0) => {
                    Stage::Checking(review)
                }
                _ => Stage::Note(UNAVAILABLE),
            },
            Stage::Choose(review, choices) if advance && choices != 0 => {
                view.armed = false;
                if visit.group {
                    match boot_ns().and_then(|now| now.checked_add(MEMBER_REVIEW_NS)) {
                        Some(until_ns) => Stage::Confirm(review, choices, until_ns),
                        None => Stage::Note(UNAVAILABLE),
                    }
                } else {
                    Stage::Confirm(review, choices, 0)
                }
            }
            Stage::Confirm(review, choices, until_ns)
                if visit.group && !member_review_live(until_ns) =>
            {
                view.armed = false;
                ctx.request_repaint();
                Stage::Choose(review, choices)
            }
            Stage::Confirm(review, choices, until_ns) if advance => {
                view.armed = false;
                match visit.read(durable, view.group_title.as_deref()) {
                    Some(ticket) => Stage::Recheck(review, choices, until_ns, ticket),
                    None => Stage::Note(UNAVAILABLE),
                }
            }
            Stage::Recheck(review, choices, until_ns, ticket) => {
                if visit.group && !member_review_live(until_ns) {
                    Stage::Note("This group vote review expired. Nothing was sent.")
                } else {
                    match ticket.poll() {
                        None => Stage::Recheck(review, choices, until_ns, ticket),
                        Some(Ok(exact))
                            if exact == review
                                && visit.current(ctx, model, durable, worker)
                                && self.request(worker, visit, &exact, choices, until_ns) =>
                        {
                            Stage::Sending
                        }
                        _ => Stage::Note(UNAVAILABLE),
                    }
                }
            }
            prior => prior,
        };
        if !view.armed
            && matches!(view.stage, Stage::Choose(..) | Stage::Confirm(..))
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
