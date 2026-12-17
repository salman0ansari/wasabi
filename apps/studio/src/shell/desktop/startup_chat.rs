//! Explicit local startup-selection review and worker-confirmed outcome.
use std::time::Duration;

use eframe::egui::{Button, Ui};
use wasabi_backend::application::{Error, Ticket};

use crate::durable_text::DurableText;

#[derive(Default)]
pub(in crate::shell) enum StartupChat {
    #[default]
    Hidden,
    Ready,
    Review,
    Pending(Ticket<()>),
    Outcome(&'static str),
}

impl StartupChat {
    pub(in crate::shell) fn enable(&mut self) {
        *self = Self::Ready;
    }

    pub(super) fn appearance_menu(&mut self, ui: &mut Ui) {
        if matches!(self, Self::Hidden) {
            return;
        }
        ui.separator();
        let enabled = matches!(self, Self::Ready | Self::Outcome(_));
        if ui
            .add_enabled(enabled, Button::new("Forget saved startup chat…"))
            .clicked()
        {
            *self = Self::Review;
            ui.ctx().request_repaint();
        }
    }

    pub(in crate::shell) fn notice(
        &mut self,
        ui: &mut Ui,
        durable: &mut DurableText,
        can_confirm: bool,
    ) {
        match self {
            Self::Hidden | Self::Ready => {}
            Self::Review => {
                ui.label(
                    "Forget which WhatsApp chat this workspace remembers at startup? This leaves the current chat, history and drafts unchanged.",
                );
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(can_confirm, Button::new("Forget startup chat"))
                        .clicked()
                    {
                        *self = match durable.forget_whatsapp_startup_chat() {
                            Ok(ticket) => Self::Pending(ticket),
                            Err(Error::QueueFull) => Self::Outcome(
                                "Startup chat was not cleared: the local queue is busy.",
                            ),
                            Err(_) => Self::Outcome(
                                "Could not request a clear of the saved startup chat.",
                            ),
                        };
                        ui.ctx().request_repaint();
                    } else if ui.button("Cancel").clicked() {
                        *self = Self::Ready;
                        ui.ctx().request_repaint();
                    }
                });
            }
            Self::Pending(ticket) => {
                if let Some(result) = ticket.poll() {
                    *self = Self::Outcome(if result.is_ok() {
                        "Forgot the saved startup chat. Opening a WhatsApp chat can remember it again."
                    } else {
                        "Could not confirm that the saved startup chat was forgotten."
                    });
                    ui.ctx().request_repaint();
                } else {
                    ui.label("Forgetting the saved startup chat…");
                    ui.ctx().request_repaint_after(Duration::from_millis(24));
                }
            }
            Self::Outcome(message) => {
                let message = *message;
                ui.horizontal_wrapped(|ui| {
                    ui.label(message);
                    if ui.button("Dismiss").clicked() {
                        *self = Self::Ready;
                        ui.ctx().request_repaint();
                    }
                });
            }
        }
    }
}
