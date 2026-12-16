//! A temporary read-only view of this connection's own read receipt setting.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};

use crate::shell;

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{ReadPrivacyObservation, ReadPrivacyQuery, ReadPrivacyValue, Scope},
};

enum Stage {
    Review,
    Waiting,
    Observed(ReadPrivacyObservation),
    Unknown,
    Expired,
}

struct View {
    window: u64,
    epoch: u64,
    scope: Scope,
    armed: bool,
    stage: Stage,
}

impl View {
    fn owns(&self, ctx: &Context, worker: &Session) -> bool {
        self.window == shell::view_session_id(ctx)
            && self.epoch == worker.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(), Status::Linked(scope) if scope == self.scope)
            && !ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
    }
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    pending: Option<ReadPrivacyQuery>,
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

    pub(super) fn open(&mut self, ctx: &Context, worker: &Session) {
        let Status::Linked(scope) = worker.status() else {
            return;
        };
        if self.pending() || self.is_open() {
            return;
        }
        let view = View {
            window: shell::view_session_id(ctx),
            epoch: worker.epoch,
            scope,
            armed: false,
            stage: Stage::Review,
        };
        if view.owns(ctx, worker) {
            self.epoch = Some(worker.epoch);
            self.view = Some(view);
            ctx.request_repaint();
        }
    }

    pub(super) fn poll(&mut self, ctx: &Context, worker: Option<&Session>) {
        let epoch = worker.map(|session| session.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.pending = None;
            self.close();
        }
        let Some(worker) = worker else {
            return;
        };
        if self
            .view
            .as_ref()
            .is_some_and(|view| !view.owns(ctx, worker))
        {
            self.close();
        }
        let Some(query) = self.pending else {
            return;
        };
        let result = match worker.read_privacy_results.try_recv() {
            Ok(reply) if reply.query == query => Some(reply.observed),
            Err(std::sync::mpsc::TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => {
                None
            }
            _ => Some(None),
        };
        if let Some(result) = result {
            self.pending = None;
            if let Some(view) = self.view.as_mut()
                && view.scope == query.scope
                && matches!(view.stage, Stage::Waiting)
            {
                view.stage = result.map_or(Stage::Unknown, Stage::Observed);
                view.armed = false;
            }
            ctx.request_repaint();
        } else if self.is_open() {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }

    pub(super) fn show(&mut self, ctx: &Context, worker: Option<&Session>) {
        let (Some(mut view), Some(worker)) = (self.view.take(), worker) else {
            return;
        };
        if !view.owns(ctx, worker) {
            return;
        }
        let updated = match &view.stage {
            Stage::Observed(observation) => observation.remaining(),
            _ => None,
        };
        if matches!(view.stage, Stage::Observed(_)) && updated.is_none() {
            view.stage = Stage::Expired;
        }
        let dialog = egui::Modal::new(Id::new(("own-whatsapp-read-privacy",view.window,view.epoch))).show(ctx,|ui|{
            ui.set_width(412.);
            ui.heading("WhatsApp read receipt privacy");
            let mut check = false;
            match view.stage {
                Stage::Review => {
                    ui.label("Check the setting for the WhatsApp account connected to this workspace.");
                    let button = ui.add_enabled(view.armed && !self.pending(),egui::Button::new("Check on WhatsApp"));
                    check = fresh_activation(ctx,&button);
                }
                Stage::Waiting => { ui.spinner(); ui.label("Checking the setting…"); }
                Stage::Observed(observation) => {
                    if let Some(remaining) = observation.remaining() {
                        ctx.request_repaint_after(Duration::from_nanos(remaining));
                        ui.strong(match observation.value {
                            ReadPrivacyValue::On => "Read receipts are on",
                            ReadPrivacyValue::Off => "Read receipts are off",
                        });
                        ui.weak("Last checked on WhatsApp just now. This temporary result does not refresh on its own.");
                    } else {
                        ui.label("This result expired. Return to the connection panel to check again.");
                    }
                }
                Stage::Unknown => { ui.label("Couldn’t verify the setting. Its current value is unknown."); }
                Stage::Expired => { ui.label("This result expired. Return to the connection panel to check again."); }
            }
            ui.weak("This check doesn’t change the setting, mark a chat as read, or send a read receipt.");
            (check,ui.button("Back to connection").clicked())
        });
        if dialog.should_close() || dialog.inner.1 || !view.owns(ctx, worker) {
            return;
        }
        if dialog.inner.0 && view.armed && matches!(view.stage, Stage::Review) && !self.pending() {
            view.armed = false;
            view.stage = if let Some(query) = worker.read_own_privacy(view.scope) {
                self.pending = Some(query);
                Stage::Waiting
            } else {
                Stage::Unknown
            };
            ctx.request_repaint();
        }
        if !view.armed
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
