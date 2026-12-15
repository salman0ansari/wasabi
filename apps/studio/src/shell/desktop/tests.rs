use super::*;
use crate::shell::Studio;
use egui::{Event, PointerButton, Pos2, RawInput, Shape, Theme};
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::{
    thread,
    time::{Duration, Instant},
};
use wasabi_backend::{
    Store,
    desktop_preferences::{
        DesktopPreferenceChange, DesktopPreferenceOutcome, DesktopPreferences, DesktopTheme,
        SidebarWidth,
    },
};

struct Window {
    profile: tempfile::TempDir,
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
            profile,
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

    fn close_frame(&mut self) -> egui::FullOutput {
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(self.width, 800.0))),
            system_theme: Some(Theme::Light),
            ..Default::default()
        };
        raw.viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .events
            .push(egui::ViewportEvent::Close);
        self.ctx.run(raw, |ctx| self.app.show(ctx))
    }

    fn reopen_at(&mut self, width: f32) {
        self.app = Studio::default();
        self.app = Studio::open_durable(self.profile.path()).unwrap();
        self.ctx = Context::default();
        self.width = width;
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

fn choose_theme(window: &mut Window, label: &str) {
    let output = window.click(pos2(28.0, 744.0));
    let target = text_position(&output, label).expect("actual appearance option");
    window.click(target);
}

fn wait_preferences(
    window: &mut Window,
    db: &Store,
    theme: DesktopTheme,
    points: u16,
) -> DesktopPreferences {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        window.frame(vec![], Some(Theme::Light));
        let settings = db.desktop_preferences().unwrap();
        if settings.theme == theme && settings.sidebar_width.points() == points {
            window.frame(vec![], Some(Theme::Light));
            return settings;
        }
        assert!(
            Instant::now() < deadline,
            "settings never saved: {settings:?}"
        );
        thread::sleep(Duration::from_millis(6));
    }
}

#[test]
fn appearance_and_splitter_restore_after_pointer_keyboard_and_clamp() {
    let mut window = Window::new(1280.0);
    let db = Store::open(window.profile.path()).unwrap();
    choose_theme(&mut window, "Dark");
    let first = wait_preferences(&mut window, &db, DesktopTheme::Dark, 336);

    let start = pos2(RAIL + DEFAULT_SIDEBAR + 2.0, 300.0);
    window.frame(vec![Event::PointerMoved(start)], Some(Theme::Dark));
    window.pointer(start, true);
    for dx in [28.0, 55.0, 71.0] {
        window.frame(
            vec![Event::PointerMoved(start + vec2(dx, 0.0))],
            Some(Theme::Light),
        );
    }
    assert!(window.app.desktop.dragging);
    thread::sleep(Duration::from_millis(265));
    window.frame(vec![], Some(Theme::Light));
    assert_eq!(db.desktop_preferences().unwrap(), first);
    window.pointer(start + vec2(71.0, 0.0), false);
    let saved = wait_preferences(&mut window, &db, DesktopTheme::Dark, 407);
    assert_eq!(saved.version.revision(), first.version.revision() + 1);
    window.key(Key::ArrowRight);
    let keyboard = wait_preferences(&mut window, &db, DesktopTheme::Dark, 415);
    assert_eq!(keyboard.version.revision(), saved.version.revision() + 1);

    window.reopen_at(920.0);
    window.frame(vec![], Some(Theme::Light));
    assert_eq!(window.app.desktop.width, 415.0);
    assert!(window.app.model.dark);
    window.width = 1920.0;
    window.frame(vec![], Some(Theme::Light));
    assert_eq!(window.app.desktop.width, 415.0);
    assert_eq!(db.desktop_preferences().unwrap(), keyboard);
    assert!(!window.profile.path().join("state.json").exists());

    choose_theme(&mut window, "System");
    wait_preferences(&mut window, &db, DesktopTheme::System, 415);
    window.reopen_at(1280.0);
    window.frame(vec![], Some(Theme::Dark));
    assert!(window.app.model.dark);
    window.frame(vec![], Some(Theme::Light));
    assert!(!window.app.model.dark);
    assert_eq!(window.app.desktop.width, 415.0);

    let independent = Window::new(1280.0);
    assert_eq!(independent.app.desktop.theme, ThemeChoice::System);
    assert_eq!(independent.app.desktop.width, DEFAULT_SIDEBAR);
}

#[test]
fn studio_appearance_cas_leaves_newer_unrelated_width_and_requires_review() {
    let mut window = Window::new(1280.0);
    let mut db = Store::open(window.profile.path()).unwrap();
    let first = db.desktop_preferences().unwrap();
    let DesktopPreferenceOutcome::Applied(external) = db
        .update_desktop_preferences(
            first.version,
            DesktopPreferenceChange {
                theme: Some(DesktopTheme::Light),
                sidebar_width: Some(SidebarWidth::new(410).unwrap()),
            },
        )
        .unwrap()
    else {
        panic!("expected fixture update");
    };
    choose_theme(&mut window, "Dark");

    let until = Instant::now() + Duration::from_secs(3);
    let keep = loop {
        let frame = window.frame(vec![], Some(Theme::Light));
        if let Some(keep) = text_position(&frame, "Keep my settings") {
            break keep;
        }
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(6));
    };
    assert_eq!(db.desktop_preferences().unwrap(), external);
    assert_eq!(window.app.desktop.theme, ThemeChoice::Dark);
    assert_eq!(window.app.desktop.width, 410.0);
    let settled = window.frame(vec![Event::PointerMoved(keep)], Some(Theme::Light));
    window.click(text_position(&settled, "Keep my settings").unwrap());
    let confirmed = wait_preferences(&mut window, &db, DesktopTheme::Dark, 410);
    assert_eq!(
        confirmed.version.revision(),
        external.version.revision() + 1
    );

    let DesktopPreferenceOutcome::Applied(newer) = db
        .update_desktop_preferences(
            confirmed.version,
            DesktopPreferenceChange {
                theme: None,
                sidebar_width: Some(SidebarWidth::new(430).unwrap()),
            },
        )
        .unwrap()
    else {
        panic!("expected fixture update");
    };
    choose_theme(&mut window, "System");
    let until = Instant::now() + Duration::from_secs(3);
    let saved = loop {
        let frame = window.frame(vec![], Some(Theme::Light));
        if let Some(saved) = text_position(&frame, "Use saved settings") {
            break saved;
        }
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(6));
    };
    let settled = window.frame(vec![Event::PointerMoved(saved)], Some(Theme::Light));
    window.click(text_position(&settled, "Use saved settings").unwrap());
    assert_eq!(window.app.desktop.theme, ThemeChoice::Dark);
    assert_eq!(window.app.desktop.width, 430.0);
    assert_eq!(db.desktop_preferences().unwrap(), newer);
}

#[test]
fn close_waits_for_pending_splitter_save_without_writing_on_render_thread() {
    let mut window = Window::new(1280.0);
    let db = Store::open(window.profile.path()).unwrap();
    let initial = db.desktop_preferences().unwrap();
    let lock =
        rusqlite::Connection::open(window.profile.path().join("wasabi-backend.sqlite3")).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    window.click(pos2(RAIL + DEFAULT_SIDEBAR + 1.0, 300.0));
    window.key(Key::ArrowRight);
    let output = window.close_frame();
    assert!(
        output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::CancelClose)
    );
    assert_eq!(db.desktop_preferences().unwrap(), initial);
    lock.execute_batch("ROLLBACK").unwrap();
    let saved = wait_preferences(&mut window, &db, DesktopTheme::System, 344);
    let output = window.close_frame();
    assert!(
        !output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::CancelClose)
    );
    window.reopen_at(1280.0);
    assert_eq!(window.app.desktop.width, 344.0);
    assert_eq!(db.desktop_preferences().unwrap(), saved);
}
