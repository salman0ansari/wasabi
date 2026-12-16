//! Explicit private removal of one exact saved direct text. Received and
//! positively bound Wasabi-authored text use different message-key proofs.
//! Request results never hide content; only the authenticated stored update does.
use std::{collections::BTreeSet, sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{
        own_forward::{AuthorizedPrivateRemoval, Review as OwnReview, Source},
        read_receipt::{Authorized, Review},
    },
};

use super::{
    Session, Status,
    star_action::{Visit, fresh_activation},
    wire::{
        Control, Mutation, OutQuote, OwnPrivateRemoval, ReadReceiptCommand, Scope, SendOutcome,
    },
};
use crate::{durable_text::DurableText, model::Model};

const WAIT: Duration = Duration::from_millis(55);
const MAX_ATTEMPTS: usize = 128;
const UNAVAILABLE: &str =
    "This saved message could not be matched to an available WhatsApp removal target.";

enum Reviewed {
    Received(Review),
    Authored(OwnReview),
}

impl Reviewed {
    fn body(&self) -> &str {
        match self {
            Self::Received(review) => &review.body,
            Self::Authored(review) => &review.body,
        }
    }
}

enum Stage {
    Load(Ticket<Review>),
    LoadOwn(Ticket<OwnReview>),
    Confirm(Reviewed),
    Authorize(Ticket<Authorized>),
    AuthorizeOwn(Ticket<AuthorizedPrivateRemoval>),
    Waiting,
    Note(&'static str),
}

struct View {
    visit: Visit,
    authored: bool,
    stage: Stage,
    armed: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    view: Option<View>,
    // Retire accepted work even if the dialog was dismissed.
    pending: Option<(u64, (u64, u64))>,
    attempted: BTreeSet<(u64, u64)>,
    epoch: Option<u64>,
}

fn is_intact_own(durable: &DurableText, model: &Model, chat: u64, message: u64) -> bool {
    !durable.linked_date_open(chat)
        && model
            .active_chat()
            .filter(|current| current.id == chat)
            .and_then(|current| current.messages.iter().find(|row| row.id == message))
            .is_some_and(|row| durable.linked_intact_own_direct_text(chat, row))
}

fn owned_source_matches(source: Source, visit: Visit) -> bool {
    let route = source.route();
    !route.group
        && route.peer != route.account
        && route.peer == visit.peer
        && route.account == visit.account
        && u64::try_from(route.conversation).ok() == Some(visit.chat)
        && u64::try_from(source.message()).ok() == Some(visit.message)
}

impl Panel {
    pub(super) fn available(
        &self,
        worker: Option<&Session>,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        self.view.is_none() && self.pending.is_none() && self.attempted.len()<MAX_ATTEMPTS
            && !durable.archived_locally(chat)
            && worker.is_some_and(|worker|worker.live.load(Ordering::Acquire)
                && !worker.private_removals_incomplete.load(Ordering::Acquire)
                && matches!(worker.status(),Status::Linked(account)
                    if durable.whatsapp_chat_route(chat).is_some_and(|r|!r.group && r.account==account)))
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: Option<&Session>,
        message: u64,
    ) {
        let Some(chat) = model.active_id() else {
            return;
        };
        let authored = is_intact_own(durable, model, chat, message);
        let Some(visit) = worker.and_then(|worker| {
            if authored {
                Visit::capture_own(ctx, model, durable, worker, message)
            } else {
                Visit::capture(ctx, model, durable, worker, message)
            }
        }) else {
            return;
        };
        if !self.available(worker, durable, visit.chat) || durable.history_pending(visit.chat) {
            return;
        }
        let stage = if self.attempted.contains(&visit.row()) {
            Stage::Note(
                "Wasabi already requested removal of this message. It won’t send a second request.",
            )
        } else if authored {
            durable
                .review_own_forward(visit.chat, visit.message, visit.account)
                .map_or(Stage::Note(UNAVAILABLE), Stage::LoadOwn)
        } else {
            durable
                .review_linked_read_receipt(visit.account, visit.peer, visit.chat, visit.message)
                .map_or(Stage::Note(UNAVAILABLE), Stage::Load)
        };
        self.view = Some(View {
            visit,
            authored,
            stage,
            armed: false,
        });
        ctx.request_repaint();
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
            .is_some_and(|view| view.visit.row() == (chat, message))
        {
            self.close();
        }
    }

    pub(super) fn affected(&self, account: Scope, events: &[Mutation]) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.visit.account == account
                && events
                    .iter()
                    .any(|event| !event.group && event.peer == view.visit.peer)
        })
    }

    pub(super) fn poll(&mut self, ctx: &Context, worker: Option<&Session>) {
        let epoch = worker.map(|worker| worker.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.close();
            self.pending = None;
            self.attempted.clear();
        }
        let (Some(worker), Some((sequence, row))) = (worker, self.pending) else {
            return;
        };
        let outcome = match worker.private_removal_results.try_recv() {
            Ok((seen, value)) if seen == sequence => value,
            Err(std::sync::mpsc::TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => {
                ctx.request_repaint_after(WAIT);
                return;
            }
            _ => SendOutcome::Unknown,
        };
        self.pending = None;
        if let Some(view) = self
            .view
            .as_mut()
            .filter(|view| view.visit.row() == row && matches!(view.stage, Stage::Waiting))
        {
            view.stage = Stage::Note(match outcome {
                SendOutcome::NotStarted => {
                    "Couldn’t start the removal request. No new request was sent."
                }
                SendOutcome::HandedToConnection => {
                    "Removal requested. Wasabi hides the message only when it observes the exact WhatsApp update."
                }
                SendOutcome::Unknown => {
                    "Couldn’t confirm the outcome. Wasabi won’t repeat the request. Check the message in WhatsApp."
                }
            });
        }
        ctx.request_repaint();
    }

    fn record_handoff(&mut self, row: (u64, u64), sequence: Option<u64>) -> Stage {
        if let Some(sequence) = sequence {
            self.attempted.insert(row);
            self.pending = Some((sequence, row));
            Stage::Waiting
        } else {
            Stage::Note(UNAVAILABLE)
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: Option<&Session>,
    ) {
        let Some(mut view) = self.view.take() else {
            return;
        };
        let visit = view.visit;
        let Some(worker) = worker.filter(|worker| {
            visit.current(ctx, model, durable, worker)
                && !worker.private_removals_incomplete.load(Ordering::Acquire)
        }) else {
            return;
        };
        if durable.history_pending(visit.chat)
            || (view.authored && !is_intact_own(durable, model, visit.chat, visit.message))
            || ctx.input(|i| i.key_pressed(Key::Escape))
        {
            return;
        }
        let loaded = match &view.stage {
            Stage::Load(ticket) => ticket.poll().map(|result| match result {
                Ok(review) if u64::try_from(review.message).ok() == Some(visit.message) => {
                    Stage::Confirm(Reviewed::Received(review))
                }
                _ => Stage::Note(UNAVAILABLE),
            }),
            Stage::LoadOwn(ticket) => ticket.poll().map(|result| match result {
                Ok(review) if owned_source_matches(review.source, visit) => {
                    Stage::Confirm(Reviewed::Authored(review))
                }
                _ => Stage::Note(UNAVAILABLE),
            }),
            _ => None,
        };
        if let Some(stage) = loaded {
            view.stage = stage;
            view.armed = false;
        }
        let dialog=egui::Modal::new(Id::new(("linked-delete-for-me",visit.window,visit.chat,visit.message)))
            .show(ctx,|ui|{
                ui.set_width(420.);
                ui.heading("Delete for me on WhatsApp");
                ui.label(&model.selected().name);
                let mut confirm=false;
                match &view.stage {
                    Stage::Load(_) | Stage::LoadOwn(_) | Stage::Authorize(_) | Stage::AuthorizeOwn(_) => {
                        ui.spinner();ctx.request_repaint_after(WAIT);
                    }
                    Stage::Waiting=>{ui.label("Waiting for the removal request result…");}
                    Stage::Note(note)=>{ui.label(*note);}
                    Stage::Confirm(review)=>{
                        egui::ScrollArea::vertical().max_height(170.).show(ui,|ui|{
                            ui.label(review.body());
                        });
                        if view.authored {
                            ui.label("Remove your sent text from your WhatsApp view. Other people’s copies are not affected. Wasabi waits for the exact WhatsApp update before hiding it.");
                        } else {
                            ui.label("Remove this one message from your WhatsApp view, not from other people’s chats. Wasabi waits for the WhatsApp update before hiding it.");
                        }
                        ui.weak("An internal record is retained. No attachment or other message will be deleted.");
                        let button=ui.add_enabled(view.armed && self.pending.is_none(),
                            egui::Button::new("Confirm Delete for me"));
                        confirm=fresh_activation(ctx,&button);
                    }
                }
                (ui.button("Close").clicked(),confirm)
            });
        if dialog.should_close() || dialog.inner.0 {
            return;
        }
        let may_submit = visit.current(ctx, model, durable, worker)
            && self.pending.is_none()
            && self.attempted.len() < MAX_ATTEMPTS
            && !self.attempted.contains(&visit.row());
        view.stage = match (dialog.inner.1, view.stage) {
            (true, Stage::Confirm(Reviewed::Received(review))) => {
                view.armed = false;
                durable
                    .authorize_linked_read_receipt(
                        visit.account,
                        visit.peer,
                        visit.chat,
                        review.choice,
                    )
                    .map_or(Stage::Note(UNAVAILABLE), Stage::Authorize)
            }
            (true, Stage::Confirm(Reviewed::Authored(review))) => {
                view.armed = false;
                durable
                    .authorize_own_private_removal(review.source)
                    .map_or(Stage::Note(UNAVAILABLE), Stage::AuthorizeOwn)
            }
            (_, Stage::Authorize(ticket)) => match ticket.poll() {
                None => Stage::Authorize(ticket),
                Some(Ok(plan)) if may_submit && plan.peer == visit.peer => self.record_handoff(
                    visit.row(),
                    worker.remove_direct_for_me(visit.account, plan),
                ),
                _ => Stage::Note(UNAVAILABLE),
            },
            (_, Stage::AuthorizeOwn(ticket)) => match ticket.poll() {
                None => Stage::AuthorizeOwn(ticket),
                Some(Ok(plan)) if may_submit && owned_source_matches(plan.source, visit) => self
                    .record_handoff(
                        visit.row(),
                        worker.remove_own_direct_for_me(visit.account, plan),
                    ),
                _ => Stage::Note(UNAVAILABLE),
            },
            (_, stage) => stage,
        };
        if !view.armed
            && matches!(view.stage, Stage::Confirm(_))
            && ctx.input(|i| {
                i.raw.events.is_empty()
                    && !i.pointer.any_down()
                    && !i.key_down(Key::Space)
                    && !i.key_down(Key::Enter)
            })
        {
            view.armed = true;
            ctx.request_repaint();
        }
        self.view = Some(view);
    }
}

impl Session {
    fn remove_direct_for_me(&self, account: Scope, plan: Authorized) -> Option<u64> {
        if self.private_removals_incomplete.load(Ordering::Acquire)
            || !self.live.load(Ordering::Acquire)
            || !matches!(self.status(),Status::Linked(owner) if owner==account)
            || plan.proof.group_actor.is_some()
        {
            return None;
        }
        let sequence = self.private_removal_sequence.get().checked_add(1)?;
        let command = ReadReceiptCommand {
            sequence,
            peer: plan.peer,
            route: plan.route,
            proof: OutQuote {
                identity: plan.proof.identity,
                capsule: plan.proof.capsule,
                body: plan.proof.body,
            },
        };
        if !self.reply(Control::RemoveDirectForMe(command)) {
            return None;
        }
        self.private_removal_sequence.set(sequence);
        Some(sequence)
    }

    fn remove_own_direct_for_me(
        &self,
        account: Scope,
        plan: AuthorizedPrivateRemoval,
    ) -> Option<u64> {
        let route = plan.source.route();
        if self.private_removals_incomplete.load(Ordering::Acquire)
            || !self.live.load(Ordering::Acquire)
            || !matches!(self.status(),Status::Linked(owner) if owner==account)
            || route.account != account
            || route.peer == account
            || route.group
        {
            return None;
        }
        let sequence = self.private_removal_sequence.get().checked_add(1)?;
        let command = OwnPrivateRemoval {
            sequence,
            peer: route.peer,
            key: plan.source.key(),
            route: plan.route,
            capsule: plan.capsule,
        };
        if !self.reply(Control::RemoveOwnDirectForMe(command)) {
            return None;
        }
        self.private_removal_sequence.set(sequence);
        Some(sequence)
    }
}
