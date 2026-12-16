//! One deliberate local snapshot. No member IDs, provider query or polling.
use std::time::Duration;

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{application::Ticket, whatsapp_text::receipts::GroupReceiptTarget};

use crate::{durable_text::DurableText, model::Model};

use super::{
    Session,
    star_action::Visit,
    wire::{GroupReceiptCounts, GroupReceiptQuery, Mutation, MutationAction, Scope},
};

enum Phase {
    Authority(Ticket<GroupReceiptTarget>),
    Waiting(GroupReceiptQuery),
    Snapshot(Option<GroupReceiptCounts>),
    Unavailable,
}

struct View {
    visit: Visit,
    target: Option<Scope>,
    phase: Phase,
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    pending: Option<GroupReceiptQuery>,
    view: Option<View>,
}

impl Panel {
    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn close(&mut self) {
        self.view = None;
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
        message: u64,
    ) {
        if self.pending.is_some() || self.view.is_some() {
            return;
        }
        let Some(worker) = worker else {
            return;
        };
        let Some(visit) = Visit::capture_own(ctx, model, durable, worker, message) else {
            return;
        };
        if !visit.group() || !current_message(visit, durable, model) {
            return;
        }
        let phase = match durable.whatsapp_group_receipt_target(visit.chat, visit.account, message)
        {
            Ok(ticket) => Phase::Authority(ticket),
            Err(_) => Phase::Unavailable,
        };
        self.view = Some(View {
            visit,
            target: None,
            phase,
        });
        ctx.request_repaint();
    }

    pub(super) fn affected(&self, scope: Scope, events: &[Mutation]) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.visit.account == scope
                && events.iter().any(|event| {
                    event.group
                        && event.own
                        && event.peer == view.visit.peer
                        && matches!(&event.action, MutationAction::Revoke)
                        && view.target.is_none_or(|target| target == event.target)
                })
        })
    }

    pub(super) fn poll(&mut self, ctx: &Context, worker: Option<&Session>) {
        let epoch = worker.map(|session| session.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.pending = None;
            self.close();
            return;
        }
        let Some(worker) = worker else {
            return;
        };
        if let Ok((request, counts)) = worker.group_receipt_results.try_recv()
            && self.pending == Some(request)
        {
            self.pending = None;
            if let Some(view) = self.view.as_mut()
                && matches!(&view.phase,Phase::Waiting(held) if *held==request)
            {
                view.phase = Phase::Snapshot(counts);
            }
            ctx.request_repaint();
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
    ) {
        let (Some(mut view), Some(worker)) = (self.view.take(), worker) else {
            return;
        };
        let visit = view.visit;
        if !visit.current(ctx, model, durable, worker)
            || !current_message(visit, durable, model)
            || ctx.input(|input| input.key_pressed(Key::Escape))
        {
            return;
        }
        let modal=egui::Modal::new(Id::new(("whatsapp-group-receipt-info",visit.window,visit.chat,visit.message))).show(ctx,|ui|{
            ui.set_width(390.);
            ui.heading("WhatsApp message info");
            ui.label(&model.selected().name);
            ui.weak(format!("Saved group message #{}",visit.message));
            match &view.phase {
                Phase::Authority(_) | Phase::Waiting(_) => { ui.spinner(); }
                Phase::Snapshot(Some(counts))=>{
                    ui.label(format!("Delivered receipts observed: {}",counts.delivered));
                    ui.label(format!("Read receipts observed: {}",counts.read));
                    ui.weak("Counts are from this link session, not a roster. A participant may count in both, and missing receipts don't prove who received or read it.");
                }
                Phase::Snapshot(None)=>{ui.label("No participant receipt snapshot is available for this message in this link session.");}
                Phase::Unavailable=>{ui.label("Wasabi couldn’t verify the exact saved group message for this lookup.");}
            }
            ui.button("Close").clicked()
        });
        if modal.should_close() || modal.inner {
            return;
        }
        if let Phase::Authority(ticket) = &view.phase {
            match ticket.poll() {
                Some(Ok(target))
                    if i64::try_from(visit.message).ok() == Some(target.message)
                        && target.peer == visit.peer
                        && self.pending.is_none() =>
                {
                    if let Some(request) =
                        worker.group_receipt_info(visit.account, target.peer, target.key)
                    {
                        self.pending = Some(request);
                        view.target = Some(request.key);
                        view.phase = Phase::Waiting(request);
                    } else {
                        view.phase = Phase::Unavailable;
                    }
                    ctx.request_repaint();
                }
                Some(_) => {
                    view.phase = Phase::Unavailable;
                    ctx.request_repaint();
                }
                None => ctx.request_repaint_after(Duration::from_millis(45)),
            }
        }
        self.view = Some(view);
    }
}

fn current_message(visit: Visit, durable: &DurableText, model: &Model) -> bool {
    model
        .active_chat()
        .and_then(|chat| chat.messages.iter().find(|row| row.id == visit.message))
        .is_some_and(|row| durable.group_receipt_info_available(visit.chat, row))
}
