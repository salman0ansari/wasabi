//! The draft is chat-owned. Only caret, undo and transient picker state live in egui.
mod emoji;

#[cfg(target_os = "linux")]
pub(crate) use emoji::LinkedEmoji;

use crate::{model::Model, shell::palette};
use eframe::egui::{
    self, FontId, Id, Key, KeyboardShortcut, Modifiers, Rect, Response, ScrollArea, Sense, Stroke,
    StrokeKind, TextEdit, Ui, UiBuilder, vec2,
};

const QUOTE_HEIGHT: f32 = 48.0;
const LINE: f32 = 19.0;

pub fn height(model: &Model) -> f32 {
    let chat = model.selected();
    // Grow to four lines, then let the editor scroll. Count explicit trailing
    // newlines too, so Shift+Enter always creates a visible editing row.
    let rows = chat
        .draft
        .split('\n')
        .take(4)
        .map(|line| line.chars().take(180).count().div_ceil(45).max(1))
        .sum::<usize>()
        .min(4);
    let quote = if chat.reply_to.is_some() {
        QUOTE_HEIGHT
    } else {
        0.0
    };
    82.0 + (rows - 1) as f32 * LINE + quote
}

fn editor_id(chat: u64) -> Id {
    Id::new(("draft", chat))
}

pub(crate) fn owns_keyboard(ctx: &egui::Context, chat: u64) -> bool {
    let id = editor_id(chat);
    ctx.memory(|memory| {
        memory.has_focus(id) || (memory.focused().is_none() && memory.had_focus_last_frame(id))
    })
}

pub fn focus(ui: &mut Ui, chat: u64) {
    ui.memory_mut(|mem| mem.request_focus(editor_id(chat)));
}

pub fn reset_editor(ctx: &egui::Context, chat: u64) {
    egui::text_edit::TextEditState::default().store(ctx, editor_id(chat));
}

pub fn show(ui: &mut Ui, model: &mut Model) {
    if intent(ui, model, false, false, false) && model.send() {
        reset_editor(ui.ctx(), model.active);
        focus(ui, model.active);
    }
}

pub fn durable(ui: &mut Ui, model: &mut Model, locked: bool, offline: bool) -> bool {
    intent(ui, model, true, locked, offline)
}

fn intent(ui: &mut Ui, model: &mut Model, durable: bool, locked: bool, offline: bool) -> bool {
    let p = palette(model.dark);
    let id = editor_id(model.active);
    let (area, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), height(model)), Sense::hover());
    let mut body = Rect::from_min_max(area.min + vec2(24.0, 8.0), area.max - vec2(24.0, 18.0));
    let focused = ui.memory(|mem| mem.has_focus(id));
    let border = if focused { p.accent } else { p.stroke };
    ui.painter().rect(
        body,
        16,
        p.surface,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );

    if model.selected().reply_to.is_some() {
        let cancel = ui
            .add_enabled_ui(!locked, |ui| quote(ui, body, model))
            .inner;
        body.min.y += QUOTE_HEIGHT;
        if cancel {
            model.cancel_reply();
            focus(ui, model.active);
        }
    }

    let mut emoji_button = ui
        .add_enabled_ui(!locked, |ui| smile(ui, body, model.dark))
        .inner;
    // Anchor the popup above the entire composer, including a quoted reply.
    // Only its visual anchor moves; the button's interact_rect stays put.
    emoji_button.rect.min = area.min + vec2(24.0, 0.0);
    let picker_was_open = emoji::is_open(ui);
    let compose = Rect::from_min_max(body.min + vec2(51.0, 17.0), body.max - vec2(57.0, 16.0));
    let mut editor = ui.new_child(UiBuilder::new().max_rect(compose));
    editor.shrink_clip_rect(compose);
    let response = ScrollArea::vertical()
        .id_salt(id.with("scroll"))
        .auto_shrink([false; 2])
        .show(&mut editor, |ui| {
            ui.add(
                TextEdit::multiline(&mut model.selected_mut().draft)
                    .id(id)
                    .interactive(!locked)
                    .desired_width(f32::INFINITY)
                    .desired_rows(1)
                    .frame(false)
                    .margin(egui::Margin::ZERO)
                    .font(FontId::proportional(15.0))
                    .text_color(p.ink)
                    .hint_text(egui::RichText::new("Write a message").color(p.muted))
                    .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter)),
            )
        })
        .inner;

    let ready = !locked && !offline && !model.selected().draft.trim().is_empty();
    let clicked = send_button(ui, body, ready, model.dark, durable);
    // A picker Enter, a key repeating after insertion or an Enter in the
    // inbox must not submit the draft. Shift+Enter belongs to TextEdit.
    let submit = ready
        && !picker_was_open
        && response.has_focus()
        && !response.gained_focus()
        && plain_enter(ui);
    if !locked
        && !clicked
        && !submit
        && !picker_was_open
        && model.selected().reply_to.is_some()
        && ui.memory(|mem| mem.had_focus_last_frame(id))
        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
    {
        model.cancel_reply();
        focus(ui, model.active);
    }
    if !locked {
        emoji::show(ui, model, &emoji_button);
    }
    clicked || submit
}

fn plain_enter(ui: &Ui) -> bool {
    ui.input(|i| {
        !i.events
            .iter()
            .any(|event| matches!(event, egui::Event::Ime(_)))
            && i.events.iter().any(|event| {
                matches!(event,
                egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. }
                    if modifiers.is_none())
            })
    })
}

fn quote(ui: &mut Ui, body: Rect, model: &Model) -> bool {
    let p = palette(model.dark);
    let chat = model.selected();
    let target = chat.messages.iter().find(|m| Some(m.id) == chat.reply_to);
    let author = target.map_or("Reply", |m| if m.mine { "You" } else { &m.author });
    let text = target.map_or("Quoted message not in this view", |m| {
        m.text.lines().next().unwrap_or_default()
    });
    let preview = Rect::from_min_max(
        body.min + vec2(8.0, 8.0),
        body.right_top() + vec2(-8.0, QUOTE_HEIGHT + 3.0),
    );
    ui.painter().rect_filled(preview, 10, p.tint);
    let stripe = Rect::from_min_size(preview.min + vec2(8.0, 7.0), vec2(3.0, 29.0));
    ui.painter().rect_filled(stripe, 2, p.accent);
    let mut label = ui.new_child(UiBuilder::new().max_rect(Rect::from_min_max(
        preview.min + vec2(19.0, 5.0),
        preview.max - vec2(42.0, 4.0),
    )));
    label.spacing_mut().item_spacing.y = 1.0;
    label.add(
        egui::Label::new(
            egui::RichText::new(author)
                .strong()
                .size(12.0)
                .color(p.accent),
        )
        .truncate(),
    );
    label.add(egui::Label::new(egui::RichText::new(text).size(13.0).color(p.ink)).truncate());

    let center = preview.right_center() - vec2(20.0, 0.0);
    let rect = Rect::from_center_size(center, vec2(32.0, 32.0));
    let close = icon_action(ui, rect, "Cancel reply");
    let color = if close.hovered() { p.accent } else { p.muted };
    for dy in [-4.5, 4.5] {
        ui.painter().line_segment(
            [center - vec2(4.5, dy), center + vec2(4.5, dy)],
            Stroke::new(1.7_f32, color),
        );
    }
    close.clicked()
}

fn icon_action(ui: &Ui, rect: Rect, name: &'static str) -> Response {
    let response = ui.interact(rect, ui.make_persistent_id(name), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(name)
}

fn smile(ui: &Ui, body: Rect, dark: bool) -> Response {
    let p = palette(dark);
    let c = body.left_bottom() + vec2(27.0, -28.0);
    let rect = Rect::from_center_size(c, vec2(36.0, 36.0));
    let response = icon_action(ui, rect, "Emoji  ·  Ctrl+.");
    let active = response.hovered() || response.has_focus() || emoji::is_open(ui);
    if active {
        ui.painter().rect_filled(rect, 11, p.tint);
    }
    let color = if active { p.accent } else { p.muted };
    let stroke = Stroke::new(1.6_f32, color);
    ui.painter().circle_stroke(c, 9.0, stroke);
    for dx in [-3.0, 3.0] {
        ui.painter().circle_filled(c + vec2(dx, -2.0), 1.0, color);
    }
    ui.painter().line(
        vec![
            c + vec2(-3.6, 2.0),
            c + vec2(-1.7, 3.6),
            c + vec2(1.7, 3.6),
            c + vec2(3.6, 2.0),
        ],
        stroke,
    );
    response
}

fn send_button(ui: &Ui, body: Rect, ready: bool, dark: bool, durable: bool) -> bool {
    let p = palette(dark);
    let c = body.right_bottom() - vec2(28.0, 28.0);
    let rect = Rect::from_center_size(c, vec2(38.0, 38.0));
    let label = if durable {
        "Queue locally  ·  Enter"
    } else {
        "Send  ·  Enter"
    };
    let response = ready.then(|| icon_action(ui, rect, label));
    let (bg, fg) = if ready {
        (p.accent, p.on_accent)
    } else {
        (p.hover, p.muted)
    };
    if response
        .as_ref()
        .is_some_and(|r| r.hovered() || r.has_focus())
    {
        ui.painter().rect_filled(rect.expand(3.0), 14, p.tint);
    }
    ui.painter().rect_filled(rect, 11, bg);
    let tip = c + vec2(8.0, -8.0);
    ui.painter().line(
        vec![
            tip,
            c + vec2(-8.0, -2.0),
            c + vec2(-2.0, 2.0),
            c + vec2(2.0, 8.0),
            tip,
        ],
        Stroke::new(1.7_f32, fg),
    );
    ui.painter()
        .line_segment([tip, c + vec2(-2.0, 2.0)], Stroke::new(1.5_f32, fg));
    response.is_some_and(|r| r.clicked())
}

#[cfg(test)]
mod tests;
