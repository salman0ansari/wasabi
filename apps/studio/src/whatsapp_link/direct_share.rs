//! Draftless explicit review for one static point or a manually entered
//! contact card. Nothing from these input fields goes to Studio history.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{SendTarget, compose_drafts::Route},
};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{
        DirectShareBody, DirectShareTicket, Location, OutgoingContact, SendOutcome,
        direct_share_remaining,
    },
};
use crate::{durable_text::DurableText, inbox, model::Model, shell, timeline};

fn can_use_chat(ctx: &Context, durable: &DurableText, worker: &Session, chat: u64) -> bool {
    worker.live.load(Ordering::Acquire)
        && !durable.is_whatsapp_self_chat(chat)
        && !durable.archived_locally(chat)
        && !durable.linked_date_open(chat)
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

fn point(latitude: &str, longitude: &str) -> Option<Location> {
    let point = Location {
        latitude_e5: parse_degrees(latitude, 9_000_000)?,
        longitude_e5: parse_degrees(longitude, 18_000_000)?,
    };
    point.valid().then_some(point)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Location,
    Contact,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Self::Location => "Share static location",
            Self::Contact => "Share contact card",
        }
    }

    fn note(self, outcome: SendOutcome) -> &'static str {
        match (self, outcome) {
            (Self::Location, SendOutcome::NotStarted) => "Wasabi didn’t start this location send.",
            (Self::Location, SendOutcome::HandedToConnection) => {
                "The pin was handed to the WhatsApp connection. Delivery isn’t confirmed."
            }
            (Self::Location, SendOutcome::Unknown) => {
                "The result isn’t confirmed, or this exact pin was already handed off. Wasabi won’t repeat it. Check the chat on your phone."
            }
            (Self::Contact, SendOutcome::NotStarted) => {
                "Wasabi didn’t start this contact-card send."
            }
            (Self::Contact, SendOutcome::HandedToConnection) => {
                "The contact card was handed to the WhatsApp connection. Delivery isn’t confirmed."
            }
            (Self::Contact, SendOutcome::Unknown) => {
                "The result isn’t confirmed, or this exact card was already handed off. Wasabi won’t repeat it. Check the chat on your phone."
            }
        }
    }
}

enum Fields {
    Coordinates(String, String),
    Contact(OutgoingContact),
}

impl Fields {
    fn empty(kind: Kind) -> Self {
        match kind {
            Kind::Location => Self::Coordinates(String::new(), String::new()),
            Kind::Contact => Self::Contact(OutgoingContact {
                name: String::new(),
                phone: String::new(),
            }),
        }
    }

    fn from_body(body: DirectShareBody) -> Self {
        match body {
            DirectShareBody::Location(point) => {
                Self::Coordinates(canonical(point.latitude_e5), canonical(point.longitude_e5))
            }
            DirectShareBody::Contact(card) => Self::Contact(card),
        }
    }

    fn into_body(self) -> Option<DirectShareBody> {
        match self {
            Self::Coordinates(lat, lon) => Some(DirectShareBody::Location(point(&lat, &lon)?)),
            Self::Contact(card) if OutgoingContact::valid_fields(&card.name, &card.phone) => {
                Some(DirectShareBody::Contact(card))
            }
            Self::Contact(_) => None,
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, editor: Id) -> (bool, &'static str) {
        match self {
            Self::Coordinates(lat, lon) => {
                ui.weak("Enter coordinates in decimal degrees, up to five decimal places. Wasabi doesn’t use your device location.");
                entry(
                    ui,
                    editor.with("first"),
                    "Latitude (−90 to 90)",
                    lat,
                    "12.34567",
                    24,
                );
                entry(
                    ui,
                    editor.with("second"),
                    "Longitude (−180 to 180)",
                    lon,
                    "-98.76543",
                    24,
                );
                (point(lat, lon).is_some(), "Review location")
            }
            Self::Contact(card) => {
                ui.weak("Enter one name and one international phone number. Wasabi won’t look up or import a contact.");
                entry(
                    ui,
                    editor.with("first"),
                    "Display name",
                    &mut card.name,
                    "Plain name",
                    OutgoingContact::NAME_BYTES,
                );
                entry(
                    ui,
                    editor.with("second"),
                    "Phone number",
                    &mut card.phone,
                    "+ followed by country code and digits",
                    OutgoingContact::PHONE_BYTES,
                );
                let ready = OutgoingContact::valid_fields(&card.name, &card.phone);
                if !ready && (!card.name.is_empty() || !card.phone.is_empty()) {
                    ui.weak("Use a short plain name and a + number with 7–15 digits. No spaces or extension in the number.");
                }
                (ready, "Review contact card")
            }
        }
    }
}

fn entry(ui: &mut egui::Ui, id: Id, label: &str, text: &mut String, hint: &str, limit: usize) {
    ui.label(label);
    ui.add(
        egui::TextEdit::singleline(text)
            .id(id)
            .desired_width(372.0)
            .char_limit(limit)
            .hint_text(hint),
    );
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

struct Proposal {
    body: DirectShareBody,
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
    kind: Kind,
    ctx: Context,
    editor: Id,
    armed: bool,
    phase: Phase,
}

impl View {
    fn forget_editor(&self) {
        for id in [self.editor.with("first"), self.editor.with("second")] {
            self.ctx
                .data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id));
            self.ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.forget_editor();
    }
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    pending: Option<DirectShareTicket>,
    view: Option<View>,
}

enum Click {
    None,
    Close,
    Review,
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

    pub(super) fn open_location(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
    ) {
        self.open(ctx, durable, model, worker, Kind::Location);
    }

    pub(super) fn open_contact(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
    ) {
        self.open(ctx, durable, model, worker, Kind::Contact);
    }

    fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
        kind: Kind,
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
            "outgoing-direct-share",
            kind.title(),
            owner.epoch,
            owner.owner,
            owner.window,
            owner.selection,
        ));
        self.epoch = Some(worker.epoch);
        self.view = Some(View {
            owner,
            kind,
            editor,
            ctx: ctx.clone(),
            armed: false,
            phase: Phase::Enter(Fields::empty(kind)),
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
        let Ok(reply) = worker.direct_share_results.try_recv() else {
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
            view.phase = Phase::Note(view.kind.note(reply.outcome));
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
        if view.kind == Kind::Contact
            && matches!(&view.phase, Phase::Review(proposal)
                if direct_share_remaining(proposal.until_ns).is_none())
        {
            view.phase = Phase::Note("This contact review expired. Nothing was handed off.");
        }

        let modal = egui::Modal::new(view.editor.with("modal")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.heading(view.kind.title());
            ui.label(format!("To: {}", view.owner.title));
            if view.kind == Kind::Location {
                ui.weak(format!("Saved direct chat #{}", view.owner.chat));
            } else {
                ui.weak("Saved WhatsApp direct chat");
            }
            let mut click = Click::None;
            match &mut view.phase {
                Phase::Enter(fields) => {
                    let (ready, label) = fields.show(ui, view.editor);
                    if fresh_activation(ctx, &ui.add_enabled(ready, egui::Button::new(label))) {
                        click = Click::Review;
                    }
                }
                Phase::Review(proposal) => {
                    let edit = match &proposal.body {
                        DirectShareBody::Location(point) => {
                            ui.strong(format!("Latitude: {}°", canonical(point.latitude_e5)));
                            ui.strong(format!("Longitude: {}°", canonical(point.longitude_e5)));
                            ui.weak("This shares a fixed point, not your live location. Wasabi doesn’t set an expiry.");
                            "Edit coordinates"
                        }
                        DirectShareBody::Contact(card) => {
                            ui.weak("Display name");
                            ui.strong(card.name.as_str());
                            ui.weak("Phone number");
                            ui.strong(card.phone.as_str());
                            ui.label("This shares the name and phone number with the person in this chat. Wasabi won’t save the card to your Workspace history.");
                            "Edit contact card"
                        }
                    };
                    let remaining = direct_share_remaining(proposal.until_ns);
                    if let Some(remaining) = remaining {
                        ctx.request_repaint_after(remaining);
                    } else {
                        ui.label(if view.kind == Kind::Contact {
                            "This contact review expired. Nothing was handed off."
                        } else {
                            "This review expired. Review the coordinates again."
                        });
                    }
                    ui.horizontal_wrapped(|ui| {
                        let edit = ui.add_enabled(
                            view.kind == Kind::Location || remaining.is_some(),
                            egui::Button::new(edit),
                        );
                        if fresh_activation(ctx, &edit) {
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
                Phase::Waiting => {
                    ui.label("Waiting for the handoff result. Closing doesn’t cancel a request already handed off.");
                }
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
        let phase = std::mem::replace(&mut view.phase, Phase::Note("Nothing was submitted."));
        view.phase = match (modal.inner, phase) {
            (Click::Review, Phase::Enter(fields)) => {
                view.armed = false;
                view.forget_editor();
                match (fields.into_body(), DirectShareBody::review_deadline()) {
                    (Some(body), Some(until_ns)) => Phase::Review(Proposal { body, until_ns }),
                    _ => Phase::Note("Couldn’t open a fresh review. Nothing was submitted."),
                }
            }
            (Click::Edit, Phase::Review(proposal))
                if view.kind == Kind::Location
                    || direct_share_remaining(proposal.until_ns).is_some() =>
            {
                view.armed = false;
                Phase::Enter(Fields::from_body(proposal.body))
            }
            (Click::Confirm, Phase::Review(proposal))
                if view.armed
                    && !self.pending()
                    && direct_share_remaining(proposal.until_ns).is_some() =>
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
                        Phase::Note("Couldn’t verify the saved direct chat. Nothing was submitted.")
                    }
                }
            }
            (_, Phase::Authority(proposal, ticket)) => match ticket.poll() {
                None if direct_share_remaining(proposal.until_ns).is_some() => {
                    Phase::Authority(proposal, ticket)
                }
                Some(Ok(route))
                    if !self.pending()
                        && view.owner.current(ctx, durable, model, worker)
                        && direct_share_remaining(proposal.until_ns).is_some() =>
                {
                    if let Some(ticket) = worker.send_direct_share(
                        view.owner.route,
                        route,
                        proposal.body,
                        proposal.until_ns,
                    ) {
                        self.pending = Some(ticket);
                        Phase::Waiting
                    } else {
                        Phase::Note(
                            "Couldn’t hand the request to the linked session. Wasabi won’t retry it.",
                        )
                    }
                }
                _ => Phase::Note("The review expired or the chat changed. Nothing was submitted."),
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
