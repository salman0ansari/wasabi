//! Deliberate single-destination forward of one exact local own-direct row.
//! This picker does not change selection, drafts, unread or saved history.
use std::time::Duration;

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{
        SendTarget,
        compose_drafts::Route,
        group_details::ReviewedGroupDestination,
        own_forward::{Authorized, Review},
    },
};

use crate::whatsapp_link::{
    star_action::{Visit, fresh_activation},
    wire::{
        ContentShareBody, ContentShareTicket, Mutation, OwnForward, Scope, SendOutcome,
        content_share_remaining,
    },
};
use crate::{durable_text::DurableText, model::Model, whatsapp_link::Session};

const PAGE: usize = 8;

struct Destination {
    route: Route,
    label: String,
    group_subject: Option<String>,
}

impl Destination {
    fn current(&self, durable: &DurableText, model: &Model) -> Option<u64> {
        let chat = u64::try_from(self.route.conversation).ok()?;
        (durable.whatsapp_compose_route(chat) == Some(self.route)
            && model
                .chats
                .iter()
                .any(|row| row.id == chat && row.name == self.label))
        .then_some(chat)
    }

    fn target(&self) -> SendTarget {
        SendTarget {
            peer: self.route.peer,
            group: self.route.group,
            label: self.label.clone(),
        }
    }
}

#[derive(Default)]
struct Picker {
    filter: String,
    page: usize,
    groups: bool,
}

impl Picker {
    fn rows(&self, visit: Visit, durable: &DurableText, model: &Model) -> Vec<Destination> {
        let needle = self.filter.trim().to_lowercase();
        model
            .chats
            .iter()
            .filter_map(|chat| {
                let route = durable.whatsapp_compose_route(chat.id)?;
                (chat.id != visit.chat
                    && route.account == visit.account
                    && route.peer != visit.account
                    && route.peer != visit.peer
                    && route.group == self.groups
                    && (1..=256).contains(&chat.name.len())
                    && (needle.is_empty() || chat.name.to_lowercase().contains(&needle)))
                .then(|| Destination {
                    route,
                    label: chat.name.clone(),
                    group_subject: None,
                })
            })
            .skip(self.page.saturating_mul(PAGE))
            .take(PAGE + 1)
            .collect()
    }
}

enum Phase {
    Reading(Ticket<Review>),
    Pick(Review, Picker),
    GroupCheck(Review, Destination, Ticket<ReviewedGroupDestination>),
    Review(Review, Destination, u64),
    Authority(Destination, u64, Ticket<Authorized>),
    Waiting(ContentShareTicket),
    Note(&'static str),
}

enum Click {
    None,
    Pick(Destination),
    Back,
    Confirm,
    Close,
}

pub(super) struct View {
    visit: Visit,
    source_key: Option<Scope>,
    armed: bool,
    ctx: Context,
    filter_id: Id,
    phase: Phase,
}

impl Drop for View {
    fn drop(&mut self) {
        self.ctx
            .data_mut(|data| data.remove::<egui::text_edit::TextEditState>(self.filter_id));
        self.ctx
            .memory_mut(|memory| memory.surrender_focus(self.filter_id));
    }
}

impl View {
    pub(super) fn open(
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: &Session,
        id: u64,
    ) -> Option<Self> {
        let visit = Visit::capture_own(ctx, model, durable, worker, id)?;
        if visit.group()
            || visit.account == visit.peer
            || durable.linked_date_open(visit.chat)
            || ctx.input(|i| i.key_pressed(Key::Escape))
        {
            return None;
        }
        let phase = match durable.review_own_forward(visit.chat, id, visit.account) {
            Ok(ticket) => Phase::Reading(ticket),
            Err(_) => Phase::Note("This saved text can’t be reviewed for forwarding."),
        };
        Some(Self {
            visit,
            source_key: None,
            armed: false,
            ctx: ctx.clone(),
            filter_id: Id::new((
                "whatsapp-own-forward-filter",
                visit.window,
                visit.chat,
                id,
                worker.epoch,
            )),
            phase,
        })
    }

    pub(super) fn affected(&self, account: Scope, events: &[Mutation]) -> bool {
        self.visit.account == account
            && events.iter().any(|event| {
                event.own
                    && !event.group
                    && event.peer == self.visit.peer
                    && self.source_key.is_none_or(|key| event.target == key)
            })
    }

    pub(super) fn finish(&mut self, ticket: ContentShareTicket, outcome: SendOutcome) {
        if matches!(self.phase, Phase::Waiting(expected) if expected == ticket) {
            self.phase = Phase::Note(match outcome {
                SendOutcome::HandedToConnection => {
                    "The forward was handed to the WhatsApp connection. Delivery isn’t confirmed."
                }
                SendOutcome::NotStarted => {
                    "Wasabi couldn’t verify this forward or start sending it."
                }
                SendOutcome::Unknown => {
                    "The result is unknown, or this exact forward was already handed off. Wasabi won’t repeat it. Check the destination on your phone."
                }
            });
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: &Session,
        pending: &mut Option<ContentShareTicket>,
    ) -> bool {
        let visit = self.visit;
        if !visit.current(ctx, model, durable, worker)
            || durable.linked_date_open(visit.chat)
            || ctx.input(|i| i.key_pressed(Key::Escape))
        {
            return false;
        }

        // An observed destination change permanently retires this group
        // review, including any unadmitted local ticket. Returning to the
        // same label or route never revives it. Waiting needed no new handoff.
        let stale_group = match &self.phase {
            Phase::GroupCheck(_, target, _)
            | Phase::Review(_, target, _)
            | Phase::Authority(target, _, _)
                if target.route.group =>
            {
                target.current(durable, model).is_none()
            }
            _ => false,
        };
        if stale_group {
            self.phase = Phase::Note(
                "This saved group changed or is unavailable. Open a new review to forward.",
            );
            self.armed = false;
            ctx.request_repaint();
        }

        if let Phase::Reading(ticket) = &self.phase
            && let Some(result) = ticket.poll()
        {
            self.phase = match result {
                Ok(review)
                    if u64::try_from(review.source.message()).ok() == Some(visit.message)
                        && durable.whatsapp_compose_route(visit.chat)
                            == Some(review.source.route())
                        && model
                            .active_chat()
                            .and_then(|chat| {
                                chat.messages.iter().find(|row| row.id == visit.message)
                            })
                            .is_some_and(|row| {
                                row.text == review.body
                                    && durable.linked_intact_own_direct_text(visit.chat, row)
                            }) =>
                {
                    self.source_key = Some(review.source.key());
                    Phase::Pick(review, Picker::default())
                }
                _ => {
                    Phase::Note("Only intact unquoted text sent from Wasabi can be forwarded here.")
                }
            };
        }

        let modal = egui::Modal::new(self.filter_id.with("dialog")).show(ctx, |ui| {
            ui.set_width(434.);
            ui.heading("Forward your text on WhatsApp");
            if let Some(chat) = model.active_chat() {
                ui.label(format!("From: {}", chat.name));
            }
            ui.weak(format!("Saved message #{}", visit.message));
            let mut click = Click::None;
            match &mut self.phase {
                Phase::Reading(_) | Phase::GroupCheck(..) | Phase::Authority(..) => {
                    ui.spinner();
                    ctx.request_repaint_after(Duration::from_millis(45));
                }
                Phase::Pick(review, picker) => {
                    show_text(ui, &review.body);
                    ui.weak("Choose one different saved chat on this linked account.");
                    let switched = ui.horizontal(|ui| {
                        let direct = ui.selectable_label(!picker.groups, "Direct chats");
                        let group = ui.selectable_label(picker.groups, "Groups");
                        if fresh_activation(ctx, &direct) {
                            std::mem::replace(&mut picker.groups, false)
                        } else if fresh_activation(ctx, &group) {
                            !std::mem::replace(&mut picker.groups, true)
                        } else {
                            false
                        }
                    }).inner;
                    let filter = ui.add(egui::TextEdit::singleline(&mut picker.filter)
                        .id(self.filter_id).hint_text("Find a saved chat").char_limit(64));
                    if switched || filter.changed() {
                        picker.page = 0;
                    }
                    let rows = picker.rows(visit, durable, model);
                    if rows.is_empty() {
                        ui.label(if picker.groups {
                            "No matching saved groups on this linked account."
                        } else {
                            "No matching saved direct chats on this linked account."
                        });
                    }
                    let has_more = rows.len() > PAGE;
                    egui::ScrollArea::vertical().id_salt("forward-recipients").max_height(224.).show(ui, |ui| {
                        for target in rows.into_iter().take(PAGE) {
                            let button = ui.push_id(target.route.conversation, |ui| {
                                ui.label(egui::Label::new(target.label.as_str()).truncate());
                                let kind = if target.route.group { "group" } else { "chat" };
                                ui.button(format!("Review {kind} #{}", target.route.conversation))
                            }).inner;
                            if !switched && !filter.changed() && fresh_activation(ctx, &button) {
                                click = Click::Pick(target);
                                break;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        if fresh_activation(ctx, &ui.add_enabled(picker.page > 0, egui::Button::new("Previous chats"))) {
                            picker.page = picker.page.saturating_sub(1);
                        }
                        if fresh_activation(ctx, &ui.add_enabled(has_more, egui::Button::new("More chats"))) {
                            picker.page = picker.page.saturating_add(1);
                        }
                    });
                }
                Phase::Review(review, target, until) => {
                    ui.label(format!("To: {}", target.label));
                    let kind = if target.route.group { "group" } else { "direct chat" };
                    ui.weak(format!("Saved {kind} #{}", target.route.conversation));
                    show_text(ui, &review.body);
                    ui.label(if target.route.group {
                        "This shares the text with this group’s members, with WhatsApp’s forward marker. It does not include a quote or original chat details."
                    } else {
                        "This sends the text to a different chat with WhatsApp’s forward marker. It does not send a quote or original chat details."
                    });
                    let remaining = content_share_remaining(*until);
                    if let Some(remaining) = remaining {
                        ctx.request_repaint_after(remaining);
                    } else {
                        ui.weak("This review expired. Choose the recipient again.");
                    }
                    ui.horizontal_wrapped(|ui| {
                        if fresh_activation(ctx, &ui.button("Choose another chat")) {
                            click = Click::Back;
                        }
                        let confirm = ui.add_enabled(
                            self.armed && remaining.is_some() && pending.is_none()
                                && target.current(durable, model).is_some(),
                            egui::Button::new(if target.route.group {
                                "Confirm forward to group"
                            } else {
                                "Confirm forward on WhatsApp"
                            }),
                        );
                        if fresh_activation(ctx, &confirm) {
                            click = Click::Confirm;
                        }
                    });
                }
                Phase::Waiting(_) => {
                    ui.label("Waiting for the handoff result. Closing does not cancel a request already handed off.");
                }
                Phase::Note(note) => { ui.label(*note); }
            }
            if ui.button("Close").clicked() { Click::Close } else { click }
        });
        if modal.should_close() || matches!(&modal.inner, Click::Close) {
            return false;
        }
        if !matches!(&modal.inner, Click::None) {
            ctx.request_repaint();
        }
        let phase = std::mem::replace(&mut self.phase, Phase::Note("No forward was submitted."));
        self.phase = match (modal.inner, phase) {
            (Click::Pick(target), Phase::Pick(review, _)) if target.route.group => {
                self.armed = false;
                match target.current(durable, model).and_then(|chat| {
                    durable
                        .review_group_destination(chat, visit.account, target.target())
                        .ok()
                }) {
                    Some(ticket) => Phase::GroupCheck(review, target, ticket),
                    None => Phase::Note(
                        "This saved group could not be verified. No forward was submitted.",
                    ),
                }
            }
            (_, Phase::GroupCheck(review, mut target, ticket)) => match ticket.poll() {
                None => Phase::GroupCheck(review, target, ticket),
                Some(Ok(proof))
                    if proof.subject.is_some() && target.current(durable, model).is_some() =>
                {
                    target.group_subject = proof.subject;
                    match ContentShareBody::review_deadline() {
                        Some(until) => Phase::Review(review, target, until),
                        None => {
                            Phase::Note("Couldn’t start a fresh review. No forward was submitted.")
                        }
                    }
                }
                _ => {
                    Phase::Note("This saved group could not be verified. No forward was submitted.")
                }
            },
            (Click::Pick(target), Phase::Pick(review, _)) => {
                self.armed = false;
                match ContentShareBody::review_deadline() {
                    Some(until) => Phase::Review(review, target, until),
                    None => Phase::Note("Couldn’t start a fresh review. No forward was submitted."),
                }
            }
            (Click::Back, Phase::Review(review, target, _)) => {
                self.armed = false;
                Phase::Pick(
                    review,
                    Picker {
                        groups: target.route.group,
                        ..Picker::default()
                    },
                )
            }
            (Click::Confirm, Phase::Review(review, target, until))
                if self.armed
                    && pending.is_none()
                    && content_share_remaining(until).is_some()
                    && target.current(durable, model).is_some() =>
            {
                let authorization = if target.route.group {
                    durable.authorize_own_group_forward(
                        review.source,
                        target.route,
                        target.label.clone(),
                    )
                } else {
                    durable.authorize_own_forward(review.source, target.route, target.label.clone())
                };
                match authorization {
                    Ok(ticket) => Phase::Authority(target, until, ticket),
                    Err(_) => Phase::Note(
                        "The source or recipient could not be rechecked. No forward was submitted.",
                    ),
                }
            }
            (_, Phase::Authority(target, until, ticket)) => match ticket.poll() {
                None if content_share_remaining(until).is_some() => {
                    Phase::Authority(target, until, ticket)
                }
                Some(Ok(auth))
                    if pending.is_none()
                        && content_share_remaining(until).is_some()
                        && u64::try_from(auth.source.message()).ok() == Some(visit.message)
                        && durable.whatsapp_compose_route(visit.chat)
                            == Some(auth.source.route())
                        && self.source_key == Some(auth.source.key())
                        && auth.destination == target.route.peer
                        && auth.destination_group_subject == target.group_subject
                        && auth.destination_group_subject.is_some() == target.route.group
                        && target.current(durable, model).is_some() =>
                {
                    handoff(worker, target, auth, until, pending)
                }
                _ => Phase::Note(
                    "The source or recipient changed, or the review expired. No forward was submitted.",
                ),
            },
            (_, phase) => phase,
        };
        if matches!(self.phase, Phase::GroupCheck(..) | Phase::Authority(..)) {
            ctx.request_repaint_after(Duration::from_millis(45));
        }
        if !self.armed
            && matches!(self.phase, Phase::Review(..))
            && ctx.input(|i| {
                i.raw.events.is_empty()
                    && !i.pointer.any_down()
                    && !i.key_down(Key::Enter)
                    && !i.key_down(Key::Space)
            })
        {
            self.armed = true;
            ctx.request_repaint();
        }
        true
    }
}

fn show_text(ui: &mut egui::Ui, text: &str) {
    egui::ScrollArea::vertical()
        .id_salt("forward-source")
        .max_height(132.)
        .show(ui, |ui| {
            ui.add(egui::Label::new(text).selectable(false));
        });
}

fn handoff(
    worker: &Session,
    target: Destination,
    auth: Authorized,
    until: u64,
    pending: &mut Option<ContentShareTicket>,
) -> Phase {
    let source = auth.source;
    let body = ContentShareBody::Forward(Box::new(OwnForward {
        peer: source.route().peer,
        route: auth.source_route,
        key: source.key(),
        capsule: auth.source_capsule,
        body: auth.body,
    }));
    if let Some(ticket) = worker.send_content_share(
        target.route,
        auth.destination_route,
        body,
        until,
        auth.destination_group_subject,
    ) {
        *pending = Some(ticket);
        Phase::Waiting(ticket)
    } else {
        Phase::Note("Couldn’t hand off this forward. Wasabi won’t retry it.")
    }
}
