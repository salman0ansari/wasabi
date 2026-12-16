//! In-memory review before one standard own-number pairing request.
use eframe::egui::{self, Context, Id, Key};

use super::{
    star_action::fresh_activation,
    wire::{OwnPhone, phone_digits},
};
use crate::shell;

enum Phase {
    Number(String),
    Confirm(OwnPhone),
}

struct View {
    window: u64,
    phase: Phase,
}

#[derive(Default)]
pub(super) struct Review {
    view: Option<View>,
    editor: Option<(Context, Id)>,
}

#[derive(Clone, Copy)]
enum Action {
    None,
    Continue,
    Request,
    Back,
}

impl Review {
    pub(super) fn open(&mut self, ctx: &Context) {
        self.close();
        let window = shell::view_session_id(ctx);
        self.editor = Some((ctx.clone(), Id::new(("whatsapp-own-link-number", window))));
        self.view = Some(View {
            window,
            phase: Phase::Number(String::new()),
        });
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    fn clear_editor(&mut self) {
        if let Some((ctx, id)) = self.editor.take() {
            egui::text_edit::TextEditState::default().store(&ctx, id);
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
    }

    pub(super) fn close(&mut self) {
        self.view = None;
        self.clear_editor();
    }

    pub(super) fn show(&mut self, ctx: &Context, armed: &mut bool) -> Option<OwnPhone> {
        let mut view = self.view.take()?;
        if view.window != shell::view_session_id(ctx)
            || ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
        {
            self.clear_editor();
            *armed = false;
            ctx.request_repaint();
            return None;
        }
        let dialog = egui::Modal::new(Id::new(("whatsapp-review-own-number", view.window)))
            .show(ctx, |ui| {
                ui.set_width(420.0);
                ui.heading("Link with your phone number");
                let mut action = match &mut view.phase {
                    Phase::Number(number) => {
                        ui.label("Enter the number of your own WhatsApp account, beginning with + and the country code. Use digits only after +.");
                        if let Some((_, editor)) = &self.editor {
                            // Keep enough room to reject, not silently shorten, an overlong number.
                            ui.add(egui::TextEdit::singleline(number)
                                .id(*editor)
                                .char_limit(32)
                                .desired_width(396.0)
                                .hint_text("+ country code and number"));
                        }
                        ui.weak("Nothing is sent until you confirm the number on the next screen.");
                        let button = ui.add_enabled(
                            *armed && phone_digits(number).is_some(),
                            egui::Button::new("Review number"),
                        );
                        if fresh_activation(ctx, &button) { Action::Continue } else { Action::None }
                    }
                    Phase::Confirm(number) => {
                        ui.label("Request one pairing code for your own account:");
                        ui.add(egui::Label::new(egui::RichText::new(number.international()).strong()).selectable(false));
                        ui.label("Enter the code only in Linked Devices in WhatsApp on your own phone. Don’t share it with anyone.");
                        ui.weak("This starts a connection but doesn’t send a chat message.");
                        let button = ui.add_enabled(*armed, egui::Button::new("Request pairing code"));
                        if fresh_activation(ctx, &button) { Action::Request } else { Action::None }
                    }
                };
                if ui.button("Back to connection choices").clicked() {
                    action = Action::Back;
                }
                action
            });
        if dialog.should_close() || matches!(dialog.inner, Action::Back) {
            self.clear_editor();
            *armed = false;
            ctx.request_repaint();
            return None;
        }
        match (dialog.inner, view.phase) {
            (Action::Continue, Phase::Number(number)) => {
                self.clear_editor();
                *armed = false;
                view.phase = Phase::Confirm(OwnPhone::parse(number)?);
                self.view = Some(view);
                ctx.request_repaint();
                None
            }
            (Action::Request, Phase::Confirm(number)) => Some(number),
            (_, phase) => {
                view.phase = phase;
                self.view = Some(view);
                None
            }
        }
    }
}
