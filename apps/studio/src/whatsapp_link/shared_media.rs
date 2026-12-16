//! Browse authenticated attachment metadata already saved in this Workspace.
//! Browsing never uses the companion or loads content of any attachment.

use std::time::Duration;

use eframe::egui::{self, Align, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{
        compose_drafts::Route,
        media::{MediaKind, shelf},
    },
};

use super::wire::MediaPurpose;
use crate::{durable_text::DurableText, model::Model, shell};

const CATEGORIES: [(shelf::Filter, &str); 4] = [
    (shelf::Filter::All, "All"),
    (shelf::Filter::PhotosVideos, "Photos & videos"),
    (shelf::Filter::Audio, "Audio"),
    (shelf::Filter::Documents, "Documents"),
];

#[derive(Clone, Copy)]
struct Visit {
    actor: u128,
    window: u64,
    selection: u64,
    chat: u64,
    route: Route,
}

impl Visit {
    fn at(ctx: &Context, durable: &DurableText, chat: u64) -> Option<Self> {
        Some(Self {
            actor: durable.reading_scope_nonce(),
            window: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            chat,
            route: durable.whatsapp_saved_route(chat)?,
        })
    }

    fn current(self, ctx: &Context, model: &Model, durable: &DurableText) -> bool {
        self.actor == durable.reading_scope_nonce()
            && self.window == shell::view_session_id(ctx)
            && self.selection == shell::selection_generation(ctx)
            && model.active_id() == Some(self.chat)
            && model.query.trim().is_empty()
            && !crate::timeline::find_open(ctx, self.chat)
            && crate::inbox::inbox_scope_allows(ctx, durable, self.chat)
            && durable.whatsapp_saved_route(self.chat) == Some(self.route)
            && !closing(ctx)
    }
}

/// Only a currently rendered, exact saved row can mint this UI choice.
/// It grants neither a remote lookup nor a download by itself.
pub(super) struct Choice {
    visit: Visit,
    row: shelf::Item,
    purpose: MediaPurpose,
}

impl Choice {
    pub(super) fn target(
        self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
    ) -> Option<(u64, (MediaKind, u64), MediaPurpose)> {
        if !self.visit.current(ctx, model, durable) {
            return None;
        }
        let media = self.row.copy_candidate()?;
        if self.purpose == MediaPurpose::ViewPng && media.0 != MediaKind::ImagePng {
            return None;
        }
        Some((u64::try_from(self.row.message).ok()?, media, self.purpose))
    }
}

enum Page {
    Reading(Ticket<shelf::Page>),
    Ready(shelf::Page),
    Changed,
    Failed,
}

enum OriginalPage {
    Reading {
        anchor: i64,
        ticket: Ticket<shelf::Original>,
    },
    Ready {
        original: shelf::Original,
        jump: bool,
    },
    Unavailable,
}

fn request(
    durable: &DurableText,
    visit: Visit,
    filter: shelf::Filter,
    cursor: Option<shelf::Cursor>,
) -> Page {
    durable
        .whatsapp_shared_media(visit.route, filter, cursor)
        .map_or(Page::Failed, Page::Reading)
}

struct View {
    visit: Visit,
    filter: shelf::Filter,
    page: Page,
    original: Option<OriginalPage>,
    armed: bool,
    older: bool,
    list_revision: u64,
}

impl View {
    fn browse(
        &mut self,
        durable: &DurableText,
        filter: shelf::Filter,
        cursor: Option<shelf::Cursor>,
        revision: &mut u64,
    ) {
        // Dropping the previous ticket prevents an old result from being
        // adopted even if the user switches A → B → A before it finishes.
        self.page = request(durable, self.visit, filter, cursor);
        self.filter = filter;
        self.older = cursor.is_some();
        self.armed = false;
        *revision = (*revision).wrapping_add(1);
        self.list_revision = *revision;
    }
}

#[derive(Default)]
pub(super) struct SharedMedia {
    view: Option<View>,
    list_revision: u64,
}

impl SharedMedia {
    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn close(&mut self) {
        self.view = None;
    }

    pub(super) fn open(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        if self.is_open() {
            return;
        }
        let Some(visit) = model
            .active_id()
            .and_then(|chat| Visit::at(ctx, durable, chat))
            .filter(|visit| visit.current(ctx, model, durable))
        else {
            return;
        };
        self.list_revision = self.list_revision.wrapping_add(1);
        self.view = Some(View {
            visit,
            filter: shelf::Filter::All,
            page: request(durable, visit, shelf::Filter::All, None),
            original: None,
            armed: false,
            older: false,
            list_revision: self.list_revision,
        });
        ctx.request_repaint();
    }

    pub(super) fn saved_message_changed(&mut self, chat: u64, message: u64, removed: bool) {
        let Some(view) = self.view.as_mut().filter(|view| view.visit.chat == chat) else {
            return;
        };
        if removed
            && (matches!(&view.page, Page::Reading(_))
                || matches!(&view.page, Page::Ready(page)
                    if page.rows.iter().any(|row| row.message as u64 == message)))
        {
            // An older read cannot put a removed attachment back on the shelf.
            view.page = Page::Changed;
            view.armed = false;
        }
        if matches!(view.original, Some(OriginalPage::Reading { .. }))
            || matches!(&view.original, Some(OriginalPage::Ready { original, .. })
                if original.lines.iter().any(|line| line.message as u64 == message))
        {
            // This includes edits/removals of a neighboring saved message.
            // Do not auto-load the older result or quietly replace it.
            view.original = Some(OriginalPage::Unavailable);
            view.armed = false;
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        can_review_copy: bool,
        can_view_photo: bool,
        can_open_original: bool,
    ) -> Option<Choice> {
        if self
            .view
            .as_ref()
            .is_some_and(|view| !view.visit.current(ctx, model, durable))
        {
            self.close();
            return None;
        }
        let view = self.view.as_mut()?;
        if !can_open_original
            && matches!(
                view.original,
                Some(OriginalPage::Reading { .. } | OriginalPage::Ready { .. })
            )
        {
            view.original = Some(OriginalPage::Unavailable);
            view.armed = false;
        }
        if let Some(OriginalPage::Reading { anchor, ticket }) = &view.original {
            if let Some(result) = ticket.poll() {
                view.original = Some(match result {
                    Ok(original) if original.anchor == *anchor => OriginalPage::Ready {
                        original,
                        jump: true,
                    },
                    _ => OriginalPage::Unavailable,
                });
                view.armed = false;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(40));
            }
        }
        if let Page::Reading(ticket) = &view.page {
            if let Some(result) = ticket.poll() {
                view.page = match result {
                    Ok(page) if page.filter == view.filter => Page::Ready(page),
                    _ => Page::Failed,
                };
                view.armed = false;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(40));
            }
        }
        let neutral = ctx.input(|i| {
            i.raw.events.is_empty()
                && !i.pointer.any_down()
                && !i.key_down(Key::Enter)
                && !i.key_down(Key::Space)
        });
        enum Action {
            None,
            Close,
            Category(shelf::Filter),
            Newest,
            Older(shelf::Cursor),
            OpenOriginal(i64, shelf::OriginalChoice),
            BackToShelf,
            Review(shelf::Item, MediaPurpose),
        }
        let modal = egui::Modal::new(Id::new(("shared-whatsapp-media", view.visit.window, view.visit.selection))).show(ctx, |ui| {
            ui.set_width(425.0);
            if let Some(original) = &mut view.original {
                ui.heading("Original message");
                if let Some(chat) = model.active_chat() {
                    ui.label(&chat.name);
                }
                ui.weak("Saved chat context. Nothing downloads or is marked read.");
                match original {
                    OriginalPage::Reading { .. } => {
                        ui.spinner();
                        ui.label("Opening the saved message…");
                    }
                    OriginalPage::Unavailable => {
                        ui.label("This saved message or its context is no longer available.");
                    }
                    OriginalPage::Ready { original, jump } => {
                        paint_original(ui, durable, original, std::mem::take(jump));
                    }
                }
                return ui.horizontal(|ui| {
                    if ui.button("Close").clicked() {
                        return Action::Close;
                    }
                    let back = ui.add_enabled(view.armed, egui::Button::new("Back to shared media & files"));
                    if super::star_action::fresh_activation(ctx, &back) {
                        Action::BackToShelf
                    } else {
                        Action::None
                    }
                }).inner;
            }
            ui.heading("Shared media & files");
            if let Some(chat) = model.active_chat() {
                ui.label(&chat.name);
            }
            ui.weak("Browse attachment details already saved in this chat. Nothing downloads automatically.");
            let mut action = Action::None;
            ui.horizontal_wrapped(|ui| {
                for (category, label) in CATEGORIES {
                    let selected = view.filter == category;
                    let tab = ui.selectable_label(selected, label);
                    if !selected && matches!(action, Action::None)
                        && super::star_action::fresh_activation(ctx, &tab)
                    {
                        action = Action::Category(category);
                    }
                }
            });
            if view.filter == shelf::Filter::Documents {
                ui.weak("Documents currently shows PDF attachments.");
            }
            if !can_review_copy {
                ui.weak("Saving copies is unavailable in the current connection or chat view.");
            }
            if !can_open_original {
                ui.weak("The original context is unavailable because Wasabi may have missed a removal update.");
            }
            match &view.page {
                Page::Reading(_) => { ui.label("Reading saved attachment details…"); }
                Page::Failed => { ui.label("Couldn’t read this chat’s saved attachments."); }
                Page::Changed => { ui.label("This chat’s saved attachments changed. Refresh to see the current list."); }
                Page::Ready(page) => {
                    if page.rows.is_empty() {
                        ui.label(empty_category(view.filter, view.older, page.next.is_some()));
                    }
                    egui::ScrollArea::vertical().id_salt(("shared-media-list", view.list_revision)).max_height(276.0).show(ui, |ui| {
                        let clock = durable.activity_clock();
                        for row in &page.rows {
                            ui.push_id(row.message, |ui| {
                                ui.label(egui::RichText::new(row.declared.kind.label()).strong());
                                let time = clock.format(row.created_ms);
                                let size = row.declared.byte_size.map_or_else(|| "Size not reported".into(), |bytes| format!("{bytes} bytes"));
                                ui.weak(format!("{} · {size}", time.label));
                                if let Some(seconds) = row.declared.duration_seconds {
                                    ui.weak(format!("Reported duration: {}:{:02}", seconds / 60, seconds % 60));
                                }
                                ui.horizontal_wrapped(|ui| {
                                    if let Some(original) = row.original_choice() {
                                        let jump=ui.add_enabled(view.armed && can_open_original,egui::Button::new("Jump to original"));
                                        if matches!(action,Action::None) && ui.is_rect_visible(jump.rect)
                                            && super::star_action::fresh_activation(ctx,&jump) {
                                            action=Action::OpenOriginal(row.message, original);
                                        }
                                    }
                                    if let Some((kind, _)) = row.copy_candidate() {
                                        if can_view_photo && kind==MediaKind::ImagePng {
                                            let photo=ui.add_enabled(view.armed,egui::Button::new("View PNG…"));
                                            if matches!(action,Action::None) && super::star_action::fresh_activation(ctx,&photo) {
                                                action=Action::Review(*row,MediaPurpose::ViewPng);
                                            }
                                        }
                                        if can_review_copy {
                                            let save=ui.add_enabled(view.armed,egui::Button::new("Check save availability…"));
                                            if matches!(action,Action::None) && super::star_action::fresh_activation(ctx,&save) {
                                                action=Action::Review(*row,MediaPurpose::Save);
                                            }
                                        }
                                    }
                                });
                                ui.separator();
                            });
                        }
                    });
                }
            }
            if !matches!(action, Action::None) {
                return action;
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Close").clicked() { return Action::Close; }
                let newest = ui.add_enabled(view.armed && !matches!(&view.page, Page::Reading(_)),
                    egui::Button::new(if view.older { "Back to newest" } else { "Refresh" }));
                if super::star_action::fresh_activation(ctx, &newest) { return Action::Newest; }
                if let Page::Ready(page) = &view.page
                    && let Some(cursor) = page.next
                {
                    let older = ui.add_enabled(view.armed, egui::Button::new("Load older"));
                    if super::star_action::fresh_activation(ctx, &older) { return Action::Older(cursor); }
                }
                Action::None
            }).inner
        });
        if modal.should_close() || closing(ctx) || matches!(modal.inner, Action::Close) {
            self.close();
            ctx.request_repaint();
            return None;
        }
        match modal.inner {
            Action::Close | Action::None => {
                if neutral && !view.armed {
                    view.armed = true;
                    ctx.request_repaint();
                }
            }
            Action::Category(filter) => {
                view.browse(durable, filter, None, &mut self.list_revision);
                ctx.request_repaint();
            }
            Action::Newest => {
                view.browse(durable, view.filter, None, &mut self.list_revision);
                ctx.request_repaint();
            }
            Action::Older(cursor) => {
                view.browse(durable, view.filter, Some(cursor), &mut self.list_revision);
                ctx.request_repaint();
            }
            Action::OpenOriginal(anchor, choice) => {
                if can_open_original && view.visit.current(ctx, model, durable) {
                    view.original = Some(
                        durable
                            .whatsapp_shared_media_original(view.visit.route, choice)
                            .map_or(OriginalPage::Unavailable, |ticket| OriginalPage::Reading {
                                anchor,
                                ticket,
                            }),
                    );
                }
                view.armed = false;
                ctx.request_repaint();
            }
            Action::BackToShelf => {
                view.original = None;
                view.armed = false;
                ctx.request_repaint();
            }
            Action::Review(row, purpose) => {
                view.armed = false;
                ctx.request_repaint();
                return Some(Choice {
                    visit: view.visit,
                    row,
                    purpose,
                });
            }
        }
        None
    }
}

fn empty_category(filter: shelf::Filter, older: bool, more: bool) -> String {
    let noun = match filter {
        shelf::Filter::All => "attachments",
        shelf::Filter::PhotosVideos => "photos or videos",
        shelf::Filter::Audio => "audio attachments or voice notes",
        shelf::Filter::Documents => "PDF documents",
    };
    if more {
        format!("No {noun} in this part of saved history. Load older to continue.")
    } else if older {
        format!("No {noun} in the remaining saved history.")
    } else {
        format!("No {noun} in this chat’s saved history.")
    }
}

fn paint_original(
    ui: &mut egui::Ui,
    durable: &DurableText,
    original: &shelf::Original,
    jump: bool,
) {
    let clock = durable.activity_clock();
    egui::ScrollArea::vertical()
        .id_salt(("shared-media-original", original.anchor))
        .max_height(345.0)
        .show(ui, |ui| {
            for line in &original.lines {
                if line.message == original.anchor {
                    let marker = ui.strong("Original attachment");
                    if jump {
                        marker.scroll_to_me(Some(Align::Center));
                    }
                }
                let time = clock.format(line.created_ms);
                ui.weak(format!("{} · {}", line.author, time.label));
                if let Some(kind) = line.kind {
                    ui.strong(kind);
                }
                if !line.body.is_empty() {
                    ui.add(egui::Label::new(line.body.as_str()).selectable(false));
                }
                ui.separator();
            }
        });
}

fn closing(ctx: &Context) -> bool {
    ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
}
