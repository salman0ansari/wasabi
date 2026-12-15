//! Feed the real composer egui events without a window server or transport.
use super::*;
use egui::{Context, Event, RawInput, pos2};

fn frame(ctx: &Context, model: &mut Model, events: Vec<Event>) {
    // Every simulated key press gets a release. Otherwise egui treats later
    // uses of the same physical key (including Shift+Enter) as auto-repeat.
    let events = events
        .into_iter()
        .flat_map(|event| {
            let mut release = event.clone();
            let release = if let Event::Key { pressed, .. } = &mut release {
                *pressed = false;
                Some(release)
            } else {
                None
            };
            std::iter::once(event).chain(release)
        })
        .collect();
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 440.0))),
        events,
        ..Default::default()
    };
    let _ = ctx.run(raw, |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                ui.add_space(440.0 - height(model));
                show(ui, model);
            });
    });
}

fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn ready() -> (Context, Model) {
    let ctx = Context::default();
    let mut model = Model::default();
    ctx.memory_mut(|mem| mem.request_focus(editor_id(model.active)));
    frame(&ctx, &mut model, vec![]);
    (ctx, model)
}

#[test]
fn shift_enter_grows_then_plain_enter_commits_once() {
    let (ctx, mut model) = ready();
    let count = model.selected().messages.len();
    let initial = height(&model);
    let quote = model.selected().messages[0].id;
    model.reply(quote);
    frame(
        &ctx,
        &mut model,
        vec![
            Event::Text("one".into()),
            key(Key::Enter, Modifiers::SHIFT),
            Event::Text("two".into()),
        ],
    );
    assert_eq!(model.selected().draft, "one\ntwo");
    assert_eq!(height(&model), initial + LINE + QUOTE_HEIGHT);
    frame(&ctx, &mut model, vec![key(Key::Enter, Modifiers::NONE)]);
    frame(&ctx, &mut model, vec![key(Key::Enter, Modifiers::NONE)]);
    let chat = model.selected();
    assert_eq!(chat.messages.len(), count + 1);
    assert_eq!(chat.messages.last().unwrap().text, "one\ntwo");
    assert_eq!(chat.messages.last().unwrap().reply_to, Some(quote));
    assert!(chat.draft.is_empty());
    assert_eq!(height(&model), initial);
}

#[test]
fn keyboard_picker_replaces_unicode_selection_and_does_not_submit() {
    let (ctx, mut model) = ready();
    model.dark = true;
    let count = model.selected().messages.len();
    frame(&ctx, &mut model, vec![Event::Text("é東京!".into())]);
    frame(
        &ctx,
        &mut model,
        vec![
            key(Key::ArrowLeft, Modifiers::NONE),
            key(Key::ArrowLeft, Modifiers::SHIFT),
            key(Key::ArrowLeft, Modifiers::SHIFT),
        ],
    );
    frame(&ctx, &mut model, vec![key(Key::Period, Modifiers::CTRL)]);
    frame(&ctx, &mut model, vec![Event::Text(":THUMBS:".into())]);
    frame(&ctx, &mut model, vec![key(Key::ArrowDown, Modifiers::NONE)]);
    frame(&ctx, &mut model, vec![key(Key::Enter, Modifiers::NONE)]);
    assert_eq!(model.selected().draft, "é👎!");
    assert_eq!(model.selected().messages.len(), count);
    assert!(ctx.memory(|mem| mem.has_focus(editor_id(model.active))));
    frame(&ctx, &mut model, vec![Event::Text("ok".into())]);
    assert_eq!(model.selected().draft, "é👎ok!");
}

#[test]
fn empty_results_and_escape_preserve_the_draft_and_quoted_message() {
    let (ctx, mut model) = ready();
    let quote = model.selected().messages[0].id;
    model.reply(quote);
    frame(&ctx, &mut model, vec![Event::Text("draft".into())]);
    frame(&ctx, &mut model, vec![key(Key::Period, Modifiers::CTRL)]);
    frame(&ctx, &mut model, vec![Event::Text("missing-emoji".into())]);
    frame(&ctx, &mut model, vec![key(Key::Enter, Modifiers::NONE)]);
    frame(&ctx, &mut model, vec![key(Key::Escape, Modifiers::NONE)]);
    assert_eq!(model.selected().draft, "draft");
    assert_eq!(model.selected().reply_to, Some(quote));
    assert!(ctx.memory(|mem| mem.has_focus(editor_id(model.active))));
    frame(&ctx, &mut model, vec![key(Key::Escape, Modifiers::NONE)]);
    assert_eq!(model.selected().reply_to, None);
    assert_eq!(model.selected().draft, "draft");
}

#[test]
fn switching_chats_discards_the_picker_not_the_draft() {
    let (ctx, mut model) = ready();
    let first = model.active;
    let second = model.chats.iter().find(|c| c.id != first).unwrap().id;
    frame(&ctx, &mut model, vec![Event::Text("private draft".into())]);
    frame(&ctx, &mut model, vec![key(Key::Period, Modifiers::CTRL)]);
    frame(&ctx, &mut model, vec![Event::Text("pizza".into())]);
    model.select(second);
    frame(&ctx, &mut model, vec![key(Key::Enter, Modifiers::NONE)]);
    assert!(model.selected().draft.is_empty());
    assert!(!ctx.memory(|mem| mem.any_popup_open()));
    model.select(first);
    assert_eq!(model.selected().draft, "private draft");
}

fn click(ctx: &Context, model: &mut Model, x: f32, y: f32) {
    let pos = pos2(x, y);
    frame(ctx, model, vec![Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        frame(
            ctx,
            model,
            vec![Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }],
        );
    }
    frame(ctx, model, vec![]);
}

#[test]
fn compact_pointer_picker_inserts_before_send_and_empty_send_is_inert() {
    let (ctx, mut model) = ready();
    let count = model.selected().messages.len();
    click(&ctx, &mut model, 51.0, 394.0);
    assert!(ctx.memory(|mem| mem.any_popup_open()));
    click(&ctx, &mut model, 48.0, 246.0);
    assert!(!ctx.memory(|mem| mem.any_popup_open()));
    assert_eq!(model.selected().draft, "😊");
    assert_eq!(model.selected().messages.len(), count);
    click(&ctx, &mut model, 308.0, 394.0);
    click(&ctx, &mut model, 308.0, 394.0);
    assert_eq!(model.selected().messages.len(), count + 1);
    assert_eq!(model.selected().messages.last().unwrap().text, "😊");
    assert!(model.selected().draft.is_empty());
}

#[test]
fn search_shortcut_dismisses_picker_without_restoring_composer_focus() {
    let (ctx, mut model) = ready();
    frame(&ctx, &mut model, vec![key(Key::Period, Modifiers::CTRL)]);
    frame(&ctx, &mut model, vec![Event::Text("pizza".into())]);
    let inbox = Id::new("inbox");
    ctx.memory_mut(|mem| mem.request_focus(inbox));
    frame(&ctx, &mut model, vec![key(Key::K, Modifiers::CTRL)]);
    assert!(!ctx.memory(|mem| mem.any_popup_open()));
    assert!(!ctx.memory(|mem| mem.has_focus(editor_id(model.active))));
    assert!(model.selected().draft.is_empty());
}
