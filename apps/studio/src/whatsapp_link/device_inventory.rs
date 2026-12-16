//! Explicitly requested, transient own-account snapshot. Opening the page
//! does not query WhatsApp; neither the result nor an identity is saved here.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{DeviceInventoryQuery, DeviceSnapshot, Scope},
};
use crate::{durable_text::DurableText, shell};

#[derive(Clone, Copy)]
struct Owner {
    account: Scope,
    window: u64,
    workspace: u128,
    epoch: u64,
}

impl Owner {
    fn current(self, ctx: &Context, store: &DurableText, session: &Session) -> bool {
        store.is_workspace()
            && store.reading_scope_nonce() == self.workspace
            && shell::view_session_id(ctx) == self.window
            && session.epoch == self.epoch
            && session.live.load(Ordering::Acquire)
            && matches!(session.status(), Status::Linked(account) if account == self.account)
            && !ctx
                .input(|input| input.viewport().close_requested() || input.key_pressed(Key::Escape))
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Review,
    Checking,
    Observed(DeviceSnapshot),
    Unavailable,
    Expired,
}

struct View {
    owner: Owner,
    stage: Stage,
    armed: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    pending: Option<(u64, DeviceInventoryQuery)>,
    view: Option<View>,
}

impl Panel {
    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn close(&mut self) {
        // Keep an accepted read's retirement slot until its exact response
        // drains; a new panel can't inherit that response or start a second.
        self.view = None;
    }

    pub(super) fn open(&mut self, ctx: &Context, store: &DurableText, session: &Session) {
        let Status::Linked(account) = session.status() else {
            return;
        };
        let owner = Owner {
            account,
            window: shell::view_session_id(ctx),
            workspace: store.reading_scope_nonce(),
            epoch: session.epoch,
        };
        if !self.pending() && owner.current(ctx, store, session) {
            self.view = Some(View {
                owner,
                stage: Stage::Review,
                armed: false,
            });
            ctx.request_repaint();
        }
    }

    pub(super) fn poll(&mut self, ctx: &Context, store: &DurableText, session: Option<&Session>) {
        if self
            .pending
            .is_some_and(|(epoch, _)| session.is_none_or(|session| session.epoch != epoch))
        {
            self.pending = None;
        }
        if self.view.as_ref().is_some_and(|view| {
            session.is_none_or(|session| !view.owner.current(ctx, store, session))
        }) {
            self.close();
            ctx.request_repaint();
        }
        let (Some(session), Some((epoch, query))) = (session, self.pending) else {
            return;
        };
        let snapshot = match session.device_inventory_results.try_recv() {
            Ok(reply) if reply.query == query => reply.snapshot,
            Err(std::sync::mpsc::TryRecvError::Empty) if session.live.load(Ordering::Acquire) => {
                ctx.request_repaint_after(Duration::from_millis(75));
                return;
            }
            _ => None,
        };
        self.pending = None;
        if let Some(view) = &mut self.view
            && view.owner.epoch == epoch
            && view.owner.account == query.scope
            && matches!(view.stage, Stage::Checking)
        {
            view.stage = match snapshot {
                Some(snapshot) if snapshot.remaining().is_some() => Stage::Observed(snapshot),
                Some(_) => Stage::Expired,
                None => Stage::Unavailable,
            };
            view.armed = false;
        }
        ctx.request_repaint();
    }

    pub(super) fn show(&mut self, ctx: &Context, store: &DurableText, session: Option<&Session>) {
        let Some(mut view) = self.view.take() else {
            return;
        };
        let Some(session) = session.filter(|session| view.owner.current(ctx, store, session))
        else {
            ctx.request_repaint();
            return;
        };
        if !view.armed
            && ctx.input(|input| {
                input.raw.events.is_empty()
                    && !input.pointer.any_down()
                    && !input.key_down(Key::Enter)
                    && !input.key_down(Key::Space)
            })
        {
            view.armed = true;
            ctx.request_repaint();
        }
        if matches!(view.stage, Stage::Observed(snapshot) if snapshot.remaining().is_none()) {
            view.stage = Stage::Expired;
        }
        let dialog = egui::Modal::new(Id::new(("own-linked-devices", view.owner.window))).show(
            ctx,
            |ui| {
                ui.set_width(420.0);
                ui.heading("Linked devices");
                match view.stage {
                    Stage::Review => {
                        ui.label("Check which device entries WhatsApp reports for this connected account.");
                        ui.weak("Only this connection, the primary entry, and the number of other linked devices are shown. Nothing is changed or saved.");
                    }
                    Stage::Checking => {
                        ui.spinner();
                        ui.label("Checking linked devices…");
                    }
                    Stage::Observed(snapshot) => {
                        if let Some(left) = snapshot.remaining() {
                            ui.weak("Reported by WhatsApp at the last check. Not a live list.");
                            ui.label("This Wasabi connection");
                            ui.label("Primary device entry");
                            ui.label(format!("Other linked devices reported: {}", snapshot.other_companions));
                            ctx.request_repaint_after(left);
                        } else {
                            ui.label("This snapshot expired.");
                            ctx.request_repaint();
                        }
                    }
                    Stage::Unavailable => {
                        ui.label("Couldn’t verify a complete list for this connection. No count is shown.");
                    }
                    Stage::Expired => {
                        ui.label("This snapshot expired. Check again to see a new result.");
                    }
                }
                ui.weak("Use WhatsApp → Linked Devices on your phone for device names, activity and management.");
                ui.horizontal(|ui| {
                    let back = ui.button("Back to connection").clicked();
                    let check = ui.add_enabled(
                        view.armed && !self.pending() && !matches!(view.stage, Stage::Checking),
                        egui::Button::new("Check on WhatsApp"),
                    );
                    (back, fresh_activation(ctx, &check))
                }).inner
            },
        );
        if dialog.should_close() || dialog.inner.0 {
            ctx.request_repaint();
            return;
        }
        if dialog.inner.1 && view.owner.current(ctx, store, session) {
            view.stage = if let Some(query) = session.read_device_inventory(view.owner.account) {
                self.pending = Some((session.epoch, query));
                Stage::Checking
            } else {
                Stage::Unavailable
            };
            view.armed = false;
            ctx.request_repaint();
        }
        self.view = Some(view);
    }
}
