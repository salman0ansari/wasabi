use super::{
    Area, Event, Id, Key, Modifiers, PointerButton, Store, ThemeChoice, Window, direct, message,
    pos2, vec2,
};
use crate::{shell::selection_generation, timeline};
use eframe::egui::MouseWheelUnit;
use wasabi_backend::inbox_state::Change;
use wasabi_backend::reading_positions::{ReadingOffset, ReadingPosition};

const ROOM: &str = "Local pin inspector test";
const OLD: &str = "Exact old locally pinned message";
const DRAFT: &str = "Read only must preserve this draft";

/// Do not tick a new, potentially ready reply before the input-ownership test.
fn request(window: &mut Window) {
    let pos = window.label("View pinned message", Area::Workspace);
    window.frame(vec![Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        window.frame(vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }]);
    }
    window
        .app
        .durable
        .as_ref()
        .unwrap()
        .wait_for_workspace_pin_reveal_for_test();
}

fn open_test_profile(path: &std::path::Path, many: bool) -> (Window, Store, i64, i64, i64) {
    drop(crate::shell::Studio::open_workspace(path).unwrap());
    let mut db = Store::open(path).unwrap();
    let chat = direct(&mut db, 47, ROOM);
    let old = message(&mut db, chat, "pin-exact-old", OLD);
    let quote = message(&mut db, chat, "pin-quoted", "Separate exact quote");
    if many {
        let mut reading_id = quote;
        for n in 0..115 {
            let id = message(
                &mut db,
                chat,
                &format!("pin-fixture-row-{n}"),
                "Ordinary timeline row",
            );
            if n == 80 {
                reading_id = id;
            }
        }
        db.save_reading_position(
            db.reading_position(chat).unwrap().version,
            ReadingPosition::Anchor {
                message: reading_id,
                offset: ReadingOffset::new(-5).unwrap(),
            },
        )
        .unwrap();
    }
    db.set_workspace_pin(db.workspace_pin(chat).unwrap().state.version, Some(old))
        .unwrap();
    db.update_conversation(chat, 0, Change::MarkUnread(true))
        .unwrap();
    let mut window = Window::open(path, ThemeChoice::Light);
    window.click(ROOM, Area::Sidebar);
    window.wait(|window| {
        window.app.model.active_id() == Some(chat as u64)
            && window
                .app
                .durable
                .as_ref()
                .is_some_and(|store| !store.locked(chat as u64))
            && timeline::visible_timeline_message(&window.ctx, chat as u64).is_some()
    });
    (window, db, chat, old, quote)
}

#[test]
fn real_workspace_inspector_returns_to_unchanged_older_reading_position() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pin-reading");
    let (window, mut db, chat, old, quote) = open_test_profile(&path, true);
    drop(window);
    let draft = db
        .save_draft(db.draft(chat).unwrap().version, DRAFT, Some(quote))
        .unwrap();
    let reading = db.reading_position(chat).unwrap();
    let selection = chat as u64;
    let mut window = Window::open(&path, ThemeChoice::Light);
    window.click(ROOM, Area::Sidebar);
    window.wait(|ui| {
        ui.app.model.active_chat().is_some_and(|chat| chat.draft == DRAFT && chat.reply_to == Some(quote as u64))
            && timeline::visible_timeline_message(&ui.ctx, selection).is_some_and(|(shown, _)| {
                matches!(reading.position, ReadingPosition::Anchor { message, .. } if shown == message as u64)
            })
    });
    let generation = selection_generation(&window.ctx);
    let position = timeline::visible_timeline_message(&window.ctx, selection).unwrap();
    let rows = window.app.model.selected().messages.clone();
    assert!(rows.iter().all(|row| row.id != old as u64));
    let preferences = db.conversation_preferences(chat).unwrap();
    let history = db.page(chat, None, 17).unwrap();
    let pin = db.workspace_pin(chat).unwrap();

    request(&mut window);
    // Positive visual proof of the inspector, not just the header snippet.
    window.label("Close pinned message", Area::Any);
    window.label(OLD, Area::Any);
    let newest = rows.last().unwrap().id;
    window.app.model.jump_to = Some(newest);
    window.frame(vec![
        Event::PointerMoved(pos2(698., 414.)),
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0., 201.),
            modifiers: Modifiers::NONE,
        },
    ]);
    assert_eq!(
        window.app.model.jump_to,
        Some(newest),
        "the cover must not consume an ordinary jump"
    );
    // The fixture's deliberate test sentinel is not an app navigation action.
    window.app.model.jump_to = None;
    window.key(Key::Escape, Modifiers::NONE);
    window.wait(|window| {
        window.text("Close pinned message", Area::Any).is_none()
            && timeline::visible_timeline_message(&window.ctx, selection).is_some_and(
                |(visible, top)| visible == position.0 && (top - position.1).abs() <= 1.5,
            )
    });

    assert_eq!(selection_generation(&window.ctx), generation);
    assert_eq!(window.app.model.active_id(), Some(selection));
    assert_eq!(window.app.model.selected().messages, rows);
    assert_eq!(window.app.model.selected().draft, DRAFT);
    assert_eq!(window.app.model.selected().reply_to, Some(quote as u64));
    assert!(window.app.model.jump_to.is_none());
    assert_eq!(db.reading_position(chat).unwrap(), reading);
    assert_eq!(db.conversation_preferences(chat).unwrap(), preferences);
    assert_eq!(db.page(chat, None, 17).unwrap(), history);
    assert_eq!(db.workspace_pin(chat).unwrap(), pin);
    assert_eq!(db.draft(chat).unwrap(), draft);
}

#[test]
fn ready_pin_reply_yields_to_actual_composer_and_find_keys_without_consuming_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pin-ready");
    let (mut window, db, chat, _, _) = open_test_profile(&path, false);
    let selected = chat as u64;
    let reading = db.reading_position(chat).unwrap();
    let prefs = db.conversation_preferences(chat).unwrap();
    let generation = selection_generation(&window.ctx);
    let editor = Id::new(("draft", selected));
    window.ctx.memory_mut(|memory| memory.request_focus(editor));
    window.text_input(DRAFT);
    window.time += 2.;
    window.frame(vec![]);

    for (key, modifiers, draft) in [
        (
            Key::Backspace,
            Modifiers::NONE,
            DRAFT.strip_suffix('t').unwrap(),
        ),
        (Key::Z, Modifiers::COMMAND, DRAFT),
    ] {
        request(&mut window);
        // A pointer into the composer would mask a keyboard-ownership bug.
        window.ctx.memory_mut(|memory| memory.request_focus(editor));
        window.key(key, modifiers);
        assert_eq!(window.app.model.selected().draft, draft);
        assert!(window.text("Close pinned message", Area::Any).is_none());
    }
    request(&mut window);
    window.key(Key::F, Modifiers::COMMAND);
    window.label("Find in chat", Area::Workspace);
    assert!(timeline::find_open(&window.ctx, selected));
    assert!(window.text("Close pinned message", Area::Any).is_none());
    assert_eq!(window.app.model.active_id(), Some(selected));
    assert_eq!(selection_generation(&window.ctx), generation);
    assert_eq!(db.reading_position(chat).unwrap(), reading);
    assert_eq!(db.conversation_preferences(chat).unwrap(), prefs);
    window.key(Key::Escape, Modifiers::NONE);
    window.wait(|window| !timeline::find_open(&window.ctx, selected));

    // Never pass merely by suppressing every reply.
    request(&mut window);
    window.label("Close pinned message", Area::Any);
    window.click("Close pinned message", Area::Any);
    window.wait(|window| window.text("Close pinned message", Area::Any).is_none());
    assert_eq!(window.app.model.selected().draft, DRAFT);
}
