//! The optional local PNG attachment surface. The native drop supplies one
//! explicit path; a background opener passes a checked File to the image
//! actor. Dropping, viewing and canceling never create an outbox row.

use std::{
    fs::File,
    path::{Component, Path, PathBuf},
    sync::mpsc::{Receiver, TryRecvError, sync_channel},
    thread,
};

use eframe::egui::{
    self, Align, ColorImage, Context, Id, Key, Modifiers, RichText, Stroke, TextureHandle,
    TextureOptions, vec2,
};
use rustix::fs::{CWD, FileType, Mode, OFlags, fstat, openat};
use wasabi_backend::{
    MessageId,
    application::{
        Error, ImageInput, ImageIntent, ImageTicket, LocalApplication, PreparedImage, Ticket,
    },
    attachments::MAX_ATTACHMENT_BYTES,
    image_preview::ImagePreview,
};

use super::{DurableText, gallery, media_viewer::Viewer, now_millis};
use crate::shell::Palette;

pub(super) const CACHE: &str = "attachments-v1";
const MODAL: &str = "durable-local-png";
const DROP_HINT: &str = "Drop a PNG into an open chat · 16 MiB max";
const INVALID: &str =
    "Couldn't use that PNG. Choose a regular, still PNG within the preview limits.";
pub(super) const UNAVAILABLE: &str = "The local PNG preview is unavailable.";

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

// Only recognize the exact, same-owner private cache directory. Do not
// enumerate its contents: the actor checks the addressed immutable object
// under a pinned cache fd on every staged/read operation.
pub(super) fn safe_cache_root(path: &Path, owner: u32) -> bool {
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return false;
    }
    let Ok(mut fd) = openat(CWD, "/", DIR_FLAGS, Mode::empty()) else {
        return false;
    };
    for part in parts {
        let Component::Normal(name) = part else {
            return false;
        };
        let Ok(child) = openat(&fd, name, DIR_FLAGS, Mode::empty()) else {
            return false;
        };
        fd = child;
    }
    fstat(&fd)
        .is_ok_and(|info| Mode::from_raw_mode(info.st_mode) == Mode::RWXU && info.st_uid == owner)
}

fn open_explicit_png(path: &Path) -> Result<File, &'static str> {
    let denied = "Couldn't open the dropped PNG as a regular file.";
    if !path.is_absolute()
        || !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return Err(
            "Drop one local PNG file. URLs, pasted data and other formats aren't accepted.",
        );
    }
    let mut parts = path.components().peekable();
    if parts.next() != Some(Component::RootDir) {
        return Err(denied);
    }
    let mut fd = openat(CWD, "/", DIR_FLAGS, Mode::empty()).map_err(|_| denied)?;
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(denied);
        };
        if parts.peek().is_none() {
            let input = openat(
                &fd,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(|_| denied)?;
            let file = fstat(&input).map_err(|_| denied)?;
            if FileType::from_raw_mode(file.st_mode) != FileType::RegularFile {
                return Err(denied);
            }
            if !(1..=MAX_ATTACHMENT_BYTES as i64).contains(&file.st_size) {
                return Err("The PNG must be nonempty and at most 16 MiB.");
            }
            return Ok(File::from(input));
        }
        fd = openat(&fd, name, DIR_FLAGS, Mode::empty()).map_err(|_| denied)?;
    }
    Err(denied)
}

struct Opening {
    received: Receiver<Result<File, &'static str>>,
    chat: u64,
    canceled: bool,
}

struct Ready {
    chat: u64,
    caption: String,
    image: PreparedImage,
    render: TextureHandle,
    request: Option<Outgoing>,
    note: Option<&'static str>,
    focus: bool,
}

struct Outgoing {
    key: String,
    caption: String,
    now_ms: i64,
}

enum Panel {
    Opening,
    Preparing(u64, ImageTicket<PreparedImage>),
    Ready(Ready),
    Saving(Ready, Ticket<MessageId>),
    Viewer(Viewer),
    Error(&'static str),
}

#[derive(Default)]
pub(super) struct Media {
    opening: Option<Opening>,
    panel: Option<Panel>,
    gallery: Option<gallery::Gallery>,
    active_chat: Option<u64>,
    sequence: u64,
}

pub(super) fn texture(ctx: &Context, preview: &ImagePreview) -> TextureHandle {
    let (w, h) = preview.dimensions();
    ctx.load_texture(
        "verified-local-png",
        ColorImage::from_rgba_unmultiplied([w as usize, h as usize], preview.rgba()),
        TextureOptions::LINEAR,
    )
}

fn show_image(ui: &mut egui::Ui, image: &TextureHandle, height: f32, width: f32) {
    let dims = image.size_vec2();
    let scale = (height / dims.y).min(width / dims.x).min(1.);
    ui.add(egui::Image::new((image.id(), dims * scale)).alt_text("Verified local PNG preview"));
}

fn queued_notice(error: &Error) -> &'static str {
    match error {
        Error::QueueFull => "The local queue is busy. Your caption was kept.",
        Error::Local(wasabi_backend::Error::Attachment(_)) => {
            "The saved PNG couldn't be verified. Cancel and drop it again."
        }
        _ => "Couldn't queue the PNG locally. Your caption was kept.",
    }
}

enum Outcome {
    None,
    Queued { chat: u64, id: u64 },
    Uncertain { chat: u64, key: String },
}

impl Media {
    fn open_drop(&mut self, chat: u64, path: PathBuf) {
        if self.opening.is_some() || self.panel.is_some() || self.gallery.is_some() {
            return;
        }
        let (sender, received) = sync_channel(1);
        match thread::Builder::new()
            .name("wasabi-drop-opener".into())
            .spawn(move || {
                let _ = sender.send(open_explicit_png(&path));
            }) {
            Ok(_) => {
                self.opening = Some(Opening {
                    received,
                    chat,
                    canceled: false,
                });
                self.panel = Some(Panel::Opening);
            }
            Err(_) => self.panel = Some(Panel::Error("Couldn't start the local file opener.")),
        }
    }

    fn accept_drop(&mut self, ctx: &Context, chat: u64) {
        // Only native dropped_file paths, never clipboard strings, inline
        // bytes or names. Taking the list also avoids double handling on a
        // layout retry. Scope is the visible chat at the moment of drop.
        let contains_drop = ctx.input(|input| !input.raw.dropped_files.is_empty());
        if !contains_drop {
            return;
        }
        let mut dropped = ctx.input_mut(|input| std::mem::take(&mut input.raw.dropped_files));
        if self.panel.is_some() || self.opening.is_some() || self.gallery.is_some() {
            return;
        }
        if dropped.len() == 1
            && let Some(path) = dropped.pop().and_then(|file| file.path)
        {
            self.open_drop(chat, path);
        } else {
            self.panel = Some(Panel::Error("Drop one local PNG file at a time."));
        }
        ctx.request_repaint();
    }

    fn request_view(&mut self, ctx: &Context, app: &LocalApplication, chat: u64, id: u64) {
        if self.panel.is_some() || self.opening.is_some() || self.active_chat != Some(chat) {
            return;
        }
        self.panel = Some(Panel::Viewer(Viewer::open(ctx, app, chat, id)));
    }

    fn poll(&mut self, ctx: &Context, app: &LocalApplication) -> Outcome {
        let opened = self
            .opening
            .as_ref()
            .and_then(|opening| match opening.received.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("The local file opener stopped.")),
            });
        if let Some(result) = opened {
            let opening = self.opening.take().expect("opener was polled");
            if !opening.canceled {
                self.panel = Some(match result {
                    Ok(file) => match app.prepare_png(ImageInput::File(file), MAX_ATTACHMENT_BYTES)
                    {
                        Ok(ticket) => Panel::Preparing(opening.chat, ticket),
                        Err(Error::ImageBusy) => Panel::Error(
                            "Another image check is finishing. Drop the PNG again in a moment.",
                        ),
                        Err(_) => Panel::Error(INVALID),
                    },
                    Err(explanation) => Panel::Error(explanation),
                });
            }
        }
        let Some(panel) = self.panel.take() else {
            if self.opening.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(24));
            }
            return Outcome::None;
        };
        self.panel = Some(match panel {
            Panel::Preparing(chat, mut ticket) => match ticket.poll() {
                None => Panel::Preparing(chat, ticket),
                Some(Ok(image)) => {
                    let render = texture(ctx, image.thumbnail());
                    Panel::Ready(Ready {
                        chat,
                        image,
                        render,
                        caption: String::new(),
                        request: None,
                        note: None,
                        focus: true,
                    })
                }
                Some(Err(_)) => Panel::Error(INVALID),
            },
            Panel::Saving(mut draft, ticket) => match ticket.poll() {
                None => Panel::Saving(draft, ticket),
                Some(Ok(id)) => {
                    return Outcome::Queued {
                        chat: draft.chat,
                        id: id as u64,
                    };
                }
                Some(Err(Error::WorkerClosed)) => {
                    let key = draft.request.take().expect("submitted request").key;
                    return Outcome::Uncertain {
                        chat: draft.chat,
                        key,
                    };
                }
                Some(Err(error)) => {
                    draft.note = Some(queued_notice(&error));
                    Panel::Ready(draft)
                }
            },
            other => other,
        });
        if matches!(
            self.panel,
            Some(Panel::Preparing(..) | Panel::Saving(..) | Panel::Opening)
        ) || self.opening.is_some()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(24));
        }
        Outcome::None
    }

    fn queue(&mut self, app: &LocalApplication, scope: u128, mut ready: Ready) -> Panel {
        let caption = ready.caption.trim();
        if !ready
            .request
            .as_ref()
            .is_some_and(|old| old.caption == caption)
        {
            let Some(sequence) = self.sequence.checked_add(1) else {
                ready.note = Some("Reopen the local preview before adding more images.");
                return Panel::Ready(ready);
            };
            let Some(now_ms) = now_millis() else {
                ready.note = Some("Couldn't read the system time. Your caption was kept.");
                return Panel::Ready(ready);
            };
            self.sequence = sequence;
            ready.request = Some(Outgoing {
                key: format!("{scope:032x}:png:{sequence:016x}"),
                caption: caption.to_owned(),
                now_ms,
            });
        }
        let request = ready.request.as_ref().expect("request prepared");
        match app.queue_image(
            &ready.image,
            ImageIntent {
                conversation: ready.chat as i64,
                request_key: &request.key,
                caption: &request.caption,
                reply_to: None,
                now_ms: request.now_ms,
            },
        ) {
            Ok(ticket) => Panel::Saving(ready, ticket),
            Err(error) => {
                ready.note = Some(queued_notice(&error));
                Panel::Ready(ready)
            }
        }
    }

    fn render_gallery(
        &mut self,
        ctx: &Context,
        app: &LocalApplication,
        p: Palette,
        available: bool,
    ) {
        let Some(gallery) = &mut self.gallery else {
            return;
        };
        let chat = gallery.chat();
        match gallery.show(ctx, app, p) {
            gallery::Intent::None => {}
            gallery::Intent::Close => {
                self.gallery = None;
                ctx.request_repaint();
            }
            gallery::Intent::Open(id) => {
                if available {
                    self.request_view(ctx, app, chat, id as u64);
                } else {
                    self.panel = Some(Panel::Error(UNAVAILABLE));
                }
                ctx.request_repaint();
            }
        }
    }

    fn render(
        &mut self,
        ctx: &Context,
        app: &LocalApplication,
        p: Palette,
        scope: u128,
        broken: bool,
        available: bool,
    ) {
        let Some(mut panel) = self.panel.take() else {
            self.render_gallery(ctx, app, p, available);
            return;
        };
        let from_gallery = self.gallery.is_some();
        if let Panel::Viewer(mut view) = panel {
            if view.show(ctx, app, p, from_gallery) {
                self.panel = Some(Panel::Viewer(view));
            } else {
                ctx.request_repaint();
            }
            return;
        }
        let mut cancel = false;
        let mut queue = false;
        let can_cancel = !matches!(panel, Panel::Saving(..));
        if can_cancel {
            cancel = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        }
        let title = if from_gallery {
            "Saved PNG preview"
        } else {
            "PNG attachment"
        };
        let frame = egui::Frame::popup(&ctx.style())
            .fill(p.surface)
            .stroke(Stroke::new(1.0_f32, p.stroke))
            .corner_radius(12)
            .inner_margin(18);
        egui::Modal::new(Id::new(MODAL))
            .frame(frame)
            .show(ctx, |ui| {
                let width = (ctx.screen_rect().width() - 66.).clamp(240., 400.);
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 8.;
                ui.label(RichText::new(title).color(p.ink).size(19.).strong());
                ui.label(
                    RichText::new("Local preview only · No delivery")
                        .color(p.muted)
                        .size(12.),
                );
                if let Some(message) = self
                    .gallery
                    .as_ref()
                    .and_then(gallery::Gallery::selected_message)
                {
                    ui.label(
                        RichText::new(format!("Message #{message}"))
                            .color(p.muted)
                            .size(12.),
                    );
                }
                match &mut panel {
                    Panel::Opening => {
                        ui.label("Opening the dropped PNG…");
                    }
                    Panel::Preparing(..) => {
                        ui.label("Checking the PNG and preparing its preview…");
                    }
                    Panel::Viewer(_) => unreachable!("viewer handled separately"),
                    Panel::Error(reason) => {
                        ui.label(*reason);
                    }
                    Panel::Ready(ready) => {
                        show_image(ui, &ready.render, 138., width);
                        ui.label("Caption (required)");
                        let caption = ui.add(
                            egui::TextEdit::singleline(&mut ready.caption)
                                .id(Id::new(MODAL).with("caption"))
                                .desired_width(width)
                                .char_limit(4096)
                                .hint_text("Add a caption for this local image"),
                        );
                        if ready.focus {
                            caption.request_focus();
                            ready.focus = false;
                        }
                        if caption.changed() {
                            ready.note = None;
                        }
                        if let Some(note) = ready.note {
                            ui.weak(note);
                        }
                    }
                    Panel::Saving(..) => {
                        ui.label("Saving the image and caption to the local outbox…");
                    }
                };
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if let Panel::Ready(ready) = &panel {
                        let caption = ready.caption.trim();
                        let valid = !caption.is_empty()
                            && caption.len() <= 16_384
                            && !caption.contains('\0')
                            && !broken;
                        queue = ui
                            .add_enabled(
                                valid,
                                egui::Button::new(
                                    RichText::new("Queue PNG locally").color(p.on_accent),
                                )
                                .fill(p.accent)
                                .min_size(vec2(140., 34.)),
                            )
                            .clicked();
                    }
                    if can_cancel {
                        cancel |= ui
                            .add(
                                egui::Button::new(if from_gallery {
                                    "Back to saved PNGs"
                                } else if matches!(panel, Panel::Error(_)) {
                                    "Close"
                                } else {
                                    "Cancel"
                                })
                                .min_size(vec2(70., 34.)),
                            )
                            .clicked();
                    }
                });
            });
        if cancel {
            if matches!(panel, Panel::Opening)
                && let Some(opening) = &mut self.opening
            {
                opening.canceled = true;
            }
            ctx.request_repaint();
            return;
        }
        if queue && let Panel::Ready(draft) = panel {
            panel = self.queue(app, scope, draft);
            ctx.request_repaint();
        }
        self.panel = Some(panel);
    }
}

impl DurableText {
    pub(crate) fn image_dialog_open(&self) -> bool {
        self.media.panel.is_some() || self.media.gallery.is_some()
    }

    pub(super) fn can_open_media_dialog(&self, ctx: &Context) -> bool {
        !self.image_dialog_open()
            && !self.group_dialog_open()
            && !self.new_chat_dialog_open()
            && !self.message_stars_open()
            && !self.forward_dialog_open()
            && !self.queued_edit_dialog_open()
            && !crate::timeline::dialog_open(ctx)
            && !crate::command_palette::is_open(ctx)
    }

    pub(super) fn open_gallery(&mut self, ctx: &Context, chat: u64, name: &str) {
        if self.can_open_media_dialog(ctx)
            && self.media.opening.is_none()
            && self.chats.contains_key(&chat)
        {
            self.media.gallery = Some(gallery::Gallery::open(&self.app, chat, name));
            ctx.request_repaint();
        }
    }

    pub(super) fn retain_media_chat(&mut self, chat: Option<u64>) {
        self.media.active_chat = chat;
        if self
            .media
            .gallery
            .as_ref()
            .is_some_and(|gallery| Some(gallery.chat()) != chat)
        {
            self.media.gallery = None;
            self.media.panel = None;
        }
        if matches!(&self.media.panel, Some(Panel::Viewer(view)) if Some(view.chat()) != chat) {
            self.media.panel = None;
        }
    }

    pub(crate) fn drop_hint(&self) -> &'static str {
        if !self.media_available {
            return "Local PNG preview unavailable · Text still works";
        }
        if self
            .media
            .opening
            .as_ref()
            .is_some_and(|opening| opening.canceled)
        {
            "The previous file opener is finishing."
        } else {
            DROP_HINT
        }
    }

    pub(crate) fn has_media_draft(&self) -> bool {
        matches!(&self.media.panel, Some(Panel::Ready(ready)) if !ready.caption.trim().is_empty())
    }

    pub(crate) fn show_blocked_media_close(&mut self, ctx: &Context) {
        if let Some(Panel::Ready(ready)) = &mut self.media.panel {
            ready.note =
                Some("The PNG caption is not saved. Queue or cancel it, then close again.");
            ctx.request_repaint();
        }
    }

    pub(crate) fn image_queue_pending(&self) -> bool {
        matches!(&self.media.panel, Some(Panel::Saving(..)))
    }

    pub(crate) fn media_drop(&mut self, ctx: &Context, chat: u64) {
        if self.media_available && !self.broken && self.chats.contains_key(&chat) {
            self.media.accept_drop(ctx, chat);
        }
    }

    pub(crate) fn update_media(&mut self, ctx: &Context) {
        if let Some(gallery) = &mut self.media.gallery {
            gallery.poll(ctx);
        }
        match self.media.poll(ctx, &self.app) {
            Outcome::None => {}
            Outcome::Queued { chat, id } => {
                self.controls.mark_inbox_dirty();
                if let Some(state) = self.chats.get_mut(&chat) {
                    state.refresh = true;
                    state.reveal = Some(id);
                    state.notice = Some("Image queued locally. No delivery.");
                }
                ctx.request_repaint();
            }
            Outcome::Uncertain { chat, key } => {
                self.media_uncertain.insert(chat, key);
                self.broken = true;
                ctx.request_repaint();
            }
        }
    }

    pub(crate) fn media_dialog(&mut self, ctx: &Context, p: Palette) {
        if let Some((chat, id)) =
            ctx.data_mut(|data| data.remove_temp::<(u64, u64)>(Id::new("durable-view-png")))
            && self.can_open_media_dialog(ctx)
            && self.media.active_chat == Some(chat)
        {
            if self.media_available {
                self.media.request_view(ctx, &self.app, chat, id);
            } else {
                self.media.panel = Some(Panel::Error(UNAVAILABLE));
            }
        }
        self.media.render(
            ctx,
            &self.app,
            p,
            self.media_request_scope,
            self.broken,
            self.media_available,
        );
    }
}

pub(crate) fn view_png(ctx: &Context, chat: u64, id: u64) {
    ctx.data_mut(|data| data.insert_temp(Id::new("durable-view-png"), (chat, id)));
}

#[cfg(test)]
#[path = "media_tests.rs"]
mod tests;
