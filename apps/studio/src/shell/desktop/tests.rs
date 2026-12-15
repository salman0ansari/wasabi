use super::*;
use crate::shell::Studio;
use egui::{Event, PointerButton, Pos2, RawInput, Shape, Theme};
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;

struct Window {
    _profile: tempfile::TempDir,
    app: Studio,
    ctx: Context,
    width: f32,
}

impl Window {
    fn new(width: f32) -> Self {
        let profile = tempfile::tempdir().unwrap();
        fs::set_permissions(profile.path(), Permissions::from_mode(0o700)).unwrap();
        let app = Studio::open_durable(profile.path()).unwrap();
        let mut this = Self {
            _profile: profile,
            app,
            ctx: Context::default(),
            width,
        };
        this.frame(vec![], Some(Theme::Light));
        this
    }

    fn frame(&mut self, events: Vec<Event>, system_theme: Option<Theme>) -> egui::FullOutput {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(self.width, 800.0))),
            events,
            system_theme,
            ..Default::default()
        };
        self.ctx.run(raw, |ctx| self.app.show(ctx))
    }

    fn pointer(&mut self, pos: Pos2, pressed: bool) {
        self.frame(
            vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }],
            Some(Theme::Light),
        );
    }

    fn click(&mut self, pos: Pos2) -> egui::FullOutput {
        self.frame(vec![Event::PointerMoved(pos)], Some(Theme::Light));
        self.pointer(pos, true);
        self.pointer(pos, false);
        self.frame(vec![], Some(Theme::Light))
    }

    fn key(&mut self, key: Key) {
        for pressed in [true, false] {
            self.frame(
                vec![Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    modifiers: Modifiers::NONE,
                    repeat: false,
                }],
                Some(Theme::Light),
            );
        }
    }
}

fn text_position(output: &egui::FullOutput, label: &str) -> Option<Pos2> {
    fn search(shape: &Shape, clip: Rect, label: &str) -> Option<Pos2> {
        match shape {
            Shape::Text(text) if text.galley.text() == label => {
                let rect = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                rect.is_positive().then_some(rect.center())
            }
            Shape::Vec(shapes) => shapes.iter().find_map(|shape| search(shape, clip, label)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|shape| search(&shape.shape, shape.clip_rect, label))
}

#[test]
fn actual_appearance_menu_and_system_state_update_the_rendered_colors() {
    let mut window = Window::new(1280.0);
    window.frame(vec![], Some(Theme::Dark));
    assert!(window.app.model.dark && window.ctx.style().visuals.dark_mode);
    window.frame(vec![], Some(Theme::Light));
    assert!(!window.app.model.dark && !window.ctx.style().visuals.dark_mode);
    let output = window.click(pos2(28.0, 744.0));
    let dark = text_position(&output, "Dark").expect("actual theme option");
    window.click(dark);
    assert_eq!(window.app.desktop.theme, ThemeChoice::Dark);
    window.frame(vec![], Some(Theme::Light));
    assert!(window.app.model.dark && window.ctx.style().visuals.dark_mode);
    let output = window.click(pos2(28.0, 744.0));
    let system = text_position(&output, "System").expect("actual theme option");
    window.click(system);
    window.frame(vec![], Some(Theme::Light));
    assert_eq!(window.app.desktop.theme, ThemeChoice::System);
    assert!(!window.app.model.dark && !window.ctx.style().visuals.dark_mode);
}

#[test]
fn actual_splitter_and_rail_preserve_selection_and_support_keyboard() {
    let mut window = Window::new(1280.0);
    let active = window.app.model.active;
    let splitter = pos2(RAIL + DEFAULT_SIDEBAR + 2.0, 300.0);
    window.frame(vec![Event::PointerMoved(splitter)], Some(Theme::Light));
    window.pointer(splitter, true);
    window.frame(
        vec![Event::PointerMoved(splitter + vec2(20.0, 0.0))],
        Some(Theme::Light),
    );
    window.frame(
        vec![Event::PointerMoved(splitter + vec2(65.0, 0.0))],
        Some(Theme::Light),
    );
    window.pointer(splitter + vec2(65.0, 0.0), false);
    assert!((window.app.desktop.width - (DEFAULT_SIDEBAR + 65.0)).abs() < 2.0);
    assert!(window.ctx.memory(|m| m.has_focus(Id::new(SPLITTER))));
    window.key(Key::End);
    assert_eq!(window.app.desktop.width, MAX_SIDEBAR);
    window.key(Key::ArrowLeft);
    assert_eq!(window.app.desktop.width, MAX_SIDEBAR - 8.0);
    window.width = 920.0;
    window.frame(vec![], Some(Theme::Light));
    assert_eq!(window.app.desktop.width, MAX_SIDEBAR - 8.0);
    window.width = 1920.0;
    window.frame(vec![], Some(Theme::Light));
    assert_eq!(window.app.desktop.width, MAX_SIDEBAR - 8.0);
    window.click(pos2(28.0, 92.0));
    window.frame(vec![Event::Text("fixture".into())], Some(Theme::Light));
    assert_eq!(window.app.model.query, "fixture");
    assert_eq!(window.app.model.active, active);
}

#[test]
fn center_the_reading_lane_only_when_the_workspace_is_truly_wide() {
    let narrow = Rect::from_min_size(pos2(395.0, 68.0), vec2(885.0, 700.0));
    assert_eq!(reading_lane(narrow), narrow);
    let wide = Rect::from_min_size(pos2(395.0, 68.0), vec2(1525.0, 1000.0));
    let lane = reading_lane(wide);
    assert_eq!(lane.width(), MAX_READING_WIDTH);
    assert_eq!(lane.center(), wide.center());
    assert_eq!(lane.height(), wide.height());
}
