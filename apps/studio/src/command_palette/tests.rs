use super::*;
use crate::shell::{Studio, ThemeChoice};
use eframe::egui::{PointerButton, Pos2, RawInput};

const SIZE: Vec2 = vec2(1280., 800.);

fn key(code: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key: code,
        physical_key: Some(code),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn frame(app: &mut Studio, ctx: &Context, size: Vec2, events: Vec<Event>) -> egui::FullOutput {
    frame_with_drop(app, ctx, size, events, Vec::new())
}

fn frame_with_drop(
    app: &mut Studio,
    ctx: &Context,
    size: Vec2,
    events: Vec<Event>,
    dropped_files: Vec<egui::DroppedFile>,
) -> egui::FullOutput {
    let modifiers = events
        .iter()
        .find_map(|event| match event {
            Event::Key { modifiers, .. } => Some(*modifiers),
            _ => None,
        })
        .unwrap_or_default();
    ctx.run(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            modifiers,
            events,
            dropped_files,
            ..Default::default()
        },
        |ctx| app.show(ctx),
    )
}

fn click(app: &mut Studio, ctx: &Context, size: Vec2, at: Pos2) {
    frame(app, ctx, size, vec![Event::PointerMoved(at)]);
    for pressed in [true, false] {
        frame(
            app,
            ctx,
            size,
            vec![Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }],
        );
    }
}

fn visible(output: &egui::FullOutput, label: &str, min_x: f32) -> Option<Pos2> {
    fn find(shape: &egui::Shape, clip: Rect, label: &str, min_x: f32) -> Option<Pos2> {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == label && text.pos.x >= min_x => {
                let rect = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                rect.is_positive().then_some(rect.center())
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| find(s, clip, label, min_x)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|shape| find(&shape.shape, shape.clip_rect, label, min_x))
}

#[test]
fn commands_search_real_ids_by_tokens_and_cap_the_visible_list() {
    let mut model = Model::default();
    let template = model.chats[0].clone();
    for i in 100..1050 {
        let mut copy = template.clone();
        copy.id = i;
        copy.name = format!("Archived Ångström {i}");
        model.chats.push(copy);
    }

    assert_eq!(matching(&model, "").len(), MAX_RESULTS);
    let results = matching(&model, "ÅNGSTRÖM 1048");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].action, Action::OpenChat(1048));
    assert_eq!(
        matching(&model, "open conversation Weekend")[0].action,
        Action::OpenChat(2)
    );
    assert_eq!(
        matching(&model, "SEARCH GLOBAL")[0].action,
        Action::FocusGlobalSearch
    );
    assert_eq!(
        matching(&model, "active find")[0].action,
        Action::FocusActiveSearch
    );
    assert!(matching(&model, "invented command").is_empty());
}

#[test]
fn escape_and_backdrop_restore_the_composer_without_sending_or_copying_palette_input() {
    let root = tempfile::tempdir().unwrap();
    let mut app = Studio::open_durable(&root.path().join("preview")).unwrap();
    let ctx = Context::default();
    let chat = app.model.active;
    frame(&mut app, &ctx, SIZE, vec![]);
    ctx.memory_mut(|m| m.request_focus(Id::new(("draft", chat))));
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![Event::Text("Please keep my draft".to_owned())],
    );
    assert_eq!(app.model.selected().draft, "Please keep my draft");

    let out = frame(&mut app, &ctx, SIZE, vec![key(Key::P, SHORTCUT)]);
    // Egui positions some new areas on a measurement pass.
    assert!(is_open(&ctx));
    assert!(!out.shapes.is_empty());
    let out = frame(
        &mut app,
        &ctx,
        SIZE,
        vec![
            Event::Paste("some non-existent command".to_owned()),
            key(Key::Enter, Modifiers::NONE),
        ],
    );
    assert!(visible(&out, "No matching commands or conversations", 360.).is_some());
    assert!(is_open(&ctx));
    assert!(app.model.selected().messages.is_empty());
    assert_eq!(app.model.selected().draft, "Please keep my draft");

    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![key(Key::Escape, Modifiers::NONE)],
    );
    assert!(!is_open(&ctx));
    assert!(
        ctx.memory(|m| m.has_focus(Id::new(("draft", chat)))),
        "focus: {:?}; draft: {:?}; palette: {:?}",
        ctx.memory(|m| m.focused()),
        Id::new(("draft", chat)),
        query_id()
    );
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![Event::Text(" safely".to_owned())],
    );
    assert_eq!(app.model.selected().draft, "Please keep my draft safely");

    frame(&mut app, &ctx, SIZE, vec![key(Key::P, SHORTCUT)]);
    frame(&mut app, &ctx, SIZE, vec![]);
    click(&mut app, &ctx, SIZE, egui::pos2(1100., 757.));
    assert!(!is_open(&ctx));
    assert!(
        ctx.memory(|m| m.has_focus(Id::new(("draft", chat)))),
        "focus: {:?}; draft: {:?}; palette: {:?}",
        ctx.memory(|m| m.focused()),
        Id::new(("draft", chat)),
        query_id()
    );
    assert_eq!(app.model.selected().draft, "Please keep my draft safely");
    assert!(app.model.selected().messages.is_empty());
}

#[test]
fn arrows_pick_the_real_chat_and_search_commands_focus_existing_controls() {
    let root = tempfile::tempdir().unwrap();
    let mut app = Studio::open_durable(&root.path().join("preview")).unwrap();
    let ctx = Context::default();
    frame(&mut app, &ctx, SIZE, vec![]);
    let initial = app.model.active;
    app.model.selected_mut().draft = "Untouched".to_owned();
    let first = app.model.chats[0].id;
    let second = app.model.chats[1].id;

    frame(&mut app, &ctx, SIZE, vec![key(Key::P, SHORTCUT)]);
    for _ in 0..3 {
        frame(
            &mut app,
            &ctx,
            SIZE,
            vec![key(Key::ArrowDown, Modifiers::NONE)],
        );
    }
    assert_eq!(
        ctx.data(|d| d.get_temp::<State>(state_id()).unwrap().selected),
        Some(Action::OpenChat(second))
    );
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![key(Key::ArrowUp, Modifiers::NONE)],
    );
    assert_eq!(
        ctx.data(|d| d.get_temp::<State>(state_id()).unwrap().selected),
        Some(Action::OpenChat(first))
    );
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![key(Key::ArrowDown, Modifiers::NONE)],
    );
    frame(&mut app, &ctx, SIZE, vec![key(Key::Enter, Modifiers::NONE)]);
    assert!(!is_open(&ctx));
    assert_eq!(app.model.active, second);
    assert_eq!(
        app.model
            .chats
            .iter()
            .find(|c| c.id == initial)
            .unwrap()
            .draft,
        "Untouched"
    );

    frame(&mut app, &ctx, SIZE, vec![key(Key::P, SHORTCUT)]);
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![Event::Text("active find".to_owned())],
    );
    frame(&mut app, &ctx, SIZE, vec![key(Key::Enter, Modifiers::NONE)]);
    let find = Id::new(("find-in-chat", crate::shell::view_session_id(&ctx), second)).with("query");
    assert!(
        ctx.memory(|m| m.has_focus(find)),
        "focus: {:?}; find: {:?}",
        ctx.memory(|m| m.focused()),
        find
    );
    let out = frame(&mut app, &ctx, SIZE, vec![Event::Text("note".to_owned())]);
    assert!(visible(&out, "note", 320.).is_some());
    assert!(app.model.selected().draft.is_empty());

    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![key(Key::Escape, Modifiers::NONE)],
    );
    frame(&mut app, &ctx, SIZE, vec![key(Key::P, SHORTCUT)]);
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![Event::Text("search global".to_owned())],
    );
    frame(&mut app, &ctx, SIZE, vec![key(Key::Enter, Modifiers::NONE)]);
    frame(&mut app, &ctx, SIZE, vec![Event::Text("beacon".to_owned())]);
    assert_eq!(app.model.query, "beacon");
    assert!(app.model.selected().draft.is_empty());
    assert!(app.model.selected().messages.is_empty());
}

#[test]
fn pointer_opens_named_chat_across_desktop_widths_and_only_on_sqlite() {
    let mut local = Studio::default();
    let local_ctx = Context::default();
    frame(&mut local, &local_ctx, SIZE, vec![key(Key::P, SHORTCUT)]);
    assert!(!is_open(&local_ctx));

    let root = tempfile::tempdir().unwrap();
    let mut app = Studio::open_durable(&root.path().join("preview")).unwrap();
    let ctx = Context::default();
    for (index, size) in [SIZE, vec2(1440., 900.), vec2(1920., 1080.)]
        .into_iter()
        .enumerate()
    {
        let dark = index % 2 == 1;
        app.set_theme(if dark {
            ThemeChoice::Dark
        } else {
            ThemeChoice::Light
        });
        let chat = app.model.chats[index + 1].clone();
        frame(&mut app, &ctx, size, vec![]);
        assert_eq!(ctx.style().visuals.dark_mode, dark);
        frame(&mut app, &ctx, size, vec![key(Key::P, SHORTCUT)]);
        let out = frame(
            &mut app,
            &ctx,
            size,
            vec![Event::Text(chat.name.to_uppercase())],
        );
        let at = visible(&out, &chat.name, size.x / 2. - 250.).expect("palette entry");
        click(&mut app, &ctx, size, at);
        assert_eq!(app.model.active, chat.id);
        assert!(!is_open(&ctx));
        assert!(app.model.query.is_empty());
    }
}

#[test]
fn ime_enter_does_not_execute_a_matching_chat_until_explicit_accept() {
    let root = tempfile::tempdir().unwrap();
    let mut app = Studio::open_durable(&root.path().join("preview")).unwrap();
    let ctx = Context::default();
    frame(&mut app, &ctx, SIZE, vec![]);
    let initial = app.model.active;
    let target = app.model.chats[1].clone();
    frame(&mut app, &ctx, SIZE, vec![key(Key::P, SHORTCUT)]);
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![
            Event::Ime(egui::ImeEvent::Enabled),
            Event::Ime(egui::ImeEvent::Preedit(target.name.clone())),
        ],
    );
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![
            Event::Ime(egui::ImeEvent::Commit(target.name)),
            key(Key::Enter, Modifiers::NONE),
        ],
    );
    assert_eq!(app.model.active, initial);
    assert!(is_open(&ctx));
    frame(&mut app, &ctx, SIZE, vec![key(Key::Enter, Modifiers::NONE)]);
    assert_eq!(app.model.active, target.id);
    assert!(!is_open(&ctx));
}

fn wait_label(app: &mut Studio, ctx: &Context, label: &str) -> Pos2 {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let out = frame(app, ctx, SIZE, vec![]);
        if let Some(at) = visible(&out, label, 0.) {
            return at;
        }
        assert!(Instant::now() < deadline, "expected visible widget {label}");
        std::thread::sleep(Duration::from_millis(6));
    }
}

fn prepare_draft(app: &mut Studio, ctx: &Context) -> u64 {
    let chat = app.model.active;
    frame(app, ctx, SIZE, vec![]);
    ctx.memory_mut(|m| m.request_focus(Id::new(("draft", chat))));
    frame(
        app,
        ctx,
        SIZE,
        vec![Event::Text("Untouched composer draft".into())],
    );
    wait_label(app, ctx, "Draft saved locally");
    chat
}

#[test]
fn local_group_dialog_owns_palette_shortcut_and_escape_while_editing_a_name() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("group-test");
    let mut app = Studio::open_durable(&profile).unwrap();
    let ctx = Context::default();
    let active = prepare_draft(&mut app, &ctx);
    let at = wait_label(&mut app, &ctx, "Local groups");
    click(&mut app, &ctx, SIZE, at);
    let at = wait_label(&mut app, &ctx, "New local group");
    click(&mut app, &ctx, SIZE, at);
    wait_label(&mut app, &ctx, "Group name");

    let out = frame(
        &mut app,
        &ctx,
        SIZE,
        vec![
            key(Key::P, SHORTCUT),
            Event::Text("Local draft group".into()),
        ],
    );
    assert!(visible(&out, "Local draft group", 360.).is_some());
    assert!(!is_open(&ctx));
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![key(Key::P, SHORTCUT), key(Key::Escape, Modifiers::NONE)],
    );
    let clean = frame(&mut app, &ctx, SIZE, vec![]);
    assert!(visible(&clean, "Group name", 360.).is_none());
    assert!(!is_open(&ctx));
    assert_eq!(app.model.active, active);
    assert!(
        !app.model
            .chats
            .iter()
            .any(|chat| chat.name == "Local draft group")
    );
    assert_eq!(app.model.selected().draft, "Untouched composer draft");

    frame(&mut app, &ctx, SIZE, vec![key(Key::P, SHORTCUT)]);
    assert!(is_open(&ctx));
}

#[test]
fn png_attachment_owns_palette_shortcut_and_escape_without_queueing_or_losing_text_draft() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("png-test");
    let mut app = Studio::open_durable(&profile).unwrap();
    let ctx = Context::default();
    let active = prepare_draft(&mut app, &ctx);
    let path = root.path().join("local-fixture.png");
    let file = std::fs::File::create(&path).unwrap();
    let mut encoder = png::Encoder::new(file, 160, 90);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut image = encoder.write_header().unwrap();
    image.write_image_data(&vec![127; 160 * 90 * 4]).unwrap();
    image.finish().unwrap();

    frame_with_drop(
        &mut app,
        &ctx,
        SIZE,
        vec![key(Key::P, SHORTCUT)],
        vec![egui::DroppedFile {
            path: Some(path),
            ..Default::default()
        }],
    );
    assert!(
        !is_open(&ctx),
        "a newly admitted PNG owns the same-frame chord"
    );
    wait_label(&mut app, &ctx, "Add a caption for this local image");
    // The loading area and the real image have different heights. Let
    // egui place the final modal before targeting the caption by pointer.
    for _ in 0..15 {
        frame(&mut app, &ctx, SIZE, vec![]);
    }
    let at = wait_label(&mut app, &ctx, "Add a caption for this local image");
    click(&mut app, &ctx, SIZE, at);
    frame(&mut app, &ctx, SIZE, vec![]);
    frame(&mut app, &ctx, SIZE, vec![key(Key::P, SHORTCUT)]);
    assert!(!is_open(&ctx));
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![Event::Text("Discarded PNG caption".into())],
    );
    wait_label(&mut app, &ctx, "Discarded PNG caption");
    frame(
        &mut app,
        &ctx,
        SIZE,
        vec![key(Key::P, SHORTCUT), key(Key::Escape, Modifiers::NONE)],
    );
    let clean = frame(&mut app, &ctx, SIZE, vec![]);
    assert!(visible(&clean, "Caption (required)", 360.).is_none());
    assert!(!is_open(&ctx));
    assert_eq!(app.model.active, active);
    assert_eq!(app.model.selected().draft, "Untouched composer draft");
    let db = wasabi_backend::Store::open(&profile).unwrap();
    assert!(db.page(active as i64, None, 10).unwrap().is_empty());
    assert_eq!(
        db.draft(active as i64).unwrap().text,
        "Untouched composer draft"
    );

    frame(&mut app, &ctx, SIZE, vec![key(Key::P, SHORTCUT)]);
    assert!(is_open(&ctx));
}
