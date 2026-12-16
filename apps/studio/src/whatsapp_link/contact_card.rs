//! Reveal only one recent card received in the exact attached direct chat.
//! No adding, addressing, copying, disk storage or external actions.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{application::Ticket, whatsapp_text::compose_drafts::Route};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{self, ContactCardDetails, ContactCardNotice, ContactCardQuery, Control},
};
use crate::{durable_text::DurableText, inbox, model::Model, shell, timeline};

const WAIT: Duration = Duration::from_millis(50);
const UNAVAILABLE: &str =
    "This recent contact card could not be verified or is no longer available.";

#[derive(Clone, Copy)]
struct Visit {
    window: u64,
    actor: u128,
    epoch: u64,
    selection: u64,
    chat: u64,
    route: Route,
    notice: ContactCardNotice,
}

impl Visit {
    fn current(
        self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: &Session,
    ) -> bool {
        self.window == shell::view_session_id(ctx)
            && self.actor == durable.reading_scope_nonce()
            && self.epoch == worker.epoch
            && self.selection == shell::selection_generation(ctx)
            && model.active_id() == Some(self.chat)
            && model.query.trim().is_empty()
            && !timeline::find_open(ctx, self.chat)
            && inbox::ordinary_linked_route(ctx, durable, self.chat)
            && durable.whatsapp_compose_route(self.chat) == Some(self.route)
            && durable.context_chat(self.chat).is_none()
            && !durable.history_pending(self.chat)
            && !durable.archived_locally(self.chat)
            && !ctx.input(|i| i.viewport().close_requested())
            && !self.route.group
            && self.notice.account == self.route.account
            && self.notice.peer == self.route.peer
            && worker.has_contact_card(self.notice)
    }

    fn prove(self, durable: &DurableText) -> Option<Ticket<()>> {
        durable
            .can_view_recent_contact_card(self.chat, self.route, self.notice.key)
            .ok()
    }
}

enum Stage {
    Review,
    Authorize(Ticket<()>),
    Waiting,
    Check(ContactCardDetails, Ticket<()>),
    Reveal(ContactCardDetails),
    Unavailable,
}

struct View {
    visit: Visit,
    stage: Stage,
    armed: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    view: Option<View>,
    pending: Option<ContactCardQuery>,
    epoch: Option<u64>,
}

fn repaint_expiry(ctx: &Context, notice: ContactCardNotice) {
    if let Some(remaining) = wire::boot_ns()
        .and_then(|now| notice.until_ns.checked_sub(now))
        .filter(|remaining| (1..=wire::CONTACT_CARD_LIFE_NS).contains(remaining))
    {
        ctx.request_repaint_after(Duration::from_nanos(remaining));
    }
}

impl Panel {
    pub(super) fn available(
        &self,
        ctx: &Context,
        durable: &DurableText,
        worker: Option<&Session>,
        chat: u64,
    ) -> bool {
        let Some(worker) = worker else { return false };
        if self.view.is_some()
            || self.pending.is_some()
            || !inbox::ordinary_linked_route(ctx, durable, chat)
            || durable.archived_locally(chat)
            || durable.context_chat(chat).is_some()
            || durable.history_pending(chat)
        {
            return false;
        }
        let Some(route) = durable.whatsapp_compose_route(chat) else {
            return false;
        };
        let Some(notice) = worker.latest_contact_card(route) else {
            return false;
        };
        repaint_expiry(ctx, notice);
        true
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
    ) {
        let (Some(worker), Some(chat)) = (worker, model.active_id()) else {
            return;
        };
        if !self.available(ctx, durable, Some(worker), chat) {
            return;
        }
        let Some(route) = durable.whatsapp_compose_route(chat) else {
            return;
        };
        let Some(notice) = worker.latest_contact_card(route) else {
            return;
        };
        let visit = Visit {
            window: shell::view_session_id(ctx),
            actor: durable.reading_scope_nonce(),
            epoch: worker.epoch,
            selection: shell::selection_generation(ctx),
            chat,
            route,
            notice,
        };
        if visit.current(ctx, durable, model, worker) {
            self.view = Some(View {
                visit,
                stage: Stage::Review,
                armed: false,
            });
            ctx.request_repaint();
        }
    }

    pub(super) fn close(&mut self) {
        self.view = None;
    }
    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn poll(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
    ) {
        let epoch = worker.map(|worker| worker.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.close();
            self.pending = None;
        }
        let (Some(worker), Some(expected)) = (worker, self.pending) else {
            return;
        };
        let details = match worker.card_results.try_recv() {
            Ok(reply) if reply.query == expected => reply.details,
            Err(std::sync::mpsc::TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => {
                ctx.request_repaint_after(WAIT);
                return;
            }
            _ => None,
        };
        self.pending = None;
        if let Some(view) = self.view.as_mut().filter(|view| {
            view.visit.notice == expected.notice
                && matches!(view.stage, Stage::Waiting)
                && view.visit.current(ctx, durable, model, worker)
        }) {
            view.stage = match (details, view.visit.prove(durable)) {
                (Some(details), Some(ticket)) if wire::valid_card_name(&details.name) => {
                    Stage::Check(details, ticket)
                }
                _ => Stage::Unavailable,
            };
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
        let visit = view.visit;
        let Some(worker) = worker.filter(|worker| visit.current(ctx, durable, model, worker))
        else {
            return;
        };
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            return;
        }
        repaint_expiry(ctx, visit.notice);
        let dialog=egui::Modal::new(Id::new(("recent-whatsapp-contact-card",visit.window,visit.chat)))
            .show(ctx,|ui|{
                ui.set_width(400.);
                ui.heading("Recent contact card");
                ui.label(&model.selected().name);
                let time=durable.activity_clock().format(visit.notice.received_ms);
                ui.weak(format!("Message time: {} · Not saved to history",time.label));
                let reveal=match &view.stage {
                    Stage::Review => {
                        ui.label("Reveal the name and any supported phone number shared in this recent WhatsApp message.");
                        fresh_activation(ctx,&ui.add_enabled(view.armed,egui::Button::new("Reveal contact card")))
                    }
                    Stage::Reveal(details)=>{
                        ui.add(egui::Label::new(egui::RichText::new(details.name.as_str()).strong()).selectable(false));
                        if let Some(phone)=&details.phone {
                            ui.add(egui::Label::new(phone.as_str()).selectable(false));
                        }
                        ui.weak("These details were shared in a message. Wasabi hasn’t verified the contact’s identity.");
                        false
                    }
                    Stage::Unavailable=>{ui.weak(UNAVAILABLE);false}
                    _=>{ui.spinner();ui.weak("Checking the exact recent card…");ctx.request_repaint_after(WAIT);false}
                };
                (ui.button("Close").clicked(), reveal)
            });
        if dialog.should_close() || dialog.inner.0 {
            return;
        }
        view.stage = match view.stage {
            Stage::Review if dialog.inner.1 => visit
                .prove(durable)
                .map_or(Stage::Unavailable, Stage::Authorize),
            Stage::Authorize(ticket) => match ticket.poll() {
                None => Stage::Authorize(ticket),
                Some(Ok(()))
                    if self.pending.is_none() && visit.current(ctx, durable, model, worker) =>
                {
                    if let Some(query) = worker.request_contact_card(visit.notice) {
                        self.pending = Some(query);
                        Stage::Waiting
                    } else {
                        Stage::Unavailable
                    }
                }
                _ => Stage::Unavailable,
            },
            Stage::Check(details, ticket) => match ticket.poll() {
                None => Stage::Check(details, ticket),
                Some(Ok(())) if visit.current(ctx, durable, model, worker) => {
                    Stage::Reveal(details)
                }
                _ => Stage::Unavailable,
            },
            stage => stage,
        };
        if !view.armed
            && matches!(view.stage, Stage::Review)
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
    fn latest_contact_card(&self, route: Route) -> Option<ContactCardNotice> {
        if route.group
            || !self.live.load(Ordering::Acquire)
            || !matches!(self.status(),Status::Linked(account) if route.account==account)
        {
            return None;
        }
        self.card_notices
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .rev()
            .copied()
            .find(|notice| {
                notice.account == route.account && notice.peer == route.peer && notice.live()
            })
    }

    fn has_contact_card(&self, notice: ContactCardNotice) -> bool {
        notice.live()
            && self.live.load(Ordering::Acquire)
            && matches!(self.status(),Status::Linked(account) if account==notice.account)
            && self
                .card_notices
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .contains(&notice)
    }

    fn request_contact_card(&self, notice: ContactCardNotice) -> Option<ContactCardQuery> {
        if !self.has_contact_card(notice) {
            return None;
        }
        let sequence = self.card_sequence.get().checked_add(1)?;
        let query = ContactCardQuery { sequence, notice };
        if !self.reply(Control::ReadContactCard(query)) {
            return None;
        }
        self.card_sequence.set(sequence);
        Some(query)
    }
}
