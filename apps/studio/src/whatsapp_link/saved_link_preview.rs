//! Explicit local reveal of one intact received message's saved preview.
//! No browser, copy, fetch, tracking, send or receipt surface.
use std::time::Duration;

use eframe::egui::{self, Context, Id, Key, Label};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{compose_drafts::Route, link_previews::Preview},
};

use super::wire::{Mutation, Scope};
use crate::{durable_text::DurableText, model::Model, shell};

#[derive(Clone, Copy)]
struct Visit {
    window: u64,
    owner: u128,
    selection: u64,
    chat: u64,
    route: Route,
    message: u64,
}

impl Visit {
    fn current(self, ctx: &Context, durable: &DurableText, model: &Model) -> bool {
        self.window == shell::view_session_id(ctx)
            && self.owner == durable.reading_scope_nonce()
            && self.selection == shell::selection_generation(ctx)
            && durable.whatsapp_compose_route(self.chat) == Some(self.route)
            && crate::inbox::ordinary_linked_route(ctx, durable, self.chat)
            && model.query.trim().is_empty()
            && !crate::timeline::find_open(ctx, self.chat)
            && durable.context_chat(self.chat).is_none()
            && !durable.history_pending(self.chat)
            && durable.has_saved_link_preview(self.message)
            && !ctx.input(|input| input.viewport().close_requested())
            && model.active_chat().is_some_and(|chat| {
                chat.id == self.chat
                    && chat.messages.iter().any(|row| {
                        row.id == self.message
                            && !row.mine
                            && !row.revoked_on_whatsapp
                            && !row.edited_on_whatsapp
                    })
            })
    }
}

enum Load {
    Reading(Ticket<Preview>),
    Found(Preview),
    Unavailable,
}

struct View {
    visit: Visit,
    load: Load,
}

#[derive(Default)]
pub(super) struct Viewer(Option<View>);

impl Viewer {
    pub(super) fn is_open(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn close(&mut self) {
        self.0 = None;
    }

    pub(super) fn revoke(&mut self, chat: u64, message: u64) {
        if self
            .0
            .as_ref()
            .is_some_and(|view| view.visit.chat == chat && view.visit.message == message)
        {
            self.close();
        }
    }

    pub(super) fn revoke_pending(&mut self, account: Scope, events: &[Mutation]) {
        // If a matching chat has an observation in flight, close before a
        // previous snapshot can paint, even if its exact row isn't known yet.
        if self.0.as_ref().is_some_and(|view| {
            let route = view.visit.route;
            route.account == account
                && events
                    .iter()
                    .any(|event| event.peer == route.peer && event.group == route.group)
        }) {
            self.close();
        }
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        message: u64,
    ) {
        let Some(chat) = model.active_id() else {
            return;
        };
        let Some(route) = durable.whatsapp_compose_route(chat) else {
            return;
        };
        let visit = Visit {
            window: shell::view_session_id(ctx),
            owner: durable.reading_scope_nonce(),
            selection: shell::selection_generation(ctx),
            chat,
            route,
            message,
        };
        if self.is_open() || !visit.current(ctx, durable, model) {
            return;
        }
        let load = durable
            .read_whatsapp_link_preview(route, message)
            .map_or(Load::Unavailable, Load::Reading);
        self.0 = Some(View { visit, load });
        ctx.request_repaint();
    }

    pub(super) fn show(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        let Some(view) = &mut self.0 else {
            return;
        };
        if !view.visit.current(ctx, durable, model)
            || ctx.input(|input| input.key_pressed(Key::Escape))
        {
            self.close();
            return;
        }
        if let Load::Reading(ticket) = &view.load {
            if let Some(result) = ticket.poll() {
                view.load = result.map_or(Load::Unavailable, Load::Found);
            } else {
                ctx.request_repaint_after(Duration::from_millis(40));
            }
        }
        let visit = view.visit;
        let modal = egui::Modal::new(Id::new((
            "saved-whatsapp-link-preview",
            visit.owner,
            visit.window,
            visit.selection,
            visit.message,
        )))
        .show(ctx, |ui| {
            ui.set_width(420.);
            ui.heading("Link preview details");
            ui.weak("Supplied with this message. Wasabi hasn’t opened or verified the site.");
            match &view.load {
                Load::Reading(_) => {
                    ui.label("Reading the saved preview…");
                }
                Load::Unavailable => {
                    ui.label("The original saved preview is unavailable.");
                }
                Load::Found(preview) => {
                    ui.add(
                        Label::new(egui::RichText::new(&preview.title).strong()).selectable(false),
                    );
                    ui.add(
                        Label::new(format!("Host in message: {}", preview.host)).selectable(false),
                    );
                    if let Some(summary) = &preview.summary {
                        ui.add(Label::new(summary.as_str()).selectable(false));
                    }
                }
            }
            ui.button("Close").clicked()
        });
        if modal.inner || modal.should_close() {
            self.close();
            ctx.request_repaint();
        }
    }
}
