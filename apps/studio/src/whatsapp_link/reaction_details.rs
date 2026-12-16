//! The details sheet never sends, changes a reaction, or opens another
//! message. Actor bindings are transient and never rendered.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::reaction_details::{ActorMatches, Details, Lookup},
};

use super::{
    Session, Status,
    star_action::Visit,
    wire::{Mutation, Reaction, ReactionActorBindings, ReactionActorTicket, Scope},
};
use crate::{durable_text::DurableText, model::Model};

const POLL: Duration = Duration::from_millis(45);

enum Phase {
    Read(Ticket<Lookup>),
    Matching(Lookup, ReactionActorTicket),
    Matched(Lookup, ReactionActorBindings),
    Finishing(Ticket<Details>),
    Ready(Details),
    Unavailable,
}

struct View {
    visit: Visit,
    catalogue: u64,
    phase: Phase,
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    pending: Option<ReactionActorTicket>,
    view: Option<View>,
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
        worker: Option<&Session>,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        !self.pending() && !self.is_open()
            && worker.is_some_and(|worker| worker.live.load(Ordering::Acquire)
                && matches!(worker.status(), Status::Linked(account)
                    if durable.whatsapp_compose_route(chat).is_some_and(|route| route.account == account
                        && (route.group || !worker.private_removals_incomplete.load(Ordering::Acquire)))))
    }

    pub(super) fn affected(
        &self,
        account: Scope,
        reactions: &[Reaction],
        events: &[Mutation],
    ) -> bool {
        self.view.as_ref().is_some_and(|view| {
            let visit = view.visit;
            visit.account == account
                && (reactions
                    .iter()
                    .any(|r| r.peer == visit.peer && r.group == visit.group())
                    || events
                        .iter()
                        .any(|e| e.peer == visit.peer && e.group == visit.group()))
        })
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: Option<&Session>,
        catalogue: u64,
        message: u64,
    ) {
        let Some(worker) =
            worker.filter(|worker| self.available(Some(worker), durable, model.active))
        else {
            return;
        };
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            return;
        }
        let Some(visit) = Visit::capture_reaction_details(ctx, model, durable, worker, message)
        else {
            return;
        };
        let include_names = !worker.contacts_incomplete.load(Ordering::Acquire);
        let phase = durable
            .review_linked_reaction_details(visit.chat, message, include_names)
            .map_or(Phase::Unavailable, Phase::Read);
        self.epoch = Some(worker.epoch);
        self.view = Some(View {
            visit,
            catalogue,
            phase,
        });
        ctx.request_repaint();
    }

    pub(super) fn poll(&mut self, ctx: &Context, worker: Option<&Session>) {
        let epoch = worker.map(|s| s.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.pending = None;
            self.close();
        }
        let Some(worker) = worker else {
            return;
        };
        let Ok(reply) = worker.reaction_actor_results.try_recv() else {
            return;
        };
        if self.pending != Some(reply.ticket) {
            return;
        }
        self.pending = None;
        if let Some(view) = self.view.as_mut() {
            let phase = std::mem::replace(&mut view.phase, Phase::Unavailable);
            view.phase = match phase {
                Phase::Matching(lookup, ticket) if ticket == reply.ticket => {
                    reply.bindings.map_or(Phase::Unavailable, |bindings| {
                        Phase::Matched(lookup, bindings)
                    })
                }
                other => other,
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
        stable_catalogue: Option<u64>,
    ) {
        let (Some(mut view), Some(worker)) = (self.view.take(), worker) else {
            return;
        };
        let visit = view.visit;
        if Some(view.catalogue) != stable_catalogue
            || !visit.current(ctx, model, durable, worker)
            || (!visit.group() && worker.private_removals_incomplete.load(Ordering::Acquire))
            || ctx.input(|i| i.key_pressed(Key::Escape))
        {
            ctx.request_repaint();
            return;
        }
        let modal = egui::Modal::new(Id::new((
            "linked-reaction-details",
            visit.window,
            visit.chat,
            visit.message,
        )))
        .show(ctx, |ui| {
            ui.set_width(405.0);
            ui.heading("WhatsApp reaction details");
            match &view.phase {
                Phase::Ready(details) => draw(ui, details),
                Phase::Unavailable => {
                    ui.label("The saved reactions for this exact message aren’t available.");
                }
                _ => {
                    ui.spinner();
                }
            }
            ui.button("Close").clicked()
        });
        if modal.should_close() || modal.inner {
            return;
        }
        let needs_redraw = !matches!(&view.phase, Phase::Ready(_) | Phase::Unavailable);
        view.phase = match view.phase {
            Phase::Read(ticket) => match ticket.poll() {
                Some(Ok(lookup))
                    if self.pending.is_none()
                        && lookup.route().account == visit.account
                        && lookup.route().peer == visit.peer
                        && lookup.route().group == visit.group()
                        && u64::try_from(lookup.route().conversation).ok() == Some(visit.chat) =>
                {
                    if let Some(request) = worker.match_reaction_actors(&lookup) {
                        self.pending = Some(request);
                        Phase::Matching(lookup, request)
                    } else {
                        Phase::Unavailable
                    }
                }
                Some(_) => Phase::Unavailable,
                None => Phase::Read(ticket),
            },
            Phase::Matched(lookup, ReactionActorBindings { own, contacts })
                if visit.group() || worker.direct_reactor(visit.account) == Some(own) =>
            {
                let names = if worker.contacts_incomplete.load(Ordering::Acquire) {
                    Vec::new()
                } else {
                    contacts
                };
                durable
                    .linked_reaction_details(
                        lookup,
                        ActorMatches {
                            own,
                            contacts: names,
                        },
                    )
                    .map_or(Phase::Unavailable, Phase::Finishing)
            }
            Phase::Matched(..) => Phase::Unavailable,
            Phase::Finishing(ticket) => match ticket.poll() {
                Some(Ok(details)) => Phase::Ready(details),
                Some(Err(_)) => Phase::Unavailable,
                None => Phase::Finishing(ticket),
            },
            phase => phase,
        };
        if matches!(
            &view.phase,
            Phase::Read(_) | Phase::Matching(..) | Phase::Finishing(_)
        ) {
            ctx.request_repaint_after(POLL);
        } else if needs_redraw {
            ctx.request_repaint();
        }
        self.view = Some(view);
    }
}

fn draw(ui: &mut egui::Ui, details: &Details) {
    ui.weak("Supported reactions saved on this device, not a complete WhatsApp list.");
    let headings = [
        "👍 Like",
        "❤️ Love",
        "😂 Laugh",
        "😮 Surprise",
        "😢 Sad",
        "🙏 Thanks",
        "🔥 Fire",
    ];
    let mut any = false;
    egui::ScrollArea::vertical()
        .max_height(285.0)
        .show(ui, |ui| {
            for (title, group) in headings.into_iter().zip(&details.glyphs) {
                if !group.you && group.contact_names.is_empty() && group.other == 0 {
                    continue;
                }
                any = true;
                ui.strong(title);
                if group.you {
                    ui.label("You");
                }
                for name in &group.contact_names {
                    ui.add(egui::Label::new(name.as_str()).selectable(false));
                }
                if group.other != 0 {
                    ui.weak(if group.other == 1 {
                        "1 other saved reaction".into()
                    } else {
                        format!("{} other saved reactions", group.other)
                    });
                }
                ui.add_space(5.0);
            }
        });
    if !any {
        ui.label("No supported reactions were found in the saved snapshot.");
    }
    if details.limited {
        ui.weak("Only a bounded portion of the saved reaction records was checked.");
    }
}
