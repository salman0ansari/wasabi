//! Explicit own-account privacy reads. Visibility has no edit affordance;
//! only the separately reviewed read-receipt setting can be changed.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};

use crate::shell;

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{
        LastSeenAudience, OnlineAudience, ReadPrivacyAccess, ReadPrivacyChange,
        ReadPrivacyChangeOutcome, ReadPrivacyKind, ReadPrivacyObservation, ReadPrivacyQuery,
        ReadPrivacyResult, ReadPrivacyValue, Scope, VisibilityObservation,
    },
};

#[derive(Clone, Copy)]
struct Snapshot {
    actual: ReadPrivacyObservation,
    query: Option<ReadPrivacyQuery>,
    access: ReadPrivacyAccess,
}

#[derive(Clone, Copy)]
enum Stage {
    Review,
    WaitingRead,
    Observed(Snapshot),
    Visibility(VisibilityObservation),
    ReviewChange(Snapshot),
    WaitingChange,
    UnknownRead,
    UnknownChange,
    NotStarted,
    Stale,
    Expired,
}

struct View {
    window: u64,
    epoch: u64,
    scope: Scope,
    kind: ReadPrivacyKind,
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

#[derive(Clone, Copy)]
enum Pending {
    Read(ReadPrivacyQuery),
    Change(ReadPrivacyChange),
}

impl Pending {
    fn scope(self) -> Scope {
        match self {
            Self::Read(query) => query.scope,
            Self::Change(change) => change.scope,
        }
    }

    fn matches_stage(self, kind: ReadPrivacyKind, stage: Stage) -> bool {
        match (self, stage) {
            (Self::Read(query), Stage::WaitingRead) => query.kind == kind,
            (Self::Change(_), Stage::WaitingChange) => kind == ReadPrivacyKind::Receipts,
            _ => false,
        }
    }

    fn poll(self, worker: &Session) -> Option<Stage> {
        use std::sync::mpsc::TryRecvError;
        match self {
            Self::Read(query) => match worker.read_privacy_results.try_recv() {
                Ok(reply) if reply.query == query => Some(match reply.result {
                    ReadPrivacyResult::Receipts {
                        observed: actual,
                        access,
                    } => Stage::Observed(Snapshot {
                        actual,
                        query: Some(query),
                        access,
                    }),
                    ReadPrivacyResult::Visibility(snapshot) => Stage::Visibility(snapshot),
                    ReadPrivacyResult::Unavailable => Stage::UnknownRead,
                }),
                Err(TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => None,
                _ => Some(Stage::UnknownRead),
            },
            Self::Change(command) => match worker.change_read_privacy_results.try_recv() {
                Ok(reply) if reply.command == command => Some(match reply.outcome {
                    ReadPrivacyChangeOutcome::Observed(actual) => Stage::Observed(Snapshot {
                        actual,
                        query: None,
                        access: ReadPrivacyAccess::Unavailable,
                    }),
                    ReadPrivacyChangeOutcome::Stale => Stage::Stale,
                    ReadPrivacyChangeOutcome::NotStarted => Stage::NotStarted,
                    ReadPrivacyChangeOutcome::Unknown => Stage::UnknownChange,
                }),
                Err(TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => None,
                _ => Some(Stage::UnknownChange),
            },
        }
    }
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    pending: Option<Pending>,
    view: Option<View>,
}

#[derive(Clone, Copy, Default)]
enum Action {
    #[default]
    None,
    Read,
    ReviewChange,
    ReturnToObservation,
    ConfirmChange,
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

    pub(super) fn open(&mut self, ctx: &Context, worker: &Session, kind: ReadPrivacyKind) {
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
            kind,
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
        let Some(pending) = self.pending else {
            return;
        };
        if let Some(result) = pending.poll(worker) {
            self.pending = None;
            if let Some(view) = self.view.as_mut()
                && view.scope == pending.scope()
                && pending.matches_stage(view.kind, view.stage)
            {
                view.stage = result;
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
        if matches!(view.stage, Stage::Observed(snapshot) | Stage::ReviewChange(snapshot)
            if snapshot.actual.remaining().is_none())
            || matches!(view.stage, Stage::Visibility(snapshot) if snapshot.remaining().is_none())
        {
            view.stage = Stage::Expired;
        }
        let dialog = egui::Modal::new(Id::new(("own-whatsapp-read-privacy", view.window, view.epoch))).show(ctx, |ui| {
            ui.set_width(412.);
            ui.heading(match view.kind {
                ReadPrivacyKind::Receipts => "WhatsApp read receipt privacy",
                ReadPrivacyKind::LastSeenOnline => "WhatsApp last seen and online privacy",
            });
            let mut action = Action::None;
            let ready = view.armed && !self.pending();
            match view.stage {
                Stage::Review => {
                    match view.kind {
                        ReadPrivacyKind::Receipts => {
                            ui.label("Check the setting for the WhatsApp account connected to this workspace.");
                            ui.weak("Checking does not change your setting, mark a chat read, or send a receipt.");
                        }
                        ReadPrivacyKind::LastSeenOnline => {
                            ui.label("Check who can see last seen and online for your connected WhatsApp account.");
                            ui.weak("Nothing is changed or saved. This does not check anyone’s activity.");
                        }
                    }
                    if fresh_activation(ctx, &ui.add_enabled(ready, egui::Button::new("Check on WhatsApp"))) {
                        action = Action::Read;
                    }
                }
                Stage::WaitingRead | Stage::WaitingChange => {
                    ui.spinner();
                    ui.label(if matches!(view.stage, Stage::WaitingRead) {
                        "Checking the setting…"
                    } else {
                        "Checking the setting with WhatsApp…"
                    });
                }
                Stage::Observed(snapshot) => {
                    if let Some(remaining) = snapshot.actual.remaining() {
                        ctx.request_repaint_after(Duration::from_nanos(remaining));
                        ui.strong(match snapshot.actual.value {
                            ReadPrivacyValue::On => "Read receipts are on",
                            ReadPrivacyValue::Off => "Read receipts are off",
                        });
                        ui.weak("Last checked on WhatsApp. This result does not refresh on its own.");
                        if snapshot.query.is_some() {
                            match snapshot.access {
                                ReadPrivacyAccess::Available => {
                                    let label = match snapshot.actual.value {
                                        ReadPrivacyValue::On => "Review turning off read receipts…",
                                        ReadPrivacyValue::Off => "Review turning on read receipts…",
                                    };
                                    if fresh_activation(ctx, &ui.add_enabled(ready, egui::Button::new(label))) {
                                        action = Action::ReviewChange;
                                    }
                                }
                                ReadPrivacyAccess::Pending => {
                                    ui.weak("A previous change is unconfirmed. Wasabi won’t repeat it. You can manage this setting in WhatsApp on your phone.");
                                }
                                ReadPrivacyAccess::Unavailable => {
                                    ui.weak("Changing this setting is unavailable for this connection.");
                                }
                            }
                        }
                    }
                }
                Stage::Visibility(snapshot) => {
                    if let Some(remaining) = snapshot.remaining() {
                        ctx.request_repaint_after(Duration::from_nanos(remaining));
                        ui.label(format!("Who can see your last seen: {}", match snapshot.last_seen {
                            LastSeenAudience::Everyone => "Everyone",
                            LastSeenAudience::Contacts => "My contacts",
                            LastSeenAudience::ContactsWithExceptions => "My contacts except…",
                            LastSeenAudience::Nobody => "Nobody",
                        }));
                        ui.label(format!("Who can see when you’re online: {}", match snapshot.online {
                            OnlineAudience::Everyone => "Everyone",
                            OnlineAudience::SameAsLastSeen => "Same as last seen",
                        }));
                        ui.weak("Reported by WhatsApp at this check. Exception lists aren’t shown, and the result doesn’t refresh by itself.");
                    }
                }
                Stage::ReviewChange(snapshot) => {
                    if let Some(remaining) = snapshot.actual.remaining() {
                        ctx.request_repaint_after(Duration::from_nanos(remaining));
                        let (title, confirm) = match snapshot.actual.value {
                            ReadPrivacyValue::On => ("Turn off read receipts on WhatsApp?", "Confirm turning off"),
                            ReadPrivacyValue::Off => ("Turn on read receipts on WhatsApp?", "Confirm turning on"),
                        };
                        ui.strong(title);
                        ui.label("This changes the read receipt privacy setting for the connected account. It doesn’t mark chats read or send a read receipt.");
                        ui.weak("Wasabi checks the current setting again before requesting the change, then reads it back.");
                        if fresh_activation(ctx, &ui.add_enabled(ready, egui::Button::new(confirm))) {
                            action = Action::ConfirmChange;
                        }
                        if ui.button("Keep current setting").clicked() {
                            action = Action::ReturnToObservation;
                        }
                    }
                }
                Stage::UnknownRead => {
                    ui.label(match view.kind {
                        ReadPrivacyKind::Receipts => "Couldn’t verify the setting. Its current value is unknown.",
                        ReadPrivacyKind::LastSeenOnline => "Couldn’t verify both visibility settings. No values are shown.",
                    });
                }
                Stage::UnknownChange => { ui.label("Couldn’t confirm the result. Wasabi won’t repeat the change. You can check the setting again without changing it."); }
                Stage::NotStarted => { ui.label("No change was requested. Check the current setting again before reviewing another change."); }
                Stage::Stale => { ui.label("The reviewed result changed or expired. No change was requested."); }
                Stage::Expired => { ui.label("This result expired. Return to the connection panel to check again."); }
            }
            (action, ui.button("Back to connection").clicked())
        });
        if dialog.should_close() || dialog.inner.1 || !view.owns(ctx, worker) {
            return;
        }
        let next = match (dialog.inner.0, view.stage) {
            (Action::Read, Stage::Review) if view.armed && !self.pending() => {
                if let Some(query) = worker.read_own_privacy(view.scope, view.kind) {
                    self.pending = Some(Pending::Read(query));
                    Stage::WaitingRead
                } else {
                    Stage::UnknownRead
                }
            }
            (Action::ReviewChange, Stage::Observed(snapshot))
                if view.armed
                    && view.kind == ReadPrivacyKind::Receipts
                    && snapshot.query.is_some()
                    && snapshot.access == ReadPrivacyAccess::Available =>
            {
                Stage::ReviewChange(snapshot)
            }
            (Action::ReturnToObservation, Stage::ReviewChange(snapshot)) => {
                Stage::Observed(snapshot)
            }
            (Action::ConfirmChange, Stage::ReviewChange(snapshot))
                if view.armed
                    && view.kind == ReadPrivacyKind::Receipts
                    && !self.pending()
                    && snapshot.access == ReadPrivacyAccess::Available =>
            {
                if let Some(query) = snapshot.query
                    && query.scope == view.scope
                    && snapshot.actual.remaining().is_some()
                    && let Some(command) =
                        worker.change_own_read_privacy(query, snapshot.actual.value.opposite())
                {
                    self.pending = Some(Pending::Change(command));
                    Stage::WaitingChange
                } else {
                    Stage::NotStarted
                }
            }
            (_, stage) => stage,
        };
        if !matches!(dialog.inner.0, Action::None) {
            view.armed = false;
            ctx.request_repaint();
        }
        view.stage = next;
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
