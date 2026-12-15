use super::*;
use crate::shell::Studio;
use egui::{Event, FullOutput, PointerButton, Pos2, RawInput, Rect, Shape, Vec2};

struct App {
    studio: Studio,
    ctx: Context,
    size: Vec2,
    time: f64,
    out: FullOutput,
}

impl App {
    fn new(size: Vec2, dark: bool) -> Self {
        let mut app = Self {
            studio: Studio::default(),
            ctx: Context::default(),
            size,
            time: 0.,
            out: FullOutput::default(),
        };
        app.studio.model.dark = dark;
        app.settle();
        if size.x < 740. {
            app.click_text("Mira Kapoor");
        }
        app
    }

    fn frame(&mut self, events: Vec<Event>, modifiers: Modifiers) {
        self.time += 1. / 60.;
        self.out = self.ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                time: Some(self.time),
                events,
                modifiers,
                ..Default::default()
            },
            |ctx| self.studio.show(ctx),
        );
    }

    fn settle(&mut self) {
        for _ in 0..4 {
            self.frame(vec![], Modifiers::NONE);
        }
    }

    fn find_text(&self, label: &str) -> Option<Pos2> {
        fn locate(shape: &Shape, clip: Rect, label: &str) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if text.galley.text() == label => {
                    let visible = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    (visible.height() > 6. && visible.width() > 2.).then(|| visible.center())
                }
                Shape::Vec(items) => items.iter().rev().find_map(|s| locate(s, clip, label)),
                _ => None,
            }
        }
        self.out
            .shapes
            .iter()
            .rev()
            .find_map(|shape| locate(&shape.shape, shape.clip_rect, label))
    }

    fn click(&mut self, pos: Pos2, button: PointerButton) {
        self.frame(vec![Event::PointerMoved(pos)], Modifiers::NONE);
        for pressed in [true, false] {
            self.frame(
                vec![Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
                Modifiers::NONE,
            );
        }
        self.settle();
    }

    fn click_text(&mut self, label: &str) {
        let pos = self
            .find_text(label)
            .unwrap_or_else(|| panic!("missing visible {label:?}"));
        self.click(pos, PointerButton::Primary);
    }

    fn context_menu(&mut self, label: &str) {
        // Use the timeline instance, not a duplicate in the composer quote.
        let pos = self
            .out
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                Shape::Text(text)
                    if text.galley.text() == label && shape.clip_rect.top() == 68. =>
                {
                    let visible = shape
                        .clip_rect
                        .intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    visible.is_positive().then(|| visible.center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing visible message {label:?}"));
        self.click(pos, PointerButton::Secondary);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(
                vec![Event::Key {
                    key,
                    modifiers,
                    physical_key: None,
                    pressed,
                    repeat: false,
                }],
                modifiers,
            );
        }
        self.settle();
    }

    fn replace_editor(&mut self, text: &str) {
        self.key(Key::A, Modifiers::COMMAND);
        self.frame(vec![Event::Paste(text.into())], Modifiers::NONE);
        self.settle();
    }

    fn target(&self) -> &crate::model::Message {
        &self.studio.model.selected().messages[5]
    }
}

const OUTGOING: &str = "Perfect. I'll bring the film camera.";
const INCOMING: &str = "Meet you outside at 4:30 then?";

#[test]
fn edit_modal_preserves_composer_validates_input_and_saves_only_on_commit() {
    let mut app = App::new(egui::vec2(1160., 760.), false);
    let id = app.target().id;
    let before = app.studio.model.chats[1..].to_vec();
    app.studio.model.selected_mut().draft = "Do not change this draft".into();
    app.studio.model.reply(7);
    app.settle();

    app.context_menu(OUTGOING);
    app.click_text("Edit message");
    assert!(is_open(&app.ctx));
    app.key(Key::K, Modifiers::COMMAND);
    app.key(Key::Tab, Modifiers::CTRL);
    assert_eq!(app.studio.model.active, 1);
    app.click_text(OUTGOING);
    app.replace_editor("Temporary edit");
    assert!(app.find_text("Temporary edit").is_some());
    assert_eq!(app.target().text, OUTGOING);
    assert_eq!(app.studio.model.query, "");
    app.key(Key::Escape, Modifiers::NONE);
    assert!(!is_open(&app.ctx));
    assert_eq!(app.target().text, OUTGOING);

    app.context_menu(OUTGOING);
    app.click_text("Edit message");
    app.replace_editor("  ");
    assert!(app.find_text("Enter a message before saving.").is_some());
    app.key(Key::Enter, Modifiers::COMMAND);
    assert!(is_open(&app.ctx));
    assert_eq!(app.target().text, OUTGOING);
    app.replace_editor("  I’ll bring a camera.\nSee you later.  ");
    app.key(Key::Enter, Modifiers::COMMAND);
    assert!(!is_open(&app.ctx));
    assert_eq!(app.target().id, id);
    assert_eq!(app.target().text, "I’ll bring a camera.\nSee you later.");
    assert!(app.target().edited);
    assert!(app.find_text("Edited · 10:24").is_some());
    assert_eq!(app.studio.model.selected().messages.len(), 7);
    assert_eq!(
        app.studio.model.selected().draft,
        "Do not change this draft"
    );
    assert_eq!(app.studio.model.selected().reply_to, Some(7));
    assert_eq!(&app.studio.model.chats[1..], before);
}

#[test]
fn compact_dark_delete_needs_confirmation_and_leaves_other_chats_untouched() {
    let mut app = App::new(egui::vec2(360., 440.), true);
    let id = app.target().id;
    let before = app.studio.model.chats[1..].to_vec();
    app.studio.model.selected_mut().draft = "Unsent draft".into();
    app.studio.model.reply(id);
    app.settle();

    app.context_menu(INCOMING);
    assert!(app.find_text("Reply").is_some());
    assert!(app.find_text("Edit message").is_none());
    assert!(app.find_text("Delete message…").is_none());
    app.key(Key::Escape, Modifiers::NONE);

    app.context_menu(OUTGOING);
    app.click_text("Delete message…");
    assert!(is_open(&app.ctx));
    app.key(Key::ArrowLeft, Modifiers::ALT);
    assert!(app.find_text("Delete message?").is_some());
    app.key(Key::Enter, Modifiers::NONE); // default focus is Cancel
    assert!(!is_open(&app.ctx));
    assert_eq!(app.target().id, id);
    assert_eq!(app.studio.model.selected().reply_to, Some(id));
    assert_eq!(app.studio.model.selected().messages.len(), 7);

    app.context_menu(OUTGOING);
    app.click_text("Delete message…");
    app.click_text("Delete message");
    assert!(!is_open(&app.ctx));
    assert!(
        !app.studio
            .model
            .selected()
            .messages
            .iter()
            .any(|m| m.id == id)
    );
    assert_eq!(app.studio.model.selected().messages.len(), 6);
    assert_eq!(app.studio.model.selected().draft, "Unsent draft");
    assert_eq!(app.studio.model.selected().reply_to, None);
    assert_eq!(&app.studio.model.chats[1..], before);
}
