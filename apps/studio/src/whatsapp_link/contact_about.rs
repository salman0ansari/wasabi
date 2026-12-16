//! Transient About for the exact open saved direct chat. A separate click
//! authorizes the one provider read; the result never enters chat history.
use std::{
    sync::{atomic::Ordering, mpsc::TryRecvError},
    time::Duration,
};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::{Error, Ticket},
    whatsapp_text::{SendTarget, compose_drafts::Route},
};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{ContactAboutSnapshot, ContactAboutTicket},
};
use crate::{durable_text::DurableText, inbox, model::Model, shell, timeline};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    chat: u64,
    route: Route,
    workspace: u128,
    window: u64,
    selection: u64,
    epoch: u64,
}

impl Owner {
    fn at(ctx: &Context, durable: &DurableText, worker: &Session, chat: u64) -> Option<Self> {
        let route = durable.whatsapp_compose_route(chat)?;
        if route.group
            || route.account == route.peer
            || !worker.live.load(Ordering::Acquire)
            || worker.unlink_requested()
            || !matches!(worker.status(), Status::Linked(account) if account == route.account)
            || !inbox::ordinary_linked_route(ctx, durable, chat)
            || timeline::find_open(ctx, chat)
            || durable.linked_find_open()
            || durable.linked_date_open(chat)
            || durable.context_chat(chat).is_some()
            || durable.history_pending(chat)
            || ctx.input(|input| input.viewport().close_requested())
        {
            return None;
        }
        Some(Self {
            chat,
            route,
            workspace: durable.reading_scope_nonce(),
            window: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            epoch: worker.epoch,
        })
    }
}

enum Phase {
    Review,
    Verifying(Ticket<Vec<u8>>),
    Waiting(Vec<u8>),
    Rechecking {
        route: Ticket<Vec<u8>>,
        expected: Vec<u8>,
        snapshot: ContactAboutSnapshot,
    },
    Observed(ContactAboutSnapshot),
    Unavailable,
    Expired,
}

struct View {
    owner: Owner,
    label: String,
    phase: Phase,
    armed: bool,
}

impl View {
    fn current(
        &self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: &Session,
    ) -> bool {
        model.active_id() == Some(self.owner.chat)
            && model.query.trim().is_empty()
            && model
                .chats
                .iter()
                .any(|row| row.id == self.owner.chat && row.name == self.label)
            && Owner::at(ctx, durable, worker, self.owner.chat) == Some(self.owner)
    }

    fn route(&self, durable: &DurableText) -> Result<Ticket<Vec<u8>>, Error> {
        // Reuse this read-only actor lookup, which joins exact chat/account/
        // peer/direct/label and non-archived state. It writes no send intent.
        durable.whatsapp_reviewed_direct_destination(
            self.owner.chat,
            self.owner.route.account,
            SendTarget {
                peer: self.owner.route.peer,
                group: false,
                label: self.label.clone(),
            },
        )
    }

    fn resolve(&mut self, durable: &DurableText, snapshot: Option<ContactAboutSnapshot>) {
        let Phase::Waiting(expected) = std::mem::replace(&mut self.phase, Phase::Unavailable)
        else {
            return;
        };
        if let Some(snapshot) = snapshot {
            if snapshot.remaining().is_none() {
                self.phase = Phase::Expired;
            } else if let Ok(route) = self.route(durable) {
                self.phase = Phase::Rechecking {
                    route,
                    expected,
                    snapshot,
                };
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Panel {
    view: Option<View>,
    pending: Option<(u64, ContactAboutTicket)>,
}

impl Panel {
    pub(super) fn close(&mut self) {
        // Do not give a reopened panel the posted response or a second
        // request slot while this exact read may still drain.
        self.view = None;
    }

    pub(super) fn busy(&self) -> bool {
        self.is_open() || self.pending.is_some()
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn available(
        &self,
        ctx: &Context,
        durable: &DurableText,
        worker: Option<&Session>,
        chat: u64,
    ) -> bool {
        !self.busy() && worker.is_some_and(|worker| Owner::at(ctx, durable, worker, chat).is_some())
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
    ) {
        let Some(worker) =
            worker.filter(|worker| !self.busy() && worker.live.load(Ordering::Acquire))
        else {
            return;
        };
        let Some(chat) = model.active_id() else {
            return;
        };
        let Some(owner) = Owner::at(ctx, durable, worker, chat) else {
            return;
        };
        let view = View {
            owner,
            label: model.selected().name.clone(),
            phase: Phase::Review,
            armed: false,
        };
        if view.current(ctx, durable, model, worker) {
            self.view = Some(view);
            ctx.request_repaint();
        }
    }

    pub(super) fn poll(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
    ) {
        if self
            .pending
            .is_some_and(|(epoch, _)| worker.is_none_or(|worker| worker.epoch != epoch))
        {
            self.pending = None;
        }
        if self.view.as_ref().is_some_and(|view| {
            worker.is_none_or(|worker| !view.current(ctx, durable, model, worker))
        }) {
            self.close();
            ctx.request_repaint();
        }
        let (Some(worker), Some((epoch, ticket))) = (worker, self.pending) else {
            return;
        };
        let snapshot = match worker.contact_about_results.try_recv() {
            Ok(reply) if reply.ticket == ticket => reply.snapshot,
            Err(TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => {
                ctx.request_repaint_after(Duration::from_millis(60));
                return;
            }
            _ => None,
        };
        self.pending = None;
        if let Some(view) = &mut self.view
            && view.owner.epoch == epoch
            && view.owner.route.account == ticket.account
            && view.owner.route.peer == ticket.peer
            && !ctx.input(|input| input.key_pressed(Key::Escape))
        {
            view.resolve(durable, snapshot);
        }
        ctx.request_repaint();
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
    ) {
        let Some(mut view) = self.view.take() else {
            return;
        };
        let Some(worker) = worker.filter(|worker| view.current(ctx, durable, model, worker)) else {
            ctx.request_repaint();
            return;
        };
        if ctx.input(|input| input.key_pressed(Key::Escape)) {
            ctx.request_repaint();
            return;
        }
        if !view.armed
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
        // Decide Close/dismiss before consuming any ready local route and
        // placing the request on the connection pipe.
        let dialog =
            egui::Modal::new(Id::new(("contact-about", view.owner.window))).show(ctx, |ui| {
                ui.set_width(415.);
                ui.heading("WhatsApp About");
                match &view.phase {
                    Phase::Review => {
                        ui.label(
                            "Ask WhatsApp for the About text of the saved direct chat you opened.",
                        );
                        ui.weak("Nothing else is requested. The result is not saved.");
                    }
                    Phase::Verifying(_) | Phase::Rechecking { .. } => {
                        ui.spinner();
                        ui.label("Verifying the exact saved chat…");
                        ctx.request_repaint_after(Duration::from_millis(60));
                    }
                    Phase::Waiting(_) => {
                        ui.spinner();
                        ui.label("Checking WhatsApp…");
                    }
                    Phase::Observed(snapshot) => {
                        if let Some(time) = snapshot.remaining() {
                            ui.add(egui::Label::new(snapshot.text()).wrap().selectable(false));
                            ui.weak("Returned by WhatsApp at this check. Not live or saved.");
                            ctx.request_repaint_after(time);
                        } else {
                            ui.label("This result expired.");
                            ctx.request_repaint();
                        }
                    }
                    Phase::Unavailable => {
                        ui.label("No About text could be verified for this exact chat.");
                        ui.weak(
                            "This does not tell you whether it is unset, private or unavailable.",
                        );
                    }
                    Phase::Expired => {
                        ui.label("This result expired.");
                    }
                }
                ui.horizontal(|ui| {
                    let close = ui.button("Close").clicked();
                    let ask = if matches!(view.phase, Phase::Review) {
                        let check =
                            ui.add_enabled(view.armed, egui::Button::new("Check on WhatsApp"));
                        fresh_activation(ctx, &check)
                    } else {
                        false
                    };
                    (close, ask)
                })
                .inner
            });
        if dialog.should_close() || dialog.inner.0 || !view.current(ctx, durable, model, worker) {
            ctx.request_repaint();
            return;
        }
        if dialog.inner.1 && matches!(view.phase, Phase::Review) {
            view.phase = view
                .route(durable)
                .map_or(Phase::Unavailable, Phase::Verifying);
            view.armed = false;
            ctx.request_repaint();
        } else if let Phase::Verifying(ticket) = &view.phase
            && let Some(result) = ticket.poll()
        {
            view.phase = Phase::Unavailable;
            if self.pending.is_none()
                && let Ok(capsule) = result
                && let Some(ticket) = worker.read_contact_about(view.owner.route, capsule.clone())
            {
                self.pending = Some((worker.epoch, ticket));
                view.phase = Phase::Waiting(capsule);
            }
            ctx.request_repaint();
        } else if let Phase::Rechecking {
            route, snapshot, ..
        } = &view.phase
        {
            if snapshot.remaining().is_none() {
                view.phase = Phase::Expired;
                ctx.request_repaint();
            } else if let Some(result) = route.poll() {
                let phase = std::mem::replace(&mut view.phase, Phase::Unavailable);
                if let Phase::Rechecking {
                    expected, snapshot, ..
                } = phase
                    && result.is_ok_and(|actual| actual == expected)
                {
                    view.phase = Phase::Observed(snapshot);
                }
                ctx.request_repaint();
            }
        } else if matches!(&view.phase, Phase::Observed(snapshot) if snapshot.remaining().is_none())
        {
            view.phase = Phase::Expired;
            ctx.request_repaint();
        }
        self.view = Some(view);
    }
}
