use crate::{
    shell::{Studio, ThemeChoice},
    timeline,
};
use eframe::egui::{
    Context, DroppedFile, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect,
    Shape, pos2, vec2,
};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use wasabi_backend::{SendText, Store, inbox_state::Change};

const CHAT: u64 = 1;
const OLD: &str = "Far earlier saved star";
const TAIL: &str = "Latest message for star testing";
const DRAFT: &str = "An unsent fixture draft";

struct Window {
    studio: Studio,
    ctx: Context,
    out: FullOutput,
    time: f64,
}

impl Window {
    fn open(path: &Path, theme: ThemeChoice) -> Self {
        let mut studio = Studio::open_durable(path).unwrap();
        studio.set_theme(theme);
        let mut window = Self {
            studio,
            ctx: Context::default(),
            out: FullOutput::default(),
            time: 0.,
        };
        window.frame(vec![], vec![]);
        window
    }

    fn frame(&mut self, events: Vec<Event>, dropped_files: Vec<DroppedFile>) {
        self.time += 1. / 60.;
        let modifiers = events
            .iter()
            .find_map(|event| {
                if let Event::Key { modifiers, .. } = event {
                    Some(*modifiers)
                } else {
                    None
                }
            })
            .unwrap_or_default();
        self.out = self.ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
                events,
                modifiers,
                dropped_files,
                time: Some(self.time),
                ..Default::default()
            },
            |ctx| self.studio.show(ctx),
        );
    }

    fn text(&self, needle: &str, test: impl Fn(Pos2) -> bool) -> Option<Pos2> {
        fn find(
            shape: &Shape,
            clip: Rect,
            needle: &str,
            test: &impl Fn(Pos2) -> bool,
        ) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if text.galley.text() == needle => {
                    let rect = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    (rect.is_positive() && test(rect.center())).then(|| rect.center())
                }
                Shape::Vec(shapes) => shapes
                    .iter()
                    .find_map(|shape| find(shape, clip, needle, test)),
                _ => None,
            }
        }
        self.out
            .shapes
            .iter()
            .find_map(|shape| find(&shape.shape, shape.clip_rect, needle, &test))
    }

    #[track_caller]
    fn wait_text(&mut self, label: &str, test: impl Fn(Pos2) -> bool) -> Pos2 {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            self.frame(vec![], vec![]);
            if let Some(pos) = self.text(label, &test) {
                return pos;
            }
            assert!(
                Instant::now() < deadline,
                "Star UI could not find {label:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn click_at(&mut self, pos: Pos2, button: PointerButton) {
        self.frame(vec![Event::PointerMoved(pos)], vec![]);
        for pressed in [true, false] {
            self.frame(
                vec![Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
                vec![],
            );
        }
    }

    #[track_caller]
    fn click(&mut self, text: &str, test: impl Fn(Pos2) -> bool) {
        let pos = self.wait_text(text, test);
        self.click_at(pos, PointerButton::Primary);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(
                vec![Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers,
                }],
                vec![],
            );
        }
    }

    fn message_menu(&mut self) {
        let pos = self.wait_text(TAIL, |pos| pos.x > 440.);
        self.click_at(pos, PointerButton::Secondary);
    }

    fn archived_chat(&mut self) {
        self.click("Archived", |pos| pos.x < 400.);
        self.click("Mira Kapoor", |pos| pos.x < 400.);
        self.wait_text(TAIL, |pos| pos.x > 440.);
        assert_eq!(self.studio.model.active, CHAT);
    }
}

fn png(path: &Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut encoder = png::Encoder::new(file, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[40, 112, 60, 255]).unwrap();
    writer.finish().unwrap();
}

#[test]
fn real_studio_archived_stars_find_gallery_and_exact_earlier_context() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("private");
    drop(Studio::open_durable(&profile).unwrap());
    let mut store = Store::open(&profile).unwrap();
    let chat = CHAT as i64;
    let mut stage = |key: &str, text: &str| {
        store
            .enqueue_text(SendText {
                conversation: chat,
                request_key: key,
                text,
                reply_to: None,
                now_ms: 100,
            })
            .unwrap()
    };
    let old = stage("archived-older", OLD);
    for i in 0..105 {
        stage(&format!("star-fill-{i}"), "Intervening fixture");
    }
    let newest = stage("star-tail", TAIL);
    store
        .set_message_star(store.message_star(chat, old).unwrap().version, true)
        .unwrap();
    store
        .update_conversation(chat, 0, Change::Archive(true))
        .unwrap();
    let draft = store
        .save_draft(store.draft(chat).unwrap().version, DRAFT, None)
        .unwrap();
    let path = root.path().join("blocked-while-saved.png");
    png(&path);
    let initial = store.page(chat, None, 100).unwrap();
    assert!(initial.iter().all(|row| row.id != old));

    let mut window = Window::open(&profile, ThemeChoice::Light);
    window.archived_chat();
    window.message_menu();
    window.click("Star", |_| true);
    window.wait_text("★  00:00 · Queued locally", |pos| pos.x > 440.);
    assert!(store.message_star(chat, newest).unwrap().starred);

    window.key(Key::F, Modifiers::COMMAND);
    window.frame(vec![Event::Text("Latest message".into())], vec![]);
    assert!(timeline::find_open(&window.ctx, CHAT));
    window.message_menu();
    window.click("Saved stars…", |_| true);
    window.wait_text("Saved stars", |_| true);
    window.wait_text("2  Far earlier saved star", |_| true);
    window.frame(
        vec![],
        vec![DroppedFile {
            path: Some(path.clone()),
            name: "blocked-while-saved.png".into(),
            ..Default::default()
        }],
    );
    assert!(window.text("Saved stars", |_| true).is_some());
    assert!(window.text("Caption (required)", |_| true).is_none());
    window.key(Key::Enter, Modifiers::NONE);
    window.key(Key::Escape, Modifiers::NONE);
    window.frame(vec![], vec![]);
    assert!(window.text("Saved stars", |_| true).is_none());
    assert!(timeline::find_open(&window.ctx, CHAT));
    window.wait_text("Latest message", |pos| pos.y < 75.);
    assert_eq!(store.draft(chat).unwrap(), draft);
    assert_eq!(store.page(chat, None, 100).unwrap(), initial);

    // With Saved stars closed, a real PNG may open over the existing Find.
    // One Esc belongs to that PNG editor, not to the hidden search field.
    window.frame(
        vec![],
        vec![DroppedFile {
            path: Some(path),
            name: "allowed-over-find.png".into(),
            ..Default::default()
        }],
    );
    window.wait_text("Caption (required)", |_| true);
    window.key(Key::Escape, Modifiers::NONE);
    window.frame(vec![], vec![]);
    assert!(window.text("Caption (required)", |_| true).is_none());
    assert!(timeline::find_open(&window.ctx, CHAT));
    window.wait_text("Latest message", |pos| pos.y < 75.);

    // Gallery remains a separate real modal and cannot open the underlying
    // Find or a star menu while it owns the pane.
    window.key(Key::Escape, Modifiers::NONE);
    assert!(!timeline::find_open(&window.ctx, CHAT));
    window.click_at(pos2(1240., 34.), PointerButton::Primary);
    window.click("Saved PNGs", |_| true);
    window.wait_text("Close saved PNGs", |_| true);
    window.key(Key::F, Modifiers::COMMAND);
    assert!(!timeline::find_open(&window.ctx, CHAT));
    window.key(Key::Escape, Modifiers::NONE);
    window.frame(vec![], vec![]);
    assert!(window.text("Close saved PNGs", |_| true).is_none());

    window.message_menu();
    window.click("Saved stars…", |_| true);
    window.click("2  Far earlier saved star", |_| true);
    window.wait_text("Message context", |_| true);
    window.wait_text(OLD, |pos| pos.x > 440.);
    assert_eq!(window.studio.model.active, CHAT);
    assert!(store.conversation_preferences(chat).unwrap().archived);
    window.click("Return to latest", |_| true);
    window.message_menu();
    window.click("Unstar", |_| true);
    window.wait_text("00:00 · Queued locally", |pos| pos.x > 440.);
    drop(window);

    let mut cold = Window::open(&profile, ThemeChoice::Dark);
    cold.archived_chat();
    cold.message_menu();
    cold.click("Saved stars…", |_| true);
    cold.wait_text("1  Far earlier saved star", |_| true);
    assert!(!store.message_star(chat, newest).unwrap().starred);
    assert!(store.message_star(chat, old).unwrap().starred);
    assert_eq!(store.draft(chat).unwrap(), draft);
    assert_eq!(store.page(chat, None, 100).unwrap(), initial);
}
