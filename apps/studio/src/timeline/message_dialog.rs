//! Explicit local message mutations. Editing never borrows the composer
//! draft, and deletion requires a separate, non-default confirmation.
use crate::model::Model;
use crate::shell::Palette;
use eframe::egui::{
    self, Align, Color32, Context, Id, Key, Modifiers, Response, RichText, Stroke, Ui,
};

use super::caption;

#[derive(Clone)]
enum Kind {
    Edit { original: String, text: String },
    Delete,
}

#[derive(Clone)]
struct Dialog {
    chat: u64,
    message: u64,
    kind: Kind,
    first_frame: bool,
    error: bool,
}

fn state_id() -> Id {
    Id::new("studio-message-dialog")
}

pub(super) fn discard_view_session(ctx: &Context) {
    ctx.data_mut(|data| data.remove::<Option<Dialog>>(state_id()));
}

pub(super) fn is_open(ctx: &Context) -> bool {
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Option<Dialog>>(state_id())
            .is_some()
    })
}

pub(super) fn open(ui: &Ui, model: &Model, id: u64, delete: bool) {
    let Some(m) = model
        .selected()
        .messages
        .iter()
        .find(|m| m.id == id && m.mine)
    else {
        return;
    };
    let state = Dialog {
        chat: model.active,
        message: id,
        kind: if delete {
            Kind::Delete
        } else {
            Kind::Edit {
                original: m.text.clone(),
                text: m.text.clone(),
            }
        },
        first_frame: true,
        error: false,
    };
    let ctx = ui.ctx();
    ctx.memory_mut(|mem| mem.close_popup());
    egui::text_edit::TextEditState::default().store(ctx, state.edit_id());
    ctx.data_mut(|data| data.insert_temp(state_id(), Some(state)));
    ctx.request_repaint();
}

enum Decision {
    Cancel,
    Commit,
}

impl Dialog {
    fn edit_id(&self) -> Id {
        state_id().with((self.chat, self.message, "edit"))
    }
}

pub(super) fn show(ui: &mut Ui, model: &mut Model, p: &Palette) {
    let ctx = ui.ctx().clone();
    let Some(mut state) = ctx
        .data_mut(|data| data.remove_temp::<Option<Dialog>>(state_id()))
        .flatten()
    else {
        return;
    };
    if model.active != state.chat {
        // Programmatic chat changes cannot carry an in-flight mutation into
        // another chat, even if IDs happen to be reused by a future model.
        return;
    }

    let target = model
        .selected()
        .messages
        .iter()
        .find(|m| m.id == state.message && m.mine);
    let edit_id = state.edit_id();
    let first_frame = std::mem::take(&mut state.first_frame);
    let dangerous = matches!(state.kind, Kind::Delete);
    let warning = if model.dark {
        Color32::from_rgb(255, 164, 151)
    } else {
        Color32::from_rgb(170, 43, 45)
    };
    let title = if dangerous {
        "Delete message?"
    } else {
        "Edit message"
    };
    let dialog_frame = egui::Frame::popup(ui.style())
        .fill(p.surface)
        .corner_radius(18)
        .inner_margin(egui::Margin::same(20))
        .stroke(Stroke::new(1.0_f32, p.stroke));
    let modal = egui::Modal::new(state_id())
        .frame(dialog_frame)
        .backdrop_color(Color32::from_black_alpha(if model.dark { 150 } else { 80 }));

    // Consume cancellation before TextEdit or the underlying composer can
    // handle it. Opening inputs belong to the menu, not this modal.
    let cancel_key =
        !first_frame && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
    let save_key = !first_frame
        && !dangerous
        && ctx.input_mut(|input| {
            !input
                .events
                .iter()
                .any(|e| matches!(e, egui::Event::Ime(_)))
                && input.consume_key(Modifiers::COMMAND, Key::Enter)
        });

    let decision = modal.show(&ctx, |ui| {
        let width = (ctx.screen_rect().width() - 74.).clamp(210., 398.);
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 9.;
        ui.label(RichText::new(title).size(22.).strong().color(p.ink));
        let mut valid = false;
        let explanation = if let Some(target) = target {
            match &mut state.kind {
                Kind::Edit { original, text } => {
                    let stale = target.text != *original;
                    let editor = egui::ScrollArea::vertical()
                        .id_salt(edit_id.with("scroll"))
                        .auto_shrink([false; 2])
                        .min_scrolled_height(86.)
                        .max_height(110.)
                        .show(ui, |ui| {
                            ui.add(egui::TextEdit::multiline(text)
                                .id(edit_id)
                                .font(egui::FontId::proportional(15.))
                                .text_color(p.ink)
                                .desired_width(f32::INFINITY)
                                .desired_rows(4)
                                .margin(egui::Margin::same(10)))
                        }).inner;
                    if first_frame {
                        editor.request_focus();
                    }
                    if editor.changed() {
                        state.error = false;
                    }
                    let trimmed = text.trim();
                    valid = !stale && !trimmed.is_empty() && trimmed != original;
                    if stale {
                        "This message changed. Cancel and reopen to edit the latest version."
                    } else if state.error {
                        "Couldn’t save the change. Your text is still here."
                    } else if trimmed.is_empty() {
                        "Enter a message before saving."
                    } else {
                        "Ctrl+Enter to save · Esc to cancel"
                    }
                }
                Kind::Delete => {
                    valid = true;
                    let (row, _) = ui.allocate_exact_size(egui::vec2(width, 34.), egui::Sense::hover());
                    ui.painter().rect_filled(row, 9, p.hover);
                    caption(ui, row.min + egui::vec2(10., 8.), width - 20., &target.text, 14., p.ink);
                    if state.error {
                        "Couldn’t delete this message. Nothing was removed."
                    } else {
                        "Removes this message from your local Wasabi history. This can’t be undone."
                    }
                }
            }
        } else {
            "This message is no longer available in this chat."
        };
        ui.label(RichText::new(explanation).size(13.).color(
            if state.error || target.is_none() { warning } else { p.muted },
        ));
        ui.add_space(2.);

        let commit_label = if dangerous { "Delete message" } else { "Save changes" };
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            let commit = action_button(ui, commit_label, valid, Some((
                if dangerous {
                    if model.dark { Color32::from_rgb(132, 51, 47) } else { warning }
                } else {
                    p.accent
                },
                if dangerous { Color32::WHITE } else { p.on_accent },
            )));
            let cancel = action_button(ui, "Cancel", true, None);
            if first_frame && (dangerous || target.is_none()) {
                cancel.request_focus();
            }
            if cancel_key || cancel.clicked() {
                Some(Decision::Cancel)
            } else if valid && !first_frame && (save_key || commit.clicked()) {
                Some(Decision::Commit)
            } else {
                None
            }
        }).inner
    }).inner;

    let close = match decision {
        Some(Decision::Cancel) => true,
        Some(Decision::Commit) => {
            let result = match &state.kind {
                Kind::Edit { text, .. } => {
                    let saved = model.edit_message(state.message, text);
                    if saved {
                        model.jump_to = Some(state.message);
                    }
                    saved
                }
                Kind::Delete => model.delete_message(state.message),
            };
            state.error = !result;
            if !result {
                ctx.request_repaint();
            }
            result
        }
        None => false,
    };
    if close {
        // A keyboard-activated dialog button must not also submit the
        // untouched composer draft in the frame its focus is restored.
        ctx.input_mut(|input| {
            input.consume_key(Modifiers::NONE, Key::Enter);
        });
        crate::composer::focus(ui, state.chat);
        ctx.request_repaint();
    } else {
        ctx.data_mut(|data| data.insert_temp(state_id(), Some(state)));
    }
}

fn action_button(
    ui: &mut Ui,
    label: &str,
    enabled: bool,
    primary: Option<(Color32, Color32)>,
) -> Response {
    let mut text = RichText::new(label).size(14.);
    if let Some((_, foreground)) = primary {
        text = text.color(foreground).strong();
    }
    let mut button = egui::Button::new(text)
        .min_size(egui::vec2(if primary.is_some() { 122. } else { 70. }, 36.))
        .corner_radius(9);
    if let Some((background, _)) = primary {
        button = button.fill(background);
    }
    ui.add_enabled(enabled, button)
}

#[cfg(test)]
#[path = "message_dialog_tests.rs"]
mod tests;
