//! Foreground-only closed-fixture preflight. An empty workspace is a local
//! ownership guard, not an account, credentials directory or sandbox.
use std::time::{Duration, Instant};

use eframe::egui::{self, Context, Id, Ui};

use crate::{
    link_consent::{AttemptGeneration, Challenge, Controller, Origin, Rejection, Status},
    link_workspace::{OwnedLinkWorkspace, ProfileCapability},
};

use super::FixtureControl;

pub(super) const ACTION: &str = "Check device-link readiness";
const BOUNDARY: &str = "Closed fixture only; no device will be linked";
const UNAVAILABLE: &str = "Readiness check unavailable with this fixture host.";
const FAILED: &str = "The readiness check could not be verified. No device was linked.";
const DENIED: &str = "Fixture is offline and signed out. No device was linked.";
const EXPIRED: &str = "That check expired before it could be verified.";
const MODAL: &str = "wasabi-closed-readiness-review";

#[derive(Default)]
pub(super) struct Panel {
    review: Option<Review>,
    notice: Option<&'static str>,
    trigger: Option<Id>,
    initial_focus: bool,
    return_focus: bool,
}

struct Review {
    authority: OwnedLinkWorkspace,
    capability: ProfileCapability,
    controller: Controller,
    challenge: Challenge,
}
impl Review {
    fn new(now: Instant) -> Result<Self, Rejection> {
        let authority = OwnedLinkWorkspace::create().map_err(|_| Rejection::Ownership)?;
        let capability = authority.capability();
        let mut controller = Controller::closed_review(&authority)?;
        let challenge = controller.begin(Origin::Foreground, &authority, Some(&capability), now)?;
        Ok(Self {
            authority,
            capability,
            controller,
            challenge,
        })
    }

    fn finish(mut self) {
        self.controller.close();
        // The authority will only remove its own currently named empty guard.
        let _ = self.authority.close();
    }
}

#[derive(Clone, Copy)]
enum Decision {
    None,
    Cancel,
    Confirm,
}

impl Panel {
    pub(super) fn action(&mut self, ui: &mut Ui, supported: bool, busy: bool, closing: bool) {
        if !supported {
            ui.label(UNAVAILABLE);
        } else {
            let control = ui.add_enabled(
                !closing
                    && !busy
                    && self.review.is_none()
                    && !ui.ctx().memory(|memory| {
                        memory
                            .top_modal_layer()
                            .is_some_and(|layer| layer.id != Id::new(MODAL))
                    }),
                egui::Button::new(ACTION),
            );
            self.trigger = Some(control.id);
            if self.return_focus
                && control.enabled()
                && ui.ctx().memory(|memory| memory.top_modal_layer().is_none())
            {
                control.request_focus();
                self.return_focus = false;
            }
            if control.clicked() {
                self.notice = None;
                match Review::new(Instant::now()) {
                    Ok(review) => {
                        self.review = Some(review);
                        self.initial_focus = true;
                        ui.ctx().request_repaint();
                    }
                    Err(_) => self.notice = Some(FAILED),
                }
            }
        }
        if let Some(notice) = self.notice {
            ui.label(notice);
        }
    }

    #[cfg(test)]
    pub(super) fn trigger_id(&self) -> Option<Id> {
        self.trigger
    }

    pub(super) fn close(&mut self) {
        if let Some(review) = self.review.take() {
            review.finish();
        }
        self.initial_focus = false;
        self.return_focus = false;
    }

    pub(super) fn lost_host(&mut self) {
        if self.review.is_some() {
            self.notice = Some(FAILED);
        }
        self.close();
    }

    pub(super) fn report(&mut self, ctx: &Context, generation: AttemptGeneration, now: Instant) {
        let Some(review) = &mut self.review else {
            return;
        };
        if review.controller.status() != Status::StartupRequested {
            // A retired request cannot dismiss a newly opened review.
            return;
        }
        let notice = if review
            .controller
            .accept_refusal(&review.challenge, generation, now)
            .is_ok()
        {
            DENIED
        } else {
            FAILED
        };
        self.dismiss(ctx, Some(notice));
    }

    fn dismiss(&mut self, ctx: &Context, notice: Option<&'static str>) {
        self.close();
        self.notice = notice;
        // The previous modal layer still owns focus in this pass. Restore
        // only after the active trigger participates in an unblocked pass.
        self.return_focus = true;
        ctx.request_repaint();
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        host: Option<&mut (dyn FixtureControl + 'static)>,
    ) -> bool {
        let Some(review) = &mut self.review else {
            return false;
        };
        let actionable = review.controller.status() == Status::AwaitingConfirmation;
        if review.controller.expire(Instant::now()) {
            self.dismiss(ctx, Some(EXPIRED));
            return true;
        }
        let first = std::mem::take(&mut self.initial_focus);
        let modal = egui::Modal::new(Id::new(MODAL)).show(ctx, |ui| {
            ui.set_max_width(400.0);
            ui.set_min_width(320.0);
            ui.heading("Device-link readiness");
            ui.label(BOUNDARY);
            if actionable {
                ui.label(
                    "Confirm to ask the verified fixture host whether a socket or login is active.",
                );
            } else {
                ui.label("Waiting for the closed fixture’s response…");
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel");
                if first {
                    cancel.request_focus();
                }
                if cancel.clicked() {
                    Decision::Cancel
                } else if actionable && ui.button("Confirm").clicked() {
                    Decision::Confirm
                } else {
                    Decision::None
                }
            })
            .inner
        });

        let decision = if modal.should_close() {
            Decision::Cancel
        } else {
            modal.inner
        };
        match decision {
            Decision::None => ctx.request_repaint_after(Duration::from_millis(100)),
            Decision::Cancel => {
                let _ =
                    review
                        .controller
                        .cancel(Origin::Foreground, &review.challenge, Instant::now());
                // If already submitted, Supervisor still drains the exact
                // response; this UI no longer accepts or displays the result.
                self.dismiss(ctx, None);
            }
            Decision::Confirm => {
                let accepted = host.is_some_and(|host| {
                    review
                        .controller
                        .confirm(
                            Origin::Foreground,
                            &review.authority,
                            Some(&review.capability),
                            &review.challenge,
                            Instant::now,
                            host,
                        )
                        .is_ok()
                });
                if accepted {
                    ctx.request_repaint();
                } else {
                    self.dismiss(ctx, Some(FAILED));
                }
            }
        }
        true
    }
}
