//! Explicit session-scoped alerts for actual committed linked input. A
//! desktop attention request carries no sender, account or message content.
use std::{
    collections::{BTreeSet, VecDeque},
    sync::atomic::Ordering,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use eframe::egui::{self, Context, Id, UserAttentionType, ViewportCommand};
use wasabi_backend::whatsapp_text::notifications::{Arrival, Window};

use crate::{durable_text::DurableText, model::Model, shell};

use super::{Session, Status, wire::Scope};

const LIMIT: usize = 32;
const LIFE: Duration = Duration::from_secs(600);
const ATTENTION_INTERVAL: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    account: Scope,
    epoch: u64,
    actor: u128,
    view: u64,
}

impl Owner {
    fn at(ctx: &Context, durable: &DurableText, worker: &Session) -> Option<Self> {
        let Status::Linked(account) = worker.status() else {
            return None;
        };
        (worker.live.load(Ordering::Acquire)
            && durable.is_workspace()
            && !ctx.input(|i| i.viewport().close_requested()))
        .then(|| Self {
            account,
            epoch: worker.epoch,
            actor: durable.reading_scope_nonce(),
            view: shell::view_session_id(ctx),
        })
    }

    fn chat(self, durable: &DurableText, arrival: Arrival) -> Option<u64> {
        let chat = u64::try_from(arrival.chat).ok()?;
        let route = durable.whatsapp_chat_route(chat)?;
        (self.account == route.account
            && route.peer == arrival.peer
            && route.group == arrival.group)
            .then_some(chat)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct OptIn {
    owner: Owner,
    generation: u64,
    enabled_ms: i64,
}

#[derive(Clone, Copy)]
pub(super) struct Admission {
    opt_in: OptIn,
    taskbar_permit: Option<u64>,
    pub(super) window: Window,
}

struct Alert {
    arrival: Arrival,
    expires: Instant,
}

// Only arrivals admitted under the current taskbar setting may request
// attention. In-app notices do not depend on this independent permission.
#[derive(Default)]
struct TaskbarPolicy {
    serial: u64,
    permit: Option<u64>,
}

impl TaskbarPolicy {
    fn set(&mut self, enabled: bool) {
        if !enabled {
            self.permit = None;
        } else if self.permit.is_none()
            && let Some(serial) = self.serial.checked_add(1)
        {
            self.serial = serial;
            self.permit = Some(serial);
        }
    }

    fn permits(&self, admitted: Option<u64>) -> bool {
        admitted.is_some() && admitted == self.permit
    }
}

#[derive(Default)]
pub(super) struct Panel {
    owner: Option<Owner>,
    generation: u64,
    enabled: Option<OptIn>,
    alerts: VecDeque<Alert>,
    showing: Option<(Owner, u64)>,
    taskbar: TaskbarPolicy,
    attention: Option<Instant>,
}

fn wall_ms() -> Option<i64> {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

impl Panel {
    pub(super) fn sync(&mut self, ctx: &Context, durable: &DurableText, session: Option<&Session>) {
        let next = session.and_then(|worker| Owner::at(ctx, durable, worker));
        if self.owner != next {
            self.clear(ctx);
            self.showing = None;
            self.enabled = None;
            self.taskbar = TaskbarPolicy::default();
            self.owner = next;
        }
        let now = Instant::now();
        self.alerts.retain(|row| row.expires > now);
        if let Some(soonest) = self.alerts.front() {
            ctx.request_repaint_after(soonest.expires.saturating_duration_since(now));
        }
        if (self.alerts.is_empty() || ctx.input(|i| i.focused)) && self.attention.is_some() {
            self.reset_attention(ctx);
        }
        if session.is_some_and(|worker| worker.inbox_incomplete.load(Ordering::Acquire)) {
            self.clear(ctx);
        }
    }

    pub(super) fn available(&self) -> bool {
        self.owner.is_some()
    }

    pub(super) fn count(&self) -> usize {
        self.alerts.len()
    }

    pub(super) fn open(&mut self, ctx: &Context) {
        if let Some(owner) = self.owner {
            self.showing = Some((owner, shell::selection_generation(ctx)));
            ctx.request_repaint();
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.showing.is_some()
    }

    pub(super) fn stop(&mut self, ctx: &Context) {
        self.clear(ctx);
        self.enabled = None;
        self.taskbar = TaskbarPolicy::default();
        self.owner = None;
        self.showing = None;
    }

    fn reset_attention(&mut self, ctx: &Context) {
        if self.attention.take().is_some() {
            ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(
                UserAttentionType::Reset,
            ));
        }
    }

    fn clear(&mut self, ctx: &Context) {
        self.alerts.clear();
        self.reset_attention(ctx);
    }

    pub(super) fn admission(
        &self,
        ctx: &Context,
        durable: &DurableText,
        worker: &Session,
        account: Scope,
    ) -> Option<Admission> {
        let opt_in = self.enabled?;
        let observed_ms = wall_ms()?;
        if Owner::at(ctx, durable, worker) != Some(opt_in.owner)
            || opt_in.owner.account != account
            || worker.inbox_incomplete.load(Ordering::Acquire)
            || observed_ms < opt_in.enabled_ms
        {
            return None;
        }
        Some(Admission {
            opt_in,
            taskbar_permit: self.taskbar.permit,
            window: Window {
                enabled_ms: opt_in.enabled_ms,
                observed_ms,
            },
        })
    }

    pub(super) fn revoke(&mut self, ctx: &Context, chat: i64, message: i64) {
        self.alerts
            .retain(|row| (row.arrival.chat, row.arrival.message) != (chat, message));
        if self.alerts.is_empty() {
            self.reset_attention(ctx);
        }
    }

    pub(super) fn committed(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        worker: &Session,
        stamp: Admission,
        rows: Vec<Arrival>,
    ) {
        if self.enabled != Some(stamp.opt_in)
            || Owner::at(ctx, durable, worker) != Some(stamp.opt_in.owner)
            || worker.inbox_incomplete.load(Ordering::Acquire)
        {
            return;
        }
        let now = Instant::now();
        let Some(expires) = now.checked_add(LIFE) else {
            return;
        };
        let mut added = false;
        for arrival in rows.into_iter().rev() {
            if stamp.opt_in.owner.chat(durable, arrival).is_none() {
                continue;
            }
            if self.alerts.len() == LIMIT {
                self.alerts.pop_front();
            }
            self.alerts.push_back(Alert { arrival, expires });
            added = true;
        }
        if added {
            if self.taskbar.permits(stamp.taskbar_permit)
                && !ctx.input(|i| i.focused)
                && self
                    .attention
                    .is_none_or(|last| now.saturating_duration_since(last) >= ATTENTION_INTERVAL)
            {
                ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(
                    UserAttentionType::Informational,
                ));
                self.attention = Some(now);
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
    ) -> Option<u64> {
        let (owner, selection) = self.showing?;
        let Some(worker) = worker.filter(|worker| Owner::at(ctx, durable, worker) == Some(owner))
        else {
            self.showing = None;
            return None;
        };
        if shell::selection_generation(ctx) != selection {
            self.showing = None;
            return None;
        }
        #[derive(Clone, Copy)]
        enum Action {
            Stay,
            Close,
            Start,
            Stop,
            Taskbar(bool),
            Clear,
            Open(u64),
        }
        let incomplete = worker.inbox_incomplete.load(Ordering::Acquire);
        let dlg = egui::Modal::new(Id::new(("linked-notifications", owner.view))).show(ctx, |ui| {
            ui.set_width(408.0);
            ui.heading("Linked notifications");
            ui.weak("Recent messages saved from this connection. Names and text stay out of desktop attention requests.");
            let mut action = Action::Stay;
            if self.enabled.is_some() {
                let mut taskbar = self.taskbar.permit.is_some();
                if ui.add_enabled(!incomplete, egui::Checkbox::new(
                    &mut taskbar, "Request taskbar attention when unfocused",
                )).changed() {
                    action = Action::Taskbar(taskbar);
                }
                ui.weak("This connection only. In-app alerts stay on either way.");
                if ui.button("Turn off for this connection").clicked() {
                    action = Action::Stop;
                }
            } else {
                ui.label("Off by default. Turning alerts on also enables taskbar attention until you turn it off or disconnect.");
                if ui.add_enabled(!incomplete, egui::Button::new("Turn on for this connection")).clicked() {
                    action = Action::Start;
                }
            }
            if incomplete {
                ui.label("Settings updates were incomplete. New alerts are paused.");
            }
            if self.alerts.is_empty() {
                if self.enabled.is_some() && !incomplete {
                    ui.label("No recent linked notifications.");
                }
            } else if !incomplete {
                let mut seen = BTreeSet::new();
                egui::ScrollArea::vertical().max_height(330.0).show(ui, |ui| {
                    for alert in self.alerts.iter().rev() {
                        let Some(chat) = owner.chat(durable, alert.arrival) else { continue; };
                        if !seen.insert(chat) {
                            continue;
                        }
                        let Some(saved) = model.chats.iter().find(|row| row.id == chat) else { continue; };
                        let n = self.alerts.iter().filter(|row| row.arrival.chat == alert.arrival.chat).count();
                        ui.push_id(chat, |ui| {
                            if ui.button(&saved.name).on_hover_text("Open saved chat").clicked()
                                && matches!(action, Action::Stay)
                            {
                                action = Action::Open(chat);
                            }
                            ui.weak(if n == 1 { "1 new saved message".to_owned() } else {
                                format!("{n} new saved messages")
                            });
                            ui.separator();
                        });
                    }
                });
                if ui.button("Clear notifications").clicked() && matches!(action, Action::Stay) {
                    action = Action::Clear;
                }
            }
            if ui.button("Close").clicked() { Action::Close } else { action }
        });
        if dlg.should_close() || matches!(dlg.inner, Action::Close) {
            self.showing = None;
            ctx.request_repaint();
            return None;
        }
        match dlg.inner {
            Action::Start
                if Owner::at(ctx, durable, worker) == Some(owner)
                    && !worker.inbox_incomplete.load(Ordering::Acquire) =>
            {
                if let (Some(generation), Some(enabled_ms)) =
                    (self.generation.checked_add(1), wall_ms())
                {
                    self.generation = generation;
                    self.enabled = Some(OptIn {
                        owner,
                        generation,
                        enabled_ms,
                    });
                    self.taskbar.set(true);
                }
            }
            Action::Stop => {
                self.enabled = None;
                self.taskbar = TaskbarPolicy::default();
                self.clear(ctx);
                ctx.request_repaint();
            }
            Action::Taskbar(enabled)
                if Owner::at(ctx, durable, worker) == Some(owner)
                    && self.enabled.is_some_and(|opt_in| opt_in.owner == owner)
                    && !worker.inbox_incomplete.load(Ordering::Acquire) =>
            {
                self.taskbar.set(enabled);
                if !enabled {
                    self.reset_attention(ctx);
                }
                ctx.request_repaint();
            }
            Action::Clear => self.clear(ctx),
            Action::Open(chat) if Owner::at(ctx, durable, worker) == Some(owner) => {
                self.alerts.retain(|row| row.arrival.chat != chat as i64);
                if self.alerts.is_empty() {
                    self.reset_attention(ctx);
                }
                self.showing = None;
                return Some(chat);
            }
            _ => {}
        }
        None
    }
}
