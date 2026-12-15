//! Explicit viewer for one saved PNG. The thumbnail stays available while
//! the expanded read is pending, and is the fallback if that read fails.
//! The file is never reopened on the render thread.

use std::time::Duration;

use eframe::egui::{
    self, Align, Context, Id, Key, Modifiers, RichText, Stroke, TextureHandle, Ui, Vec2, vec2,
};
use wasabi_backend::{
    application::{Error, ImageTicket, LocalApplication},
    image_preview::{ImagePreview, OrientationStatus, PreviewSize},
};

use super::media::{UNAVAILABLE, texture};
use crate::shell::Palette;

const MODAL: &str = "durable-saved-png-viewer";
const EXPAND: &str = "Open expanded preview";
const BACK: &str = "Back to preview";
const EXPANDED_UNAVAILABLE: &str =
    "Couldn't load the expanded PNG. Showing the previously verified preview.";

type Pixels = ImageTicket<Option<ImagePreview>>;

struct Raster {
    texture: TextureHandle,
    orientation: OrientationStatus,
}

enum Thumbnail {
    Loading(Pixels),
    Ready(Raster),
    Unavailable,
}

enum Expansion {
    Loading(Pixels),
    Ready(Raster),
}

#[derive(Clone, Copy)]
enum Action {
    None,
    Back,
    Expand,
}

pub(super) struct Viewer {
    chat: u64,
    message: u64,
    thumbnail: Thumbnail,
    expanded: Option<Expansion>,
    notice: Option<&'static str>,
    focus_expand: bool,
    focus_back: bool,
    return_focus: Option<Id>,
}

fn upload(ctx: &Context, data: &ImagePreview) -> Option<Raster> {
    let (width, height) = data.dimensions();
    if width.max(height) as usize > ctx.input(|input| input.max_texture_side) {
        return None;
    }
    Some(Raster {
        texture: texture(ctx, data),
        orientation: data.orientation(),
    })
}

// Fit in logical points without stretching aspect or displaying more than
// one physical pixel per decoded pixel, including on HiDPI displays.
fn fit(pixels: Vec2, available: Vec2, density: f32) -> Vec2 {
    let intrinsic = pixels / density;
    intrinsic
        * (available.x / intrinsic.x)
            .min(available.y / intrinsic.y)
            .min(1.)
}

fn draw_image(ui: &mut Ui, raster: &Raster, available: Vec2) {
    let size = fit(
        raster.texture.size_vec2(),
        available,
        ui.ctx().pixels_per_point(),
    );
    ui.add(
        egui::Image::new((raster.texture.id(), size))
            .alt_text("Verified local PNG preview; no delivery"),
    );
}

fn expanded_error(error: &Error) -> &'static str {
    if matches!(error, Error::QueueFull | Error::ImageBusy) {
        "The local image worker is busy. The previously verified preview is still open."
    } else {
        EXPANDED_UNAVAILABLE
    }
}

impl Viewer {
    pub(super) fn open(ctx: &Context, app: &LocalApplication, chat: u64, message: u64) -> Self {
        Self {
            chat,
            message,
            thumbnail: match app.thumbnail_image(chat as i64, message as i64) {
                Ok(ticket) => Thumbnail::Loading(ticket),
                Err(_) => Thumbnail::Unavailable,
            },
            expanded: None,
            notice: None,
            focus_expand: false,
            focus_back: false,
            return_focus: ctx.memory(|memory| memory.focused()),
        }
    }

    pub(super) fn chat(&self) -> u64 {
        self.chat
    }

    fn expand(&mut self, ctx: &Context, app: &LocalApplication) {
        if self.expanded.is_some() || !matches!(self.thumbnail, Thumbnail::Ready(_)) {
            return;
        }
        self.notice = None;
        match app.preview_image(self.chat as i64, self.message as i64, PreviewSize::Expanded) {
            Ok(ticket) => {
                self.expanded = Some(Expansion::Loading(ticket));
                self.focus_back = true;
            }
            Err(error) => {
                self.notice = Some(expanded_error(&error));
                self.focus_expand = true;
            }
        }
        ctx.request_repaint();
    }

    fn back(&mut self, ctx: &Context) -> bool {
        if self.expanded.take().is_none() {
            if let Some(anchor) = self.return_focus {
                ctx.memory_mut(|memory| memory.request_focus(anchor));
            }
            ctx.request_repaint();
            return false;
        }
        self.focus_expand = true;
        ctx.request_repaint();
        true
    }

    fn poll(&mut self, ctx: &Context) {
        if let Thumbnail::Loading(ticket) = &mut self.thumbnail {
            match ticket.poll() {
                None => ctx.request_repaint_after(Duration::from_millis(24)),
                Some(result) => {
                    self.thumbnail = result
                        .ok()
                        .flatten()
                        .and_then(|data| upload(ctx, &data))
                        .map_or(Thumbnail::Unavailable, Thumbnail::Ready);
                    self.focus_expand = matches!(self.thumbnail, Thumbnail::Ready(_));
                    ctx.request_repaint();
                }
            }
        }
        if let Some(Expansion::Loading(ticket)) = &mut self.expanded {
            match ticket.poll() {
                None => ctx.request_repaint_after(Duration::from_millis(24)),
                Some(result) => {
                    match result {
                        Ok(Some(data)) => {
                            self.expanded = upload(ctx, &data).map(Expansion::Ready);
                            if self.expanded.is_none() {
                                self.notice = Some(
                                    "The expanded PNG exceeds this display’s texture limit. The previous preview is still open.",
                                );
                            }
                        }
                        Err(error) => {
                            self.expanded = None;
                            self.notice = Some(expanded_error(&error));
                        }
                        Ok(None) => {
                            self.expanded = None;
                            self.notice = Some(EXPANDED_UNAVAILABLE);
                        }
                    }
                    self.focus_expand = self.expanded.is_none();
                    ctx.request_repaint();
                }
            }
        }
    }

    /// False closes this viewer, returning to its caller (timeline or gallery).
    /// Observe Back/Escape before polling a ticket so a late raster is not
    /// uploaded after the user has chosen to leave.
    pub(super) fn show(
        &mut self,
        ctx: &Context,
        app: &LocalApplication,
        p: Palette,
        from_gallery: bool,
    ) -> bool {
        if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            return self.back(ctx);
        }
        let mut action = Action::None;
        let frame = egui::Frame::popup(&ctx.style())
            .fill(p.surface)
            .stroke(Stroke::new(1.0_f32, p.stroke))
            .corner_radius(12)
            .inner_margin(18);
        egui::Modal::new(Id::new(MODAL))
            .frame(frame)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.;
                action = if self.expanded.is_some() {
                    self.show_expanded(ui, p)
                } else {
                    self.show_thumbnail(ui, p, from_gallery)
                };
            });
        match action {
            Action::None => self.poll(ctx),
            Action::Expand => self.expand(ctx, app),
            Action::Back => return self.back(ctx),
        }
        true
    }

    fn show_thumbnail(&mut self, ui: &mut Ui, p: Palette, from_gallery: bool) -> Action {
        let width = (ui.ctx().screen_rect().width() - 66.).clamp(244., 400.);
        ui.set_width(width);
        let title = if from_gallery {
            "Saved PNG preview"
        } else {
            "Queued PNG"
        };
        ui.label(RichText::new(title).color(p.ink).size(19.).strong());
        ui.label(
            RichText::new("Local preview only · No delivery")
                .color(p.muted)
                .size(12.),
        );
        if from_gallery {
            ui.label(
                RichText::new(format!("Message #{}", self.message))
                    .color(p.muted)
                    .size(12.),
            );
        }
        match &self.thumbnail {
            Thumbnail::Loading(_) => {
                ui.label("Checking the saved PNG…");
            }
            Thumbnail::Ready(raster) => draw_image(ui, raster, vec2(width, 240.)),
            Thumbnail::Unavailable => {
                ui.label(UNAVAILABLE);
            }
        }
        if let Some(notice) = self.notice {
            ui.label(RichText::new(notice).color(p.ink).size(13.));
        }
        let mut action = Action::None;
        ui.with_layout(
            egui::Layout::right_to_left(Align::Center).with_main_wrap(true),
            |ui| {
                let button = if from_gallery {
                    "Back to saved PNGs"
                } else if matches!(self.thumbnail, Thumbnail::Loading(_)) {
                    "Cancel"
                } else {
                    "Close"
                };
                if ui
                    .add(egui::Button::new(button).min_size(vec2(70., 34.)))
                    .clicked()
                {
                    action = Action::Back;
                }
                if matches!(self.thumbnail, Thumbnail::Ready(_)) {
                    let expand = ui
                        .push_id("expand", |ui| {
                            ui.add(
                                egui::Button::new(RichText::new(EXPAND).color(p.on_accent))
                                    .fill(p.accent)
                                    .min_size(vec2(140., 34.)),
                            )
                        })
                        .inner;
                    if std::mem::take(&mut self.focus_expand) {
                        expand.request_focus();
                    }
                    if expand.clicked() && matches!(action, Action::None) {
                        action = Action::Expand;
                    }
                }
            },
        );
        action
    }

    fn show_expanded(&mut self, ui: &mut Ui, p: Palette) -> Action {
        let screen = ui.ctx().screen_rect();
        let width = (screen.width() - 64.).clamp(240., 1280.);
        let height = (screen.height() - 170.).clamp(140., 1120.);
        ui.set_width(width);
        ui.label(
            RichText::new("Expanded PNG preview")
                .color(p.ink)
                .size(19.)
                .strong(),
        );
        let subtitle = if let Some(Expansion::Ready(raster)) = &self.expanded {
            let [w, h] = raster.texture.size();
            let orientation = if raster.orientation == OrientationStatus::Unresolved {
                " · Orientation unknown"
            } else {
                ""
            };
            format!("{w} × {h} px · This device only{orientation}")
        } else {
            "This device only".into()
        };
        ui.label(RichText::new(subtitle).color(p.muted).size(12.));
        let (stage, _) = ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
        if let Some(Expansion::Ready(raster)) = &self.expanded {
            let dims = fit(
                raster.texture.size_vec2(),
                stage.size(),
                ui.ctx().pixels_per_point(),
            );
            ui.put(
                egui::Rect::from_center_size(stage.center(), dims),
                egui::Image::new((raster.texture.id(), dims))
                    .alt_text("Verified expanded local PNG preview"),
            );
        } else {
            ui.put(
                stage,
                egui::Label::new(RichText::new("Preparing expanded preview…").color(p.muted)),
            );
        }
        let mut action = Action::None;
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            let response = ui
                .push_id("back", |ui| {
                    ui.add(egui::Button::new(BACK).min_size(vec2(128., 34.)))
                })
                .inner;
            if std::mem::take(&mut self.focus_back) {
                response.request_focus();
            }
            if response.clicked() {
                action = Action::Back;
            }
        });
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_fit_never_stretches_or_upsamples_even_with_hidpi() {
        for ppp in [1., 1.25, 2.] {
            for pixels in [vec2(1280., 640.), vec2(640., 1280.), vec2(52., 22.)] {
                for window in [vec2(248., 250.), vec2(1216., 630.), vec2(1280., 1020.)] {
                    let fitted = fit(pixels, window, ppp);
                    assert!(fitted.x <= window.x + 0.001 && fitted.y <= window.y + 0.001);
                    assert!(
                        fitted.x * ppp <= pixels.x + 0.001 && fitted.y * ppp <= pixels.y + 0.001
                    );
                    assert!((fitted.x / fitted.y - pixels.x / pixels.y).abs() < 0.00001);
                }
            }
        }
    }
}
