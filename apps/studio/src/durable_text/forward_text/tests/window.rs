use crate::{
    shell::{Studio, ThemeChoice},
    timeline,
};
use eframe::egui::{
    Context, DroppedFile, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect,
    Shape, vec2,
};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use wasabi_backend::{
    ConversationId, Delivery, InboundReceipt, InboundText, SearchText, SendText, Store,
    inbox_state::Change, local_chats::CreateLocalChat,
};

const SOURCE: &str = "A forwardable note for the fixture";
const EXCLUDED: &str = "An archived excluded target";
const TARGET: &str = "Local forward destination";
const ORIGINAL_DRAFT: &str = "Keep the original draft";
const TARGET_DRAFT: &str = "Keep the destination draft";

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
        self.time += 1.0 / 60.0;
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

    fn text(&self, label: &str, bounds: impl Fn(Pos2) -> bool) -> Option<Pos2> {
        fn find(
            shape: &Shape,
            clip: Rect,
            label: &str,
            bounds: &impl Fn(Pos2) -> bool,
        ) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if text.galley.text() == label => {
                    let rect = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                    (rect.is_positive() && bounds(rect.center())).then(|| rect.center())
                }
                Shape::Vec(shapes) => shapes.iter().find_map(|s| find(s, clip, label, bounds)),
                _ => None,
            }
        }
        self.out
            .shapes
            .iter()
            .find_map(|s| find(&s.shape, s.clip_rect, label, &bounds))
    }

    #[track_caller]
    fn wait(&mut self, label: &str, bounds: impl Fn(Pos2) -> bool) -> Pos2 {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            self.frame(vec![], vec![]);
            if let Some(pos) = self.text(label, &bounds) {
                return pos;
            }
            assert!(
                Instant::now() < deadline,
                "Forward Studio fixture couldn't find {label:?}"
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
    fn click(&mut self, label: &str, bounds: impl Fn(Pos2) -> bool) {
        let pos = self.wait(label, bounds);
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

    #[track_caller]
    fn choose_forward_destination(&mut self, exact: ConversationId) {
        let in_chooser = |point: Pos2| point.x > 440.;
        let mut at = self.wait(TARGET, in_chooser);
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut stable_frames = 0;
        // The centered chooser can move as the populated page replaces its
        // loading state. Resolve the real clipped label again after hovering.
        loop {
            self.frame(vec![Event::PointerMoved(at)], vec![]);
            match self.text(TARGET, in_chooser) {
                Some(current) if current == at => {
                    stable_frames += 1;
                    if stable_frames == 2 {
                        break;
                    }
                }
                Some(current) => {
                    at = current;
                    stable_frames = 0;
                }
                None => stable_frames = 0,
            }
            assert!(
                Instant::now() < deadline,
                "Forward chooser target did not settle"
            );
        }
        self.click_at(at, PointerButton::Primary);
        self.wait(&format!("To: {TARGET}"), |_| true);
        self.wait(&format!("Local chat {exact}"), |_| true);
    }

    fn forward_menu(&mut self) {
        let body = self.wait(SOURCE, |p| p.x > 440.);
        self.click_at(body, PointerButton::Secondary);
        self.click("Forward text…", |_| true);
        self.wait("Choose one Inbox chat", |_| true);
    }
}

fn forwarded_destinations(store: &Store) -> Vec<ConversationId> {
    let matches = store
        .search_messages(SearchText {
            query: SOURCE,
            conversation: None,
            before: None,
            limit: 20,
        })
        .unwrap();
    assert!(matches.next_before.is_none());
    matches
        .rows
        .into_iter()
        .filter(|row| row.forwarded_locally && row.body == SOURCE)
        .map(|row| row.conversation)
        .collect()
}

#[test]
fn real_studio_forward_menu_queues_exact_destination_without_navigation_drafts_or_quote() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("private");
    drop(Studio::open_durable(&profile).unwrap());
    let mut store = Store::open(&profile).unwrap();
    let destination = store
        .create_local_chat(CreateLocalChat {
            request_key: [91; 16],
            label: TARGET,
        })
        .unwrap();
    let archived = store
        .create_local_chat(CreateLocalChat {
            request_key: [92; 16],
            label: EXCLUDED,
        })
        .unwrap();
    store
        .update_conversation(archived.id, 0, Change::Archive(true))
        .unwrap();
    let quote = store
        .enqueue_text(SendText {
            conversation: 1,
            request_key: "source-original-quote",
            text: "Keep this private quote here",
            reply_to: None,
            now_ms: 4,
        })
        .unwrap();
    let InboundReceipt::Applied(source) = store
        .ingest_text(InboundText {
            stream_key: "forward-fixture",
            sequence: 1,
            event_key: "source-reference",
            conversation: 1,
            text: SOURCE,
            reply_to: Some(quote),
            created_ms: 5,
        })
        .unwrap()
    else {
        panic!("expected a stored fixture input")
    };
    let dest_quote = store
        .enqueue_text(SendText {
            conversation: destination.id,
            request_key: "target-original-quote",
            text: "Existing target text",
            reply_to: None,
            now_ms: 6,
        })
        .unwrap();
    let left = store
        .save_draft(store.draft(1).unwrap().version, ORIGINAL_DRAFT, Some(quote))
        .unwrap();
    let right = store
        .save_draft(
            store.draft(destination.id).unwrap().version,
            TARGET_DRAFT,
            Some(dest_quote),
        )
        .unwrap();
    let before = store.page(destination.id, None, 20).unwrap();
    let drop_path = dir.path().join("blocked-by-forward.png");
    let mut encoder = png::Encoder::new(std::fs::File::create(&drop_path).unwrap(), 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[39, 110, 58, 255]).unwrap();
    writer.finish().unwrap();

    let mut window = Window::open(&profile, ThemeChoice::Light);
    window.click("Mira Kapoor", |p| p.x < 400.);
    assert_eq!(window.studio.model.active, 1);
    window.forward_menu();
    assert!(window.text(EXCLUDED, |p| p.x > 440.).is_none());
    window.choose_forward_destination(destination.id);
    window.wait("Confirm local forward", |_| true);
    window.key(Key::Escape, Modifiers::NONE);
    window.frame(vec![], vec![]);
    assert!(window.text("Confirm local forward", |_| true).is_none());
    assert_eq!(store.page(destination.id, None, 20).unwrap(), before);
    assert!(forwarded_destinations(&store).is_empty());

    window.forward_menu();
    window.frame(
        vec![],
        vec![DroppedFile {
            path: Some(drop_path),
            name: "blocked-by-forward.png".into(),
            ..Default::default()
        }],
    );
    window.key(Key::F, Modifiers::COMMAND);
    window.key(Key::K, Modifiers::COMMAND);
    assert!(!timeline::find_open(&window.ctx, 1));
    assert!(!crate::command_palette::is_open(&window.ctx));
    assert!(window.text("Caption (required)", |_| true).is_none());
    window.choose_forward_destination(destination.id);
    window.wait("Confirm local forward", |_| true);
    assert_eq!(store.page(destination.id, None, 20).unwrap(), before);
    window.click("Confirm local forward", |_| true);
    window.wait("Queued locally.", |_| true);
    assert_eq!(window.studio.model.active, 1);
    window.click("Done", |_| true);
    // The bounded synthetic profile contains no other matching copies.
    assert_eq!(forwarded_destinations(&store), [destination.id]);
    let rows = store.page(destination.id, None, 20).unwrap();
    assert_eq!(rows.len(), 2);
    let forwarded = &rows[0];
    assert!(forwarded.forwarded_locally);
    assert_eq!(forwarded.body, SOURCE);
    assert_eq!(forwarded.delivery, Delivery::Queued);
    assert_eq!(forwarded.reply_to, None);
    assert_eq!(
        store.context_around(1, source, 0).unwrap().rows[0].reply_to,
        Some(quote)
    );
    assert_eq!(store.draft(1).unwrap(), left);
    assert_eq!(store.draft(destination.id).unwrap(), right);
    assert!(
        store
            .conversation_preferences(archived.id)
            .unwrap()
            .archived
    );
    window.click(TARGET, |p| p.x < 400.);
    window.wait("Forwarded locally", |p| p.x > 440.);
    assert_eq!(window.studio.model.active, destination.id as u64);
    let actual = window.studio.model.selected().messages.last().unwrap();
    assert!(actual.forwarded_locally);
    let json = serde_json::to_string(actual).unwrap();
    assert!(!json.contains("forwarded_locally"));
    assert!(
        !serde_json::from_str::<crate::model::Message>(&json)
            .unwrap()
            .forwarded_locally
    );
    drop(window);

    let mut reopened = Window::open(&profile, ThemeChoice::Dark);
    reopened.click(TARGET, |p| p.x < 400.);
    reopened.wait("Forwarded locally", |p| p.x > 440.);
    assert_eq!(store.page(destination.id, None, 20).unwrap(), rows);
}
