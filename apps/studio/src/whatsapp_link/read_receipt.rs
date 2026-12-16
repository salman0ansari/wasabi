//! A private review and deliberate sharing action, separate from Mark read.
//! Hand-off never changes Studio unread state or asserts receipt delivery.
use std::{collections::BTreeSet, sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::read_receipt::{Authorized, Review},
};

use crate::{durable_text::DurableText, model::Model};

use super::{
    Session, Status,
    star_action::{Visit, fresh_activation},
    wire::{Mutation, Scope, SendOutcome},
};

const LIMIT: usize = 128;
const POLL: Duration = Duration::from_millis(55);

enum Phase {
    Load(Ticket<Review>),
    Confirm(Review),
    Authorize(Ticket<Authorized>),
    Waiting,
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
    pending: Option<(u64, (u64, u64))>,
    attempted: BTreeSet<(u64, u64)>,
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
            && self.attempted.len() < LIMIT
            && !durable.archived_locally(chat)
            && session.is_some_and(|worker| {
                worker.live.load(Ordering::Acquire)
                    && matches!(worker.status(),Status::Linked(account)
                    if durable.whatsapp_chat_route(chat).is_some_and(|route|
                        !route.group && route.account==account))
            })
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
        message: u64,
    ) {
        let Some(visit) =
            session.and_then(|worker| Visit::capture(ctx, model, durable, worker, message))
        else {
            return;
        };
        if self.view.is_some() || durable.history_pending(visit.chat) {
            return;
        }
        let phase = if self.attempted.contains(&visit.row()) {
            Phase::Note(
                "A read receipt was already requested for this message in this connection. Wasabi won’t repeat it.",
            )
        } else {
            match durable.review_linked_read_receipt(
                visit.account,
                visit.peer,
                visit.chat,
                visit.message,
            ) {
                Ok(ticket) => Phase::Load(ticket),
                Err(_) => Phase::Note(
                    "This saved message couldn’t be matched to a supported WhatsApp reference.",
                ),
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

    pub(super) fn affected(&self, account: Scope, changes: &[Mutation]) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.visit.account == account
                && changes
                    .iter()
                    .any(|event| !event.group && event.peer == view.visit.peer)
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
        let epoch = session.map(|worker| worker.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.close();
            self.pending = None;
            self.attempted.clear();
        }
        let (Some(worker), Some((expected, target))) = (session, self.pending) else {
            return;
        };
        let outcome = match worker.read_receipt_results.try_recv() {
            Ok((sequence, outcome)) if sequence == expected => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => {
                ctx.request_repaint_after(POLL);
                return;
            }
            _ => SendOutcome::Unknown,
        };
        self.pending = None;
        if let Some(view) = self
            .view
            .as_mut()
            .filter(|view| view.visit.row() == target && matches!(view.phase, Phase::Waiting))
        {
            view.phase = Phase::Note(match outcome {
                SendOutcome::NotStarted => "The link worker didn’t start the receipt.",
                SendOutcome::HandedToConnection => {
                    "Handed to the WhatsApp connection using your account’s receipt privacy. Delivery isn’t confirmed."
                }
                SendOutcome::Unknown => {
                    "Couldn’t confirm the receipt outcome. Wasabi won’t retry it."
                }
            });
        }
        ctx.request_repaint();
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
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
        if durable.history_pending(visit.chat) || ctx.input(|i| i.key_pressed(Key::Escape)) {
            return;
        }
        if let Phase::Load(ticket) = &view.phase
            && let Some(result) = ticket.poll()
        {
            view.armed = false;
            view.phase = match result {
                Ok(review) if i64::try_from(visit.message).ok() == Some(review.message) => {
                    Phase::Confirm(review)
                }
                _ => Phase::Note(
                    "This saved message couldn’t be matched to an unedited received WhatsApp text.",
                ),
            };
        }
        let dialog=egui::Modal::new(Id::new(("share-read-receipt",visit.window,visit.chat,visit.message))).show(ctx,|ui|{
            ui.set_width(420.0);
            ui.heading("Send WhatsApp read receipt");
            ui.label(&model.selected().name);
            ui.weak(format!("Saved message #{}",visit.message));
            let mut confirm=false;
            match &view.phase {
                Phase::Load(_)|Phase::Authorize(_)=>{
                    ui.spinner();
                    ctx.request_repaint_after(POLL);
                }
                Phase::Waiting=>{ui.label("Waiting for a local handoff result…");}
                Phase::Note(note)=>{ui.label(*note);}
                Phase::Confirm(review)=>{
                    egui::ScrollArea::vertical().max_height(140.0).show(ui,|ui|{ui.label(&review.body);});
                    ui.label("This can tell the sender you’ve read this one message and can mark it read on your other linked devices. The connection uses its saved WhatsApp read-receipt privacy setting.");
                    ui.weak("This is separate from Mark read. Wasabi’s local unread count won’t change.");
                    let button=ui.add_enabled(view.armed&&self.pending.is_none()
                        &&self.attempted.len()<LIMIT&&!self.attempted.contains(&visit.row()),
                        egui::Button::new("Confirm read receipt"));
                    confirm=fresh_activation(ctx,&button);
                }
            }
            (ui.button("Close").clicked(),confirm)
        });
        if dialog.should_close() || dialog.inner.0 {
            return;
        }
        view.phase = match (dialog.inner.1, view.phase) {
            (true, Phase::Confirm(review)) => match durable.authorize_linked_read_receipt(
                visit.account,
                visit.peer,
                visit.chat,
                review.choice,
            ) {
                Ok(ticket) => Phase::Authorize(ticket),
                Err(_) => Phase::Note(
                    "The receipt wasn’t submitted. Couldn’t authorize the exact saved message.",
                ),
            },
            (_, Phase::Authorize(ticket)) => match ticket.poll() {
                None => Phase::Authorize(ticket),
                Some(Ok(plan))
                    if plan.peer == visit.peer
                        && visit.current(ctx, model, durable, worker)
                        && self.pending.is_none()
                        && self.attempted.len() < LIMIT
                        && !self.attempted.contains(&visit.row()) =>
                {
                    if let Some(sequence) = worker.send_read_receipt(plan) {
                        self.attempted.insert(visit.row());
                        self.pending = Some((sequence, visit.row()));
                        ctx.request_repaint();
                        Phase::Waiting
                    } else {
                        Phase::Note(
                            "Couldn’t hand this off to the link worker. The receipt wasn’t submitted.",
                        )
                    }
                }
                _ => Phase::Note(
                    "The saved message changed or is no longer available. The receipt wasn’t submitted.",
                ),
            },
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
