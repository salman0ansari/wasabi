//! A deliberate, manual static point send. Coordinates never enter the
//! composer draft, Studio history, OS location access, or a map.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{SendTarget, compose_drafts::Route},
};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{Location, SendOutcome, StaticLocationTicket, location_review_remaining},
};
use crate::{durable_text::DurableText, inbox, model::Model, shell, timeline};

fn can_use_chat(ctx: &Context, durable: &DurableText, worker: &Session, chat: u64) -> bool {
    worker.live.load(Ordering::Acquire)
        && matches!(worker.status(), Status::Linked(account)
            if durable.whatsapp_compose_route(chat).is_some_and(|route| !route.group && route.account == account))
        && inbox::ordinary_linked_route(ctx, durable, chat)
        && !timeline::find_open(ctx, chat)
        && durable.context_chat(chat).is_none()
        && !durable.history_pending(chat)
        && !ctx.input(|input| input.viewport().close_requested())
}

// Parse ASCII decimal directly into fixed-point units. No float parsing,
// silent rounding, exponents, alternate coordinate formats or device hint.
fn parse_degrees(text: &str, max: i32) -> Option<i32> {
    if !(1..=10).contains(&text.len()) {
        return None;
    }
    let (negative, raw) = text
        .strip_prefix('-')
        .map_or((false, text), |rest| (true, rest));
    let (integer, decimals) = raw
        .split_once('.')
        .map_or((raw, None), |(a, b)| (a, Some(b)));
    if !(1..=3).contains(&integer.len())
        || !integer.bytes().all(|b| b.is_ascii_digit())
        || (integer.len() > 1 && integer.starts_with('0'))
    {
        return None;
    }
    let fractional = if let Some(digits) = decimals {
        if !(1..=5).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse::<i32>().ok()? * 10_i32.pow(5 - digits.len() as u32)
    } else {
        0
    };
    let magnitude = integer.parse::<i32>().ok()? * 100_000 + fractional;
    (magnitude <= max).then_some(if negative { -magnitude } else { magnitude })
}

fn canonical(value: i32) -> String {
    let signal = if value < 0 { "-" } else { "" };
    let absolute = value.unsigned_abs();
    format!("{signal}{}.{:05}", absolute / 100_000, absolute % 100_000)
}

#[derive(Default)]
struct Fields {
    latitude: String,
    longitude: String,
}

impl Fields {
    fn point(&self) -> Option<Location> {
        let point = Location {
            latitude_e5: parse_degrees(&self.latitude, 9_000_000)?,
            longitude_e5: parse_degrees(&self.longitude, 18_000_000)?,
        };
        point.valid().then_some(point)
    }

    fn from_point(point: Location) -> Self {
        Self {
            latitude: canonical(point.latitude_e5),
            longitude: canonical(point.longitude_e5),
        }
    }
}

struct Owner {
    route: Route,
    chat: u64,
    epoch: u64,
    owner: u128,
    window: u64,
    selection: u64,
    title: String,
}

impl Owner {
    fn current(
        &self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: &Session,
    ) -> bool {
        self.epoch == worker.epoch
            && self.owner == durable.reading_scope_nonce()
            && self.window == shell::view_session_id(ctx)
            && self.selection == shell::selection_generation(ctx)
            && durable.whatsapp_compose_route(self.chat) == Some(self.route)
            && model
                .active_chat()
                .is_some_and(|chat| chat.id == self.chat && chat.name == self.title)
            && model.query.trim().is_empty()
            && can_use_chat(ctx, durable, worker, self.chat)
    }
}

#[derive(Clone, Copy)]
struct Proposal {
    point: Location,
    until_ns: u64,
}

enum Phase {
    Enter(Fields),
    Review(Proposal),
    Authority(Proposal, Ticket<Vec<u8>>),
    Waiting,
    Note(&'static str),
}

struct View {
    owner: Owner,
    ctx: Context,
    editor: Id,
    armed: bool,
    phase: Phase,
}

impl Drop for View {
    fn drop(&mut self) {
        for id in [self.editor.with("lat"), self.editor.with("lon")] {
            self.ctx
                .data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id));
            self.ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
    }
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    pending: Option<StaticLocationTicket>,
    view: Option<View>,
}

enum Click {
    None,
    Close,
    Review(Location),
    Edit,
    Confirm,
}

impl Panel {
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn close(&mut self) {
        self.view = None;
    }

    pub(super) fn available(
        &self,
        ctx: &Context,
        durable: &DurableText,
        worker: Option<&Session>,
        chat: u64,
    ) -> bool {
        !self.pending()
            && !self.is_open()
            && worker.is_some_and(|worker| can_use_chat(ctx, durable, worker, chat))
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
    ) {
        let (Some(worker), Some(chat)) = (worker, model.active_chat()) else {
            return;
        };
        if !self.available(ctx, durable, Some(worker), chat.id)
            || ctx.input(|i| i.key_pressed(Key::Escape))
        {
            return;
        }
        let Some(route) = durable.whatsapp_compose_route(chat.id) else {
            return;
        };
        let owner = Owner {
            route,
            chat: chat.id,
            epoch: worker.epoch,
            owner: durable.reading_scope_nonce(),
            window: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            title: chat.name.clone(),
        };
        if !owner.current(ctx, durable, model, worker) {
            return;
        }
        let editor = Id::new((
            "outgoing-static-location",
            owner.owner,
            owner.window,
            owner.selection,
        ));
        self.epoch = Some(worker.epoch);
        self.view = Some(View {
            owner,
            editor,
            ctx: ctx.clone(),
            armed: false,
            phase: Phase::Enter(Fields::default()),
        });
        ctx.request_repaint();
    }

    pub(super) fn poll(&mut self, ctx: &Context, worker: Option<&Session>) {
        let epoch = worker.map(|worker| worker.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.pending = None;
            self.close();
        }
        let Some(worker) = worker else {
            return;
        };
        let Ok(reply) = worker.static_location_results.try_recv() else {
            return;
        };
        if self.pending != Some(reply.ticket) {
            return;
        }
        self.pending = None;
        if let Some(view) = self.view.as_mut()
            && matches!(view.phase, Phase::Waiting)
            && view.owner.route.account == reply.ticket.account
            && view.owner.route.peer == reply.ticket.peer
        {
            view.phase = Phase::Note(match reply.outcome {
                SendOutcome::NotStarted => "Wasabi didn’t start this location send.",
                SendOutcome::HandedToConnection => {
                    "The pin was handed to the WhatsApp connection. Delivery isn’t confirmed."
                }
                SendOutcome::Unknown => {
                    "The result isn’t confirmed, or this exact pin was already handed off. Wasabi won’t repeat it. Check the chat on your phone."
                }
            });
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
        let (Some(mut view), Some(worker)) = (self.view.take(), worker) else {
            return;
        };
        if !view.owner.current(ctx, durable, model, worker)
            || ctx.input(|input| input.key_pressed(Key::Escape))
        {
            return;
        }

        let modal = egui::Modal::new(view.editor.with("modal")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.heading("Share static location");
            ui.label(format!("To: {}", view.owner.title));
            ui.weak(format!("Saved direct chat #{}", view.owner.chat));
            let mut click = Click::None;
            match &mut view.phase {
                Phase::Enter(fields) => {
                    ui.weak("Enter coordinates in decimal degrees, up to five decimal places. Wasabi doesn’t use your device location.");
                    for (label, id, text, hint) in [
                        ("Latitude (−90 to 90)", "lat", &mut fields.latitude, "12.34567"),
                        ("Longitude (−180 to 180)", "lon", &mut fields.longitude, "-98.76543"),
                    ] {
                        ui.label(label);
                        ui.add(egui::TextEdit::singleline(text).id(view.editor.with(id))
                            .desired_width(372.0).char_limit(24).hint_text(hint));
                    }
                    let point = fields.point();
                    if fresh_activation(ctx, &ui.add_enabled(point.is_some(), egui::Button::new("Review location")))
                        && let Some(point) = point
                    {
                        click = Click::Review(point);
                    }
                }
                Phase::Review(proposal) => {
                    ui.strong(format!("Latitude: {}°", canonical(proposal.point.latitude_e5)));
                    ui.strong(format!("Longitude: {}°", canonical(proposal.point.longitude_e5)));
                    ui.weak("This shares a fixed point, not your live location. Wasabi doesn’t set an expiry.");
                    let remaining = location_review_remaining(proposal.until_ns);
                    if let Some(remaining) = remaining {
                        ctx.request_repaint_after(remaining);
                    } else {
                        ui.label("This review expired. Review the coordinates again.");
                    }
                    ui.horizontal_wrapped(|ui| {
                        if fresh_activation(ctx, &ui.button("Edit coordinates")) {
                            click = Click::Edit;
                        }
                        let confirm = ui.add_enabled(
                            view.armed && !self.pending() && remaining.is_some(),
                            egui::Button::new("Confirm send on WhatsApp"),
                        );
                        if fresh_activation(ctx, &confirm) {
                            click = Click::Confirm;
                        }
                    });
                }
                Phase::Authority(..) => { ui.spinner(); }
                Phase::Waiting => { ui.label("Waiting for the handoff result. Closing doesn’t cancel a request already handed off."); }
                Phase::Note(note) => { ui.label(*note); }
            }
            if ui.button("Close").clicked() { Click::Close } else { click }
        });
        if modal.should_close() || matches!(modal.inner, Click::Close) {
            return;
        }

        if !matches!(modal.inner, Click::None) {
            ctx.request_repaint();
        }
        let checking = matches!(&view.phase, Phase::Authority(..));
        let phase = std::mem::replace(&mut view.phase, Phase::Note("No location was submitted."));
        view.phase = match (modal.inner, phase) {
            (Click::Review(point), Phase::Enter(_)) => {
                view.armed = false;
                ctx.request_repaint();
                Location::review_deadline().map_or(
                    Phase::Note("Couldn’t open a fresh location review."),
                    |until_ns| Phase::Review(Proposal { point, until_ns }),
                )
            }
            (Click::Edit, Phase::Review(proposal)) => {
                view.armed = false;
                Phase::Enter(Fields::from_point(proposal.point))
            }
            (Click::Confirm, Phase::Review(proposal))
                if view.armed
                    && !self.pending()
                    && location_review_remaining(proposal.until_ns).is_some() =>
            {
                match durable.whatsapp_reviewed_direct_destination(
                    view.owner.chat,
                    view.owner.route.account,
                    SendTarget {
                        peer: view.owner.route.peer,
                        group: false,
                        label: view.owner.title.clone(),
                    },
                ) {
                    Ok(ticket) => Phase::Authority(proposal, ticket),
                    Err(_) => {
                        Phase::Note("Couldn’t verify the saved direct chat. No location was sent.")
                    }
                }
            }
            (_, Phase::Authority(proposal, ticket)) => match ticket.poll() {
                None if location_review_remaining(proposal.until_ns).is_some() => {
                    Phase::Authority(proposal, ticket)
                }
                Some(Ok(route))
                    if !self.pending()
                        && view.owner.current(ctx, durable, model, worker)
                        && location_review_remaining(proposal.until_ns).is_some() =>
                {
                    if let Some(ticket) = worker.send_static_location(
                        view.owner.route,
                        route,
                        proposal.point,
                        proposal.until_ns,
                    ) {
                        self.pending = Some(ticket);
                        Phase::Waiting
                    } else {
                        Phase::Note(
                            "Couldn’t hand the pin to the linked session. Wasabi won’t retry it.",
                        )
                    }
                }
                _ => Phase::Note("The review expired or the chat changed. No location was sent."),
            },
            (_, phase) => phase,
        };
        if matches!(&view.phase, Phase::Authority(..)) {
            ctx.request_repaint_after(Duration::from_millis(45));
        } else if checking {
            ctx.request_repaint();
        }
        if !view.armed
            && matches!(&view.phase, Phase::Review(_))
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
