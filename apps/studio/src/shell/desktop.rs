//! Compact desktop chrome for SQLite mode. The rail exposes only actions
//! that work, and the adjustable splitter never changes chat identity.
use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, ColorImage, Context, CursorIcon, FontData, FontDefinitions, FontFamily,
    FontId, Id, Key, Modifiers, Rect, Response, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Ui, WidgetInfo, WidgetType, pos2, vec2,
};

use super::{Palette, brand};

pub(super) mod preferences;
#[cfg(target_os = "linux")]
mod startup_chat;

pub(super) const RAIL: f32 = 56.0;
pub(super) const DEFAULT_SIDEBAR: f32 = 336.0;
const MIN_SIDEBAR: f32 = 270.0;
const MAX_SIDEBAR: f32 = 460.0;
const MIN_CHAT: f32 = 510.0;
const MAX_READING_WIDTH: f32 = 1040.0;
const SPLITTER: &str = "desktop-sidebar-splitter";
const SEMIBOLD: &str = "studio-inter-semibold";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    fn preference(self) -> egui::ThemePreference {
        match self {
            Self::System => egui::ThemePreference::System,
            Self::Light => egui::ThemePreference::Light,
            Self::Dark => egui::ThemePreference::Dark,
        }
    }

    fn dark(self, ctx: &Context) -> bool {
        match self {
            Self::System => ctx.system_theme() == Some(egui::Theme::Dark),
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

struct Icons {
    chats: TextureHandle,
    starred: TextureHandle,
    system: TextureHandle,
    light: TextureHandle,
    dark: TextureHandle,
    brand: TextureHandle,
}

impl Icons {
    fn new(ctx: &Context) -> Self {
        let load = |name, bytes| {
            ctx.load_texture(
                name,
                ColorImage::from_rgba_unmultiplied([48, 48], bytes),
                TextureOptions::LINEAR,
            )
        };
        Self {
            chats: load(
                "studio-chats",
                include_bytes!("../../assets/ui/icons/messages-square.rgba"),
            ),
            starred: load(
                "studio-starred",
                include_bytes!("../../assets/ui/icons/star.rgba"),
            ),
            system: load(
                "studio-system",
                include_bytes!("../../assets/ui/icons/monitor.rgba"),
            ),
            light: load(
                "studio-light",
                include_bytes!("../../assets/ui/icons/sun.rgba"),
            ),
            dark: load(
                "studio-dark",
                include_bytes!("../../assets/ui/icons/moon.rgba"),
            ),
            brand: ctx.load_texture(
                "studio-lettermark",
                ColorImage::from(brand::icon()),
                TextureOptions::LINEAR,
            ),
        }
    }

    fn appearance(&self, choice: ThemeChoice) -> &TextureHandle {
        match choice {
            ThemeChoice::System => &self.system,
            ThemeChoice::Light => &self.light,
            ThemeChoice::Dark => &self.dark,
        }
    }
}

pub(super) enum RailNav {
    Chats,
    Starred,
}

pub(super) struct Desktop {
    pub(super) theme: ThemeChoice,
    applied: Option<ThemeChoice>,
    fonts_ready: bool,
    width: f32,
    drag_offset: f32,
    pub(super) dragging: bool,
    icons: Option<Icons>,
    #[cfg(target_os = "linux")]
    pub(super) startup_chat: startup_chat::StartupChat,
}

impl Default for Desktop {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::System,
            applied: None,
            fonts_ready: false,
            width: DEFAULT_SIDEBAR,
            drag_offset: 0.0,
            dragging: false,
            icons: None,
            #[cfg(target_os = "linux")]
            startup_chat: startup_chat::StartupChat::default(),
        }
    }
}

// Limit the rendered width, not the preference. A wide choice on a small
// window should take effect in full when there is room again.
fn sidebar_limit(window_width: f32) -> f32 {
    (window_width - RAIL - 1.0 - MIN_CHAT).clamp(MIN_SIDEBAR, MAX_SIDEBAR)
}

impl Desktop {
    pub(super) fn sync_theme(&mut self, ctx: &Context) -> bool {
        if !self.fonts_ready {
            install_fonts(ctx);
            self.fonts_ready = true;
            ctx.request_repaint();
        }
        if self.applied != Some(self.theme) {
            ctx.set_theme(self.theme.preference());
            self.applied = Some(self.theme);
        }
        self.theme.dark(ctx)
    }

    pub(super) fn sidebar_rects(
        &mut self,
        ui: &Ui,
        screen: Rect,
        p: Palette,
        interactive: bool,
    ) -> (Rect, Rect) {
        let left = screen.left() + RAIL;
        let upper = sidebar_limit(screen.width());
        let width = self.width.clamp(MIN_SIDEBAR, upper);
        let boundary = left + width;
        let target = Rect::from_min_max(
            pos2(boundary - 5.0, screen.top()),
            pos2(boundary + 5.0, screen.bottom()),
        );
        let mut highlight = false;
        self.dragging = false;
        if interactive {
            let response = ui
                .interact(target, Id::new(SPLITTER), Sense::click_and_drag())
                .on_hover_cursor(CursorIcon::ResizeHorizontal)
                .on_hover_text("Resize chats sidebar · Double-click to reset\n←/→ adjusts · Home/End sets limits");
            response.widget_info(|| WidgetInfo::slider(true, width.into(), "Resize chats sidebar"));
            self.dragging = response.dragged();
            if response.drag_started() {
                self.drag_offset = ui
                    .input(|input| input.pointer.press_origin())
                    .map_or(0.0, |origin| origin.x - boundary);
                response.request_focus();
            }
            if (response.dragged() || response.drag_stopped())
                && let Some(pointer) = response.interact_pointer_pos()
            {
                self.width = (pointer.x - left - self.drag_offset).clamp(MIN_SIDEBAR, upper);
            }
            if response.clicked() {
                response.request_focus();
            }
            if response.double_clicked() {
                self.width = DEFAULT_SIDEBAR;
                ui.ctx().request_repaint();
            } else if response.has_focus() {
                let adjusted = ui.input_mut(|input| {
                    let modifiers = if input.modifiers.shift {
                        Modifiers::SHIFT
                    } else {
                        Modifiers::NONE
                    };
                    let step = if modifiers.shift { 32.0 } else { 8.0 };
                    if input.consume_key(modifiers, Key::Home) {
                        Some(MIN_SIDEBAR)
                    } else if input.consume_key(modifiers, Key::End) {
                        Some(upper)
                    } else if input.consume_key(modifiers, Key::ArrowLeft) {
                        Some(width - step)
                    } else if input.consume_key(modifiers, Key::ArrowRight) {
                        Some(width + step)
                    } else {
                        None
                    }
                });
                if let Some(next) = adjusted {
                    self.width = next.clamp(MIN_SIDEBAR, upper);
                }
            }
            highlight = response.hovered() || response.has_focus() || response.dragged();
        }
        let boundary = left + self.width.clamp(MIN_SIDEBAR, upper);
        let sidebar = Rect::from_min_max(pos2(left, screen.top()), pos2(boundary, screen.bottom()));
        let chat = Rect::from_min_max(pos2(boundary + 1.0, screen.top()), screen.max);
        let separator = if highlight { p.accent } else { p.stroke };
        let thickness = if highlight { 2.0 } else { 1.0 };
        ui.painter().rect_filled(
            Rect::from_min_max(
                pos2(boundary - (thickness - 1.0), screen.top()),
                pos2(boundary + 1.0, screen.bottom()),
            ),
            0,
            separator,
        );
        (sidebar, chat)
    }

    fn width_menu(&mut self, ui: &mut Ui, p: Palette, limit: Option<f32>) {
        let mut preferred = self.width.round() as u16;
        ui.separator();
        ui.label(
            egui::RichText::new("Chat list width")
                .size(12.5)
                .color(p.muted),
        );
        for (label, points) in [
            ("Compact", MIN_SIDEBAR),
            ("Default", DEFAULT_SIDEBAR),
            ("Wide", MAX_SIDEBAR),
        ] {
            let option = if let Some(limit) = limit.filter(|limit| points > limit.round()) {
                format!("{label} · {points:.0} pt ({limit:.0} here)")
            } else {
                format!("{label} · {points:.0} pt")
            };
            if ui
                .selectable_value(&mut preferred, points as u16, option)
                .changed()
            {
                // The normal preferences worker saves this just like a drag.
                self.width = points;
                ui.ctx().request_repaint();
            }
        }
        let details = if let Some(limit) = limit {
            let shown = self.width.clamp(MIN_SIDEBAR, limit).round() as u16;
            if shown < preferred {
                format!("Showing {shown} of {preferred} pt to fit")
            } else {
                format!("{shown} pt · Drag divider to adjust")
            }
        } else {
            format!("{preferred} pt preferred for the wide layout")
        };
        ui.label(egui::RichText::new(details).size(12.0).color(p.muted));
    }

    /// Both destinations are functional SQLite views.
    pub(super) fn rail(
        &mut self,
        ui: &Ui,
        rect: Rect,
        p: Palette,
        dark: bool,
        starred: bool,
        interactive: bool,
    ) -> (Option<RailNav>, Option<ThemeChoice>) {
        let icons = self.icons.get_or_insert_with(|| Icons::new(ui.ctx()));
        let background = if dark {
            Color32::from_rgb(25, 31, 30)
        } else {
            Color32::from_rgb(245, 247, 246)
        };
        ui.painter().rect_filled(rect, 0, background);
        ui.painter().vline(
            rect.right() - 0.5,
            rect.y_range(),
            Stroke::new(1.0_f32, p.stroke),
        );
        let x = rect.center().x;
        image(
            ui,
            &icons.brand,
            pos2(x, rect.top() + 34.0),
            27.0,
            Color32::WHITE,
        );

        let chats = icon_button(
            ui,
            Id::new("desktop-chats"),
            pos2(x, rect.top() + 92.0),
            "Chats · Focus search",
            &icons.chats,
            p,
            !starred,
            interactive,
        );
        let stars = icon_button(
            ui,
            Id::new("desktop-starred"),
            pos2(x, rect.top() + 138.0),
            "Starred",
            &icons.starred,
            p,
            starred,
            interactive,
        );
        let theme = icon_button(
            ui,
            Id::new("desktop-appearance"),
            pos2(x, rect.bottom() - 29.0),
            "Appearance",
            icons.appearance(self.theme),
            p,
            false,
            interactive,
        );
        let selection = self.appearance_menu(
            ui,
            p,
            &theme,
            interactive,
            Some(sidebar_limit(ui.available_rect_before_wrap().width())),
        );
        let route = if stars.clicked() {
            Some(RailNav::Starred)
        } else if chats.clicked() {
            Some(RailNav::Chats)
        } else {
            None
        };
        (route, selection)
    }

    pub(super) fn compact_appearance(&mut self, ui: &mut Ui, p: Palette, interactive: bool) {
        let button = ui.add_enabled(interactive, history_button("Appearance", p));
        if interactive && button.has_focus() {
            // The fixed history-button colors hide egui's focus styling.
            ui.painter().rect_stroke(
                button.rect,
                8,
                Stroke::new(1.4_f32, p.accent),
                StrokeKind::Inside,
            );
        }
        if let Some(choice) = self.appearance_menu(ui, p, &button, interactive, None) {
            self.theme = choice;
        }
    }

    fn appearance_menu(
        &mut self,
        ui: &Ui,
        p: Palette,
        anchor: &Response,
        interactive: bool,
        sidebar_limit: Option<f32>,
    ) -> Option<ThemeChoice> {
        let popup = Id::new("desktop-appearance-menu");
        if anchor.clicked() {
            ui.memory_mut(|memory| memory.toggle_popup(popup));
        }
        let mut selection = self.theme;
        if interactive {
            // Open above either the rail icon or the compact footer button.
            egui::popup_above_or_below_widget(
                ui,
                popup,
                anchor,
                egui::AboveOrBelow::Above,
                egui::PopupCloseBehavior::CloseOnClick,
                |ui| {
                    ui.set_min_width(188.0);
                    ui.label(egui::RichText::new("Appearance").size(12.5).color(p.muted));
                    ui.add_space(3.0);
                    for choice in ThemeChoice::ALL {
                        let response = ui.selectable_value(&mut selection, choice, choice.label());
                        if response.changed() {
                            ui.ctx().request_repaint();
                        }
                    }
                    self.width_menu(ui, p, sidebar_limit);
                    interface_scale_menu(ui, p);
                    let mut reduce_motion = motion_baseline(ui.ctx()).is_some();
                    if ui
                        .checkbox(&mut reduce_motion, "Reduce motion (this session)")
                        .on_hover_text("Skip smooth chat-list jumps and short widget animations.")
                        .changed()
                    {
                        set_reduced_motion(ui.ctx(), reduce_motion);
                    }
                    ui.separator();
                    let customized = selection != ThemeChoice::System
                        || self.width != DEFAULT_SIDEBAR
                        || ui.ctx().zoom_factor() != 1.0
                        || reduce_motion;
                    if ui
                        .add_enabled(customized, egui::Button::new("Restore appearance defaults"))
                        .on_hover_text(
                            "System theme · Default chat list width · 100% scale · Normal motion",
                        )
                        .clicked()
                    {
                        // The normal desktop sync sees both persisted edits
                        // together. Other workspace preferences are untouched.
                        selection = ThemeChoice::System;
                        self.width = DEFAULT_SIDEBAR;
                        ui.ctx().set_zoom_factor(1.0);
                        set_reduced_motion(ui.ctx(), false);
                        ui.ctx().request_repaint();
                    }
                    #[cfg(target_os = "linux")]
                    self.startup_chat.appearance_menu(ui);
                },
            );
        }
        (selection != self.theme).then_some(selection)
    }
}

// Scale the whole interface, preserving egui's native DPI multiplier and
// keyboard shortcuts. This app does not persist egui's zoom state.
fn interface_scale_menu(ui: &mut Ui, p: Palette) {
    const MENU_MIN: u16 = 80;
    const MENU_MAX: u16 = 120;
    const STEP: u16 = 10;

    let current = ui.ctx().zoom_factor();
    let percent = (current * 100.0).round() as u16;
    let smaller = percent.saturating_sub(STEP).clamp(MENU_MIN, MENU_MAX);
    let larger = percent.saturating_add(STEP).clamp(MENU_MIN, MENU_MAX);

    ui.separator();
    ui.label(
        egui::RichText::new(format!("Interface scale · {percent}%"))
            .size(12.5)
            .color(p.muted),
    );
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(smaller < percent, egui::Button::new("Smaller"))
            .clicked()
        {
            ui.ctx().set_zoom_factor(f32::from(smaller) / 100.0);
        }
        if ui
            .add_enabled(larger > percent, egui::Button::new("Larger"))
            .clicked()
        {
            ui.ctx().set_zoom_factor(f32::from(larger) / 100.0);
        }
        if ui
            .add_enabled(current != 1.0, egui::Button::new("Reset"))
            .on_hover_text("Reset interface scale to 100%")
            .clicked()
        {
            ui.ctx().set_zoom_factor(1.0);
        }
    });
    ui.label(
        egui::RichText::new("This session only")
            .size(12.0)
            .color(p.muted),
    );
}

// Keep original timings per theme in this window's temporary egui data.
// Changing theme or switching layout must not silently restore motion.
#[derive(Clone, Copy)]
struct MotionTiming {
    widgets: f32,
    scroll: egui::style::ScrollAnimation,
}

const MOTION_THEMES: [egui::Theme; 2] = [egui::Theme::Light, egui::Theme::Dark];
const MOTION_BASELINE: &str = "desktop-reduced-motion-baseline";

fn motion_baseline(ctx: &Context) -> Option<[MotionTiming; 2]> {
    ctx.data(|data| data.get_temp(Id::new(MOTION_BASELINE)))
}

fn set_reduced_motion(ctx: &Context, enabled: bool) {
    let id = Id::new(MOTION_BASELINE);
    match (enabled, motion_baseline(ctx)) {
        (true, None) => {
            let previous = MOTION_THEMES.map(|theme| {
                let style = ctx.style_of(theme);
                MotionTiming {
                    widgets: style.animation_time,
                    scroll: style.scroll_animation,
                }
            });
            ctx.data_mut(|data| data.insert_temp(id, previous));
            ctx.all_styles_mut(|style| {
                style.animation_time = 0.0;
                style.scroll_animation = egui::style::ScrollAnimation::none();
            });
            ctx.clear_animations();
        }
        (false, Some(previous)) => {
            ctx.data_mut(|data| data.remove::<[MotionTiming; 2]>(id));
            for (theme, timing) in MOTION_THEMES.into_iter().zip(previous) {
                ctx.style_mut_of(theme, |style| {
                    style.animation_time = timing.widgets;
                    style.scroll_animation = timing.scroll;
                });
            }
        }
        _ => return,
    }
    ctx.request_repaint();
}

pub(super) fn reading_lane(rect: Rect) -> Rect {
    Rect::from_center_size(
        rect.center(),
        vec2(rect.width().min(MAX_READING_WIDTH), rect.height()),
    )
}

pub(super) fn history_button(label: &'static str, p: Palette) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(label).size(12.5).color(p.ink))
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.stroke))
        .corner_radius(8)
        .min_size(vec2(0.0, 26.0))
}

pub(crate) fn semibold_font(ui: &Ui, size: f32) -> FontId {
    // set_fonts takes effect on the next egui pass, including first launch.
    let family = FontFamily::Name(SEMIBOLD.into());
    let family = if ui.fonts(|fonts| fonts.families().contains(&family)) {
        family
    } else {
        FontFamily::Proportional
    };
    FontId::new(size, family)
}

pub(super) fn header(ui: &Ui, p: Palette, title: &'static str) {
    let rect = ui.max_rect();
    ui.painter().text(
        rect.left_center() + vec2(20.0, 0.0),
        Align2::LEFT_CENTER,
        title,
        semibold_font(ui, 22.0),
        p.ink,
    );
}

fn image(ui: &Ui, texture: &TextureHandle, center: egui::Pos2, size: f32, tint: Color32) {
    ui.painter().image(
        texture.id(),
        Rect::from_center_size(center, vec2(size, size)),
        Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)),
        tint,
    );
}

#[allow(clippy::too_many_arguments)]
fn icon_button(
    ui: &Ui,
    id: Id,
    center: egui::Pos2,
    label: &'static str,
    icon: &TextureHandle,
    p: Palette,
    active: bool,
    interactive: bool,
) -> Response {
    let rect = Rect::from_center_size(center, vec2(38.0, 38.0));
    let sense = if interactive {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, id, sense).on_hover_text(label);
    response.widget_info(|| WidgetInfo::selected(WidgetType::Button, interactive, active, label));
    let painter = ui.painter();
    if active || response.hovered() {
        painter.rect_filled(rect, 10, if active { p.tint } else { p.hover });
    }
    if response.has_focus() {
        painter.rect_stroke(rect, 10, Stroke::new(1.4_f32, p.accent), StrokeKind::Inside);
    }
    image(
        ui,
        icon,
        center,
        19.0,
        if active { p.accent } else { p.muted },
    );
    response
}

fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let regular = "studio-inter";
    fonts.font_data.insert(
        regular.into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/ui/fonts/Inter-Regular.ttf"
        ))),
    );
    fonts.font_data.insert(
        SEMIBOLD.into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/ui/fonts/Inter-SemiBold.ttf"
        ))),
    );
    let fallback = fonts.families.entry(FontFamily::Proportional).or_default();
    let mut strong = fallback.clone();
    strong.insert(0, SEMIBOLD.into());
    fallback.insert(0, regular.into());
    fonts
        .families
        .insert(FontFamily::Name(SEMIBOLD.into()), strong);
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests;
