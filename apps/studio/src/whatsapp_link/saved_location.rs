//! Explicit text-only reveal of one saved pin. No map, clipboard, URL,
//! timeline mutation or companion call.
use std::time::Duration;

use eframe::egui::{self, Context, Id, Key, Label};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{compose_drafts::Route, locations::Coordinates},
};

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
            && durable.is_linked_location(self.message)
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
    Reading(Ticket<Coordinates>),
    Found(Coordinates),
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
            .read_whatsapp_location(route, message)
            .map_or(Load::Unavailable, Load::Reading);
        self.0 = Some(View { visit, load });
        ctx.request_repaint();
    }

    pub(super) fn show(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        let Some(view) = &mut self.0 else { return };
        // Drop results for an abandoned visit before coordinates can paint.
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
        let id = Id::new((
            "saved-whatsapp-location",
            visit.owner,
            visit.window,
            visit.selection,
            visit.message,
        ));
        let modal = egui::Modal::new(id).show(ctx, |ui| {
            ui.set_width(335.0);
            ui.heading("Saved location");
            ui.weak("A static point shared in this chat, not a live location.");
            match &view.load {
                Load::Reading(_) => {
                    ui.label("Reading the saved point…");
                }
                Load::Unavailable => {
                    ui.label("Coordinates are unavailable for this message.");
                }
                Load::Found(point) => {
                    ui.add(
                        Label::new(format!(
                            "Latitude: {:.5}°",
                            f64::from(point.latitude_e5) / 100_000.0
                        ))
                        .selectable(false),
                    );
                    ui.add(
                        Label::new(format!(
                            "Longitude: {:.5}°",
                            f64::from(point.longitude_e5) / 100_000.0
                        ))
                        .selectable(false),
                    );
                    ui.weak("Rounded to five decimal places.");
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
