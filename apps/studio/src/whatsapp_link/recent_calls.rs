//! Session-only observations. No provider Calls list, call control,
//! notifications, or Workspace writes.
use std::{
    collections::BTreeMap,
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::whatsapp_text::compose_drafts::Route;

use super::{
    Session, Status,
    wire::{CALL_MAILBOX, CallObservation, CallOutcome, Scope},
};
use crate::{durable_text::DurableText, model::Model, shell};

const KEEP: usize = 128;
const SHOW: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    epoch: u64,
    workspace: u128,
    account: Scope,
}

fn owner(session: &Session, durable: &DurableText) -> Option<Owner> {
    if !session.live.load(Ordering::Acquire)
        || session.unlink_requested()
        || !durable.is_workspace()
    {
        return None;
    }
    let Status::Linked(account) = session.status() else {
        return None;
    };
    Some(Owner {
        epoch: session.epoch,
        workspace: durable.reading_scope_nonce(),
        account,
    })
}

struct Record {
    chat: u64,
    peer: Scope,
    key: Scope,
    observation: Option<CallObservation>,
}

#[derive(Clone, Copy)]
struct Visit {
    owner: Owner,
    window: u64,
    selection: u64,
    chat: u64,
    route: Route,
}

impl Visit {
    fn current(
        self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: &Session,
    ) -> bool {
        owner(session, durable) == Some(self.owner)
            && shell::view_session_id(ctx) == self.window
            && shell::selection_generation(ctx) == self.selection
            && model.active_id() == Some(self.chat)
            && model.query.trim().is_empty()
            && !crate::timeline::find_open(ctx, self.chat)
            && crate::inbox::ordinary_linked_route(ctx, durable, self.chat)
            && durable.context_chat(self.chat).is_none()
            && !durable.history_pending(self.chat)
            && durable.whatsapp_compose_route(self.chat) == Some(self.route)
            && !ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
    }
}

#[derive(Default)]
pub(super) struct Panel {
    owner: Option<Owner>,
    rows: Vec<Record>,
    cleared: BTreeMap<(u64, Scope), i64>,
    view: Option<Visit>,
    armed: bool,
}

impl Panel {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn poll(&mut self, ctx: &Context, durable: &DurableText, session: Option<&Session>) {
        let Some(session) = session else {
            self.reset();
            return;
        };
        let Some(current) = owner(session, durable) else {
            self.reset();
            for _ in 0..CALL_MAILBOX {
                if session.call_rows.try_recv().is_err() {
                    break;
                }
            }
            return;
        };
        if self
            .owner
            .is_some_and(|known| known.epoch == current.epoch && known != current)
        {
            // Never rebind one companion's outstanding observations to a
            // different Workspace owner or account.
            self.rows.clear();
            self.cleared.clear();
            self.view = None;
            return;
        }
        if self.owner != Some(current) {
            self.reset();
            self.owner = Some(current);
        }
        for _ in 0..CALL_MAILBOX {
            let Ok(observation) = session.call_rows.try_recv() else {
                return;
            };
            if observation.account != current.account {
                continue;
            }
            let Some(chat) = durable.known_direct_call_chat(current.account, observation.peer)
            else {
                continue; // No route creation, discovery, or other-account history.
            };
            self.adopt(chat, observation);
        }
        ctx.request_repaint();
    }

    fn adopt(&mut self, chat: u64, observation: CallObservation) {
        let peer = observation.peer;
        if let Some(row) = self
            .rows
            .iter_mut()
            .find(|row| row.chat == chat && row.peer == peer && row.key == observation.key)
        {
            // The public event can substitute its dispatch time for an
            // absent version. Never rank conflicting observations by it.
            if row.observation != Some(observation) {
                row.observation = None;
            }
            return;
        }
        if self.rows.len() >= KEEP
            || self
                .cleared
                .get(&(chat, peer))
                .is_some_and(|cutoff| observation.started_ms <= *cutoff)
        {
            return;
        }
        self.rows.push(Record {
            chat,
            peer,
            key: observation.key,
            observation: Some(observation),
        });
    }

    pub(super) fn available(
        &self,
        durable: &DurableText,
        session: Option<&Session>,
        chat: u64,
    ) -> bool {
        let Some(route) = durable.whatsapp_compose_route(chat) else {
            return false;
        };
        !route.group
            && route.peer != route.account
            && session
                .and_then(|worker| owner(worker, durable))
                .is_some_and(|scope| Some(scope) == self.owner && scope.account == route.account)
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
    ) {
        let Some((session, chat)) = session.zip(model.active_id()) else {
            return;
        };
        if self.is_open() || !self.available(durable, Some(session), chat) {
            return;
        }
        if let Some((scope, route)) = self.owner.zip(durable.whatsapp_compose_route(chat)) {
            let visit = Visit {
                owner: scope,
                window: shell::view_session_id(ctx),
                selection: shell::selection_generation(ctx),
                chat,
                route,
            };
            if visit.current(ctx, model, durable, session) {
                self.view = Some(visit);
                self.armed = false;
                ctx.request_repaint();
            }
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
    ) {
        let Some(visit) = self.view else {
            return;
        };
        if !session.is_some_and(|session| visit.current(ctx, model, durable, session)) {
            self.view = None;
            ctx.request_repaint();
            return;
        }
        let mut rows: Vec<_> = self
            .rows
            .iter()
            .filter(|row| row.chat == visit.chat && row.peer == visit.route.peer)
            .filter_map(|row| row.observation)
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.started_ms));
        let limited = self.rows.len() == KEEP;
        let modal = egui::Modal::new(Id::new(("recent-call-observations", visit.owner.epoch, visit.window, visit.selection)))
            .show(ctx, |ui| {
                ui.set_width(385.0);
                ui.heading("Recent call observations");
                ui.weak("Only supported outcomes seen on this connection. This isn’t WhatsApp’s call history.");
                if rows.is_empty() {
                    ui.label("No supported call outcomes were observed for this chat.");
                }
                if limited {
                    ui.weak("This connection’s observation limit was reached.");
                }
                egui::ScrollArea::vertical().max_height(295.0).show(ui, |ui| {
                    let clock = durable.activity_clock();
                    for row in rows.iter().take(SHOW) {
                        let caption = match row.outcome {
                            CallOutcome::Connected => "Connected",
                            CallOutcome::Missed => "Missed",
                            CallOutcome::Rejected => "Rejected",
                            CallOutcome::Cancelled => "Cancelled",
                            CallOutcome::AnsweredElsewhere => "Answered elsewhere",
                            CallOutcome::Failed => "Failed",
                        };
                        let direction = if row.placed { "Outgoing" } else { "Incoming" };
                        let time = clock.format(row.started_ms);
                        ui.label(format!("{direction} · {caption}"));
                        ui.weak(&time.label);
                        ui.separator();
                    }
                });
                ui.horizontal(|ui| {
                    let close = ui.button("Close").clicked();
                    let clear = ui.add_enabled(self.armed && !rows.is_empty(), egui::Button::new("Clear for this chat"));
                    (close, super::star_action::fresh_activation(ctx, &clear))
                }).inner
            });
        if modal.inner.0 || modal.should_close() {
            self.view = None;
            ctx.request_repaint();
            return;
        }
        if modal.inner.1 {
            // Erase time, direction and outcome. Retain only bounded opaque
            // dedup marks and a local cutoff for as-yet unread observations.
            let cutoff = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|d| i64::try_from(d.as_millis()).ok())
                .unwrap_or(i64::MAX);
            let prior = self
                .cleared
                .entry((visit.chat, visit.route.peer))
                .or_default();
            *prior = (*prior).max(cutoff);
            for row in &mut self.rows {
                if row.chat == visit.chat && row.peer == visit.route.peer {
                    row.observation = None;
                }
            }
            self.armed = false;
            ctx.request_repaint();
        } else if !self.armed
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
    }
}
