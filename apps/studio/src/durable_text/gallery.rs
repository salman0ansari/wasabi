//! Explicit, SQLite-only saved PNG browsing. This view holds one metadata
//! page; it does not request file bytes until a named row is opened.

use std::time::Duration;

use eframe::egui::{
    self, Align, Align2, Context, FontId, Id, Key, Modifiers, RichText, Sense, Stroke, StrokeKind,
    Ui, vec2,
};
use wasabi_backend::{
    MessageId,
    application::{Error, LocalApplication, Ticket},
    image_gallery::{ImageCursor, ImageEntry, ImagePage},
};

use crate::shell::Palette;

const PAGE: usize = 12;
pub(super) const ACTION: &str = "Saved PNGs";
const MODAL: &str = "durable-saved-pngs";

enum Load {
    Idle,
    Pending(Option<ImageCursor>, Ticket<ImagePage>),
    Failed(Option<ImageCursor>, &'static str),
}

pub(super) enum Intent {
    None,
    Close,
    Open(MessageId),
}

pub(super) struct Gallery {
    chat: u64,
    name: String,
    page: Option<ImagePage>,
    before: Option<ImageCursor>,
    load: Load,
    focus: Option<MessageId>,
}

impl Gallery {
    pub(super) fn open(app: &LocalApplication, chat: u64, name: &str) -> Self {
        let mut gallery = Self {
            chat,
            name: name.to_owned(),
            page: None,
            before: None,
            load: Load::Idle,
            focus: None,
        };
        gallery.submit(app, None);
        gallery
    }

    pub(super) fn chat(&self) -> u64 {
        self.chat
    }

    pub(super) fn selected_message(&self) -> Option<MessageId> {
        self.focus
    }

    fn failure(error: &Error) -> &'static str {
        match error {
            Error::QueueFull => "The local database is busy. Try again.",
            _ => "Couldn't read saved PNGs.",
        }
    }

    fn submit(&mut self, app: &LocalApplication, before: Option<ImageCursor>) {
        debug_assert!(!matches!(self.load, Load::Pending(..)));
        self.load = match app.image_page(self.chat as i64, before, PAGE) {
            Ok(ticket) => Load::Pending(before, ticket),
            Err(error) => Load::Failed(before, Self::failure(&error)),
        };
    }

    pub(super) fn poll(&mut self, ctx: &Context) {
        let Load::Pending(before, ticket) = &self.load else {
            return;
        };
        match ticket.poll() {
            None => ctx.request_repaint_after(Duration::from_millis(24)),
            Some(Err(error)) => {
                self.load = Load::Failed(*before, Self::failure(&error));
                ctx.request_repaint();
            }
            Some(Ok(page)) => {
                self.before = *before;
                self.focus = page.rows.first().map(|row| row.message);
                self.page = Some(page);
                self.load = Load::Idle;
                ctx.request_repaint();
            }
        }
    }

    pub(super) fn show(&mut self, ctx: &Context, app: &LocalApplication, p: Palette) -> Intent {
        let mut intent = Intent::None;
        let mut request = None;
        let close_key = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        if close_key {
            return Intent::Close;
        }
        let width = (ctx.screen_rect().width() - 68.).clamp(250., 462.);
        let viewport_height = ctx.screen_rect().height();
        let frame = egui::Frame::popup(&ctx.style())
            .fill(p.surface)
            .stroke(Stroke::new(1.0_f32, p.stroke))
            .corner_radius(12)
            .inner_margin(16);
        egui::Modal::new(Id::new(MODAL))
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 8.;
                ui.label(RichText::new(ACTION).size(19.).strong().color(p.ink));
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{} · This device only", self.name))
                            .size(12.)
                            .color(p.muted),
                    )
                    .truncate(),
                );
                ui.separator();

                let pending = matches!(self.load, Load::Pending(..));
                if let Some(page) = &self.page {
                    if page.rows.is_empty() {
                        let message = if page.next_before.is_some() {
                            "No saved PNGs in this part of the chat."
                        } else if self.before.is_some() {
                            "No more saved PNGs in this chat."
                        } else {
                            "No saved PNGs in this chat."
                        };
                        ui.label(RichText::new(message).color(p.ink));
                    } else {
                        let focus = self.focus.take();
                        ui.add_enabled_ui(!pending, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt((MODAL, self.chat, self.before.map(ImageCursor::message)))
                                .max_height((viewport_height * 0.55).clamp(132., 420.))
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for row in &page.rows {
                                        if open_row(ui, row, self.chat, focus, p) {
                                            intent = Intent::Open(row.message);
                                        }
                                    }
                                });
                        });
                    }
                }
                match self.load {
                    Load::Pending(..) => {
                        ui.label(RichText::new("Reading saved PNGs…").color(p.muted));
                    }
                    Load::Failed(_, reason) => {
                        ui.label(RichText::new(reason).color(p.ink));
                    }
                    Load::Idle => {
                        if let Some(page) = &self.page {
                            let note = if page.next_before.is_some() {
                                "Older messages remain to check."
                            } else if !page.rows.is_empty() {
                                "End of saved PNGs."
                            } else {
                                ""
                            };
                            if !note.is_empty() {
                                ui.label(RichText::new(note).size(12.).color(p.muted));
                            }
                        }
                    }
                }

                ui.with_layout(
                    egui::Layout::right_to_left(Align::Center).with_main_wrap(true),
                    |ui| {
                        if ui.button("Close saved PNGs").clicked() {
                            intent = Intent::Close;
                        }
                        match self.load {
                            Load::Failed(before, _) => {
                                if ui.button("Retry").clicked() {
                                    request = Some(before);
                                }
                            }
                            Load::Idle => {
                                if let Some(before) =
                                    self.page.as_ref().and_then(|page| page.next_before)
                                    && ui.button("Load older").clicked()
                                {
                                    request = Some(Some(before));
                                }
                            }
                            Load::Pending(..) => {}
                        }
                        if self.before.is_some()
                            && !pending
                            && ui.button("Back to newest").clicked()
                        {
                            request = Some(None);
                        }
                    },
                );
            });
        if let Intent::Open(message) = intent {
            self.focus = Some(message);
        }
        if matches!(intent, Intent::None)
            && let Some(before) = request
        {
            self.submit(app, before);
            ctx.request_repaint();
        }
        intent
    }
}

fn open_row(
    ui: &mut Ui,
    row: &ImageEntry,
    chat: u64,
    focus: Option<MessageId>,
    p: Palette,
) -> bool {
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width() - 5., 42.), Sense::hover());
    let label = format!("Open PNG #{}", row.message);
    let size = row.image.byte_size;
    let response = ui
        .interact(
            slot,
            ui.make_persistent_id((MODAL, chat, row.message)),
            Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            format!("{label}, {size} bytes"),
        )
    });
    if focus == Some(row.message) {
        response.request_focus();
        response.scroll_to_me(Some(Align::Center));
    }
    let active = response.hovered() || response.has_focus();
    ui.painter().rect(
        slot,
        8,
        if active { p.hover } else { p.surface },
        Stroke::new(
            1.0_f32,
            if response.has_focus() {
                p.accent
            } else {
                p.stroke
            },
        ),
        StrokeKind::Inside,
    );
    let icon = slot.left_center() + vec2(23., 0.);
    let frame = egui::Rect::from_center_size(icon, vec2(16., 14.));
    let pen = Stroke::new(1.35_f32, p.accent);
    ui.painter().rect_stroke(frame, 3, pen, StrokeKind::Inside);
    ui.painter()
        .circle_filled(icon + vec2(2.7, -2.8), 1.25, p.accent);
    ui.painter().add(egui::Shape::line(
        vec![
            icon + vec2(-6.0, 4.),
            icon + vec2(-2.0, -0.25),
            icon + vec2(3.5, 4.),
        ],
        pen,
    ));
    ui.painter().text(
        slot.left_center() + vec2(41., 0.),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.),
        p.ink,
    );
    let size_label = if size < 1024 {
        format!("{size} B")
    } else {
        format!("{:.1} KiB", size as f64 / 1024.)
    };
    ui.painter().text(
        slot.right_center() - vec2(12., 0.),
        Align2::RIGHT_CENTER,
        size_label,
        FontId::proportional(12.),
        p.muted,
    );
    response.clicked()
}
