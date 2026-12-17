//! Browse authenticated attachments and inert link previews saved in this chat.
//! Browsing never uses the companion, opens a link or loads attachment bytes.

use std::time::Duration;

use eframe::egui::{self, Align, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{
        Scope,
        compose_drafts::Route,
        link_previews::{ShelfCursor, ShelfPage},
        media::{MediaKind, shelf},
    },
};

use super::wire::{MediaPurpose, Mutation};
use crate::{durable_text::DurableText, model::Model, shell};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Category {
    Media(shelf::Filter),
    Links,
}

const CATEGORIES: [(Category, &str); 5] = [
    (Category::Media(shelf::Filter::All), "All"),
    (
        Category::Media(shelf::Filter::PhotosVideos),
        "Photos & videos",
    ),
    (Category::Media(shelf::Filter::Audio), "Audio"),
    (Category::Media(shelf::Filter::Documents), "Documents"),
    (Category::Links, "Links"),
];

#[derive(Clone, Copy)]
enum Cursor {
    Media(shelf::Cursor),
    Links(ShelfCursor),
}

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
        if !super::download::accepts(self.purpose, media.0, media.1)
            || self.purpose == MediaPurpose::PlayVoice && !voice_duration_supported(self.row)
        {
            return None;
        }
        Some((u64::try_from(self.row.message).ok()?, media, self.purpose))
    }
}

pub(super) struct OpenActions {
    pub(super) review_copy: bool,
    pub(super) view_photo: bool,
    pub(super) play_voice: bool,
    pub(super) open_original: bool,
}

fn voice_duration_supported(row: shelf::Item) -> bool {
    row.declared
        .duration_seconds
        .is_none_or(|duration| duration <= super::wire::MAX_VOICE_PLAY_SECONDS)
}

enum Page {
    ReadingMedia(Ticket<shelf::Page>),
    Media(shelf::Page),
    ReadingLinks(Ticket<ShelfPage>),
    Links(ShelfPage),
    Changed,
    Failed,
}

impl Page {
    fn reading(&self) -> bool {
        matches!(self, Self::ReadingMedia(_) | Self::ReadingLinks(_))
    }

    fn next(&self) -> Option<Cursor> {
        match self {
            Self::Media(page) => page.next.map(Cursor::Media),
            Self::Links(page) => page.next.map(Cursor::Links),
            _ => None,
        }
    }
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
    category: Category,
    cursor: Option<Cursor>,
) -> Page {
    match category {
        Category::Media(filter) => {
            let cursor = match cursor {
                None => None,
                Some(Cursor::Media(cursor)) => Some(cursor),
                Some(Cursor::Links(_)) => return Page::Failed,
            };
            durable
                .whatsapp_shared_media(visit.route, filter, cursor)
                .map_or(Page::Failed, Page::ReadingMedia)
        }
        Category::Links => {
            let cursor = match cursor {
                None => None,
                Some(Cursor::Links(cursor)) => Some(cursor),
                Some(Cursor::Media(_)) => return Page::Failed,
            };
            durable
                .whatsapp_shared_links(visit.route, cursor)
                .map_or(Page::Failed, Page::ReadingLinks)
        }
    }
}

struct View {
    visit: Visit,
    category: Category,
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
        category: Category,
        cursor: Option<Cursor>,
        revision: &mut u64,
    ) {
        // Dropping the previous ticket prevents an old result from being
        // adopted even if the user switches A → B → A before it finishes.
        self.page = request(durable, self.visit, category, cursor);
        self.category = category;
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
            category: Category::Media(shelf::Filter::All),
            page: request(durable, visit, Category::Media(shelf::Filter::All), None),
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
        let media_changed = removed
            && (matches!(&view.page, Page::ReadingMedia(_))
                || matches!(&view.page, Page::Media(page)
                    if page.rows.iter().any(|row| row.message as u64 == message)));
        let link_changed = matches!(&view.page, Page::ReadingLinks(_))
            || matches!(&view.page, Page::Links(page)
                if i64::try_from(message).is_ok_and(|id| page.contains_message(id)));
        if media_changed || link_changed {
            // An older result cannot restore an edited or removed preview,
            // or put a removed attachment back on the shelf.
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

    pub(super) fn lifecycle_changing(&mut self, account: Scope, events: &[Mutation]) {
        let Some(view) = self
            .view
            .as_mut()
            .filter(|view| view.visit.route.account == account)
        else {
            return;
        };
        let route = view.visit.route;
        let matching = |event: &Mutation| event.peer == route.peer && event.group == route.group;
        let links = matches!(view.page, Page::ReadingLinks(_) | Page::Links(_))
            && events.iter().any(matching);
        let removing = !route.group
            && events.iter().any(|event| {
                matching(event)
                    && !event.own
                    && matches!(&event.action, super::wire::MutationAction::RemovedForMe)
            });
        let photos = removing
            && (matches!(view.page, Page::ReadingMedia(_))
                || matches!(&view.page, Page::Media(page) if page.rows.iter().any(|row|
                matches!(row.declared.kind, MediaKind::ImageJpeg | MediaKind::ImagePng))));
        // The exact durable row is decided by the actor. Retire a potentially
        // stale selected-chat snapshot before that removal finishes committing.
        if photos || links {
            view.page = Page::Changed;
            view.armed = false;
        }
        if removing && view.original.is_some() {
            view.original = Some(OriginalPage::Unavailable);
            view.armed = false;
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        actions: OpenActions,
    ) -> Option<Choice> {
        let OpenActions {
            review_copy: can_review_copy,
            view_photo: can_view_photo,
            play_voice: can_play_voice,
            open_original: can_open_original,
        } = actions;
        if self
            .view
            .as_ref()
            .is_some_and(|view| !view.visit.current(ctx, model, durable))
        {
            self.close();
            return None;
        }
        let view = self.view.as_mut()?;
        let unarchived = durable.whatsapp_compose_route(view.visit.chat) == Some(view.visit.route);
        let can_browse_links = unarchived && can_open_original;
        if !can_browse_links && matches!(view.page, Page::ReadingLinks(_) | Page::Links(_)) {
            view.page = Page::Changed;
            view.armed = false;
        }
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
        let settled = match &view.page {
            Page::ReadingMedia(ticket) => ticket.poll().map(|result| match result {
                Ok(page) if view.category == Category::Media(page.filter) => Page::Media(page),
                _ => Page::Failed,
            }),
            Page::ReadingLinks(ticket) => ticket.poll().map(|result| match result {
                Ok(page) if view.category == Category::Links => Page::Links(page),
                _ => Page::Failed,
            }),
            _ => None,
        };
        if let Some(page) = settled {
            view.page = page;
            view.armed = false;
            ctx.request_repaint();
        } else if view.page.reading() {
            ctx.request_repaint_after(Duration::from_millis(40));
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
            Category(Category),
            Newest,
            Older(Cursor),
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
            let links = view.category == Category::Links;
            if links {
                ui.weak("Link previews saved with messages. Wasabi hasn’t opened or verified these sites.");
            } else {
                ui.weak("Browse attachment details already saved in this chat. Nothing downloads automatically.");
            }
            let mut action = Action::None;
            ui.horizontal_wrapped(|ui| {
                for (category, label) in CATEGORIES {
                    let selected = view.category == category;
                    let tab = ui.add_enabled_ui(category != Category::Links || can_browse_links,
                        |ui| ui.selectable_label(selected, label)).inner;
                    if !selected && matches!(action, Action::None)
                        && super::star_action::fresh_activation(ctx, &tab)
                    {
                        action = Action::Category(category);
                    }
                }
            });
            if view.category == Category::Media(shelf::Filter::Documents) {
                ui.weak("Documents currently shows PDF attachments.");
            }
            if !links && !can_review_copy {
                ui.weak("Saving copies is unavailable in the current connection or chat view.");
            }
            if links && !can_browse_links {
                ui.label(if unarchived {
                    "Saved link previews are unavailable because Wasabi may have missed a removal update."
                } else {
                    "Saved link previews are unavailable while this chat is archived."
                });
            } else if !links && !can_open_original {
                ui.weak("The original context is unavailable because Wasabi may have missed a removal update.");
            }
            match &view.page {
                Page::ReadingMedia(_) => { ui.label("Reading saved attachment details…"); }
                Page::ReadingLinks(_) => { ui.label("Reading saved link previews…"); }
                Page::Failed | Page::Changed if links && !can_browse_links => {}
                Page::Failed => { ui.label(if links {
                    "Couldn’t read this chat’s saved link previews."
                } else {
                    "Couldn’t read this chat’s saved attachments."
                }); }
                Page::Changed => { ui.label(if links {
                    "This chat’s saved messages changed. Refresh to see the current links."
                } else {
                    "This chat’s saved attachments changed. Refresh to see the current list."
                }); }
                Page::Links(page) => {
                    if can_browse_links {
                        if page.rows.is_empty() {
                            ui.label(empty_category(view.category, view.older, page.next.is_some()));
                        }
                        paint_links(ui, page, view.list_revision);
                    }
                }
                Page::Media(page) => {
                    if page.rows.is_empty() {
                        ui.label(empty_category(view.category, view.older, page.next.is_some()));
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
                                    if let Some((kind, bytes)) = row.copy_candidate() {
                                        if can_play_voice && super::download::accepts(MediaPurpose::PlayVoice, kind, bytes)
                                            && voice_duration_supported(*row)
                                        {
                                            let play=ui.add_enabled(view.armed,egui::Button::new("Play voice note…"));
                                            if matches!(action,Action::None) && ui.is_rect_visible(play.rect)
                                                && super::star_action::fresh_activation(ctx,&play)
                                            {
                                                action=Action::Review(*row,MediaPurpose::PlayVoice);
                                            }
                                        }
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
                let newest = ui.add_enabled(view.armed && !view.page.reading() && (!links || can_browse_links),
                    egui::Button::new(if view.older { "Back to newest" } else { "Refresh" }));
                if super::star_action::fresh_activation(ctx, &newest) { return Action::Newest; }
                if let Some(cursor) = view.page.next()
                    && (!links || can_browse_links)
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
            Action::Category(category) => {
                if category != Category::Links || can_browse_links {
                    view.browse(durable, category, None, &mut self.list_revision);
                    ctx.request_repaint();
                }
            }
            Action::Newest => {
                if view.category != Category::Links || can_browse_links {
                    view.browse(durable, view.category, None, &mut self.list_revision);
                }
                ctx.request_repaint();
            }
            Action::Older(cursor) => {
                if view.category != Category::Links || can_browse_links {
                    view.browse(
                        durable,
                        view.category,
                        Some(cursor),
                        &mut self.list_revision,
                    );
                }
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

fn empty_category(category: Category, older: bool, more: bool) -> String {
    let noun = match category {
        Category::Media(shelf::Filter::All) => "attachments",
        Category::Media(shelf::Filter::PhotosVideos) => "photos or videos",
        Category::Media(shelf::Filter::Audio) => "audio attachments or voice notes",
        Category::Media(shelf::Filter::Documents) => "PDF documents",
        Category::Links => "link previews",
    };
    if more {
        format!("No {noun} in this part of saved history. Load older to continue.")
    } else if older {
        format!("No {noun} in the remaining saved history.")
    } else {
        format!("No {noun} in this chat’s saved history.")
    }
}

fn paint_links(ui: &mut egui::Ui, page: &ShelfPage, list_revision: u64) {
    egui::ScrollArea::vertical()
        .id_salt(("shared-link-list", list_revision))
        .max_height(276.0)
        .show(ui, |ui| {
            for row in &page.rows {
                ui.add(
                    egui::Label::new(egui::RichText::new(&row.title).strong()).selectable(false),
                );
                ui.add(egui::Label::new(row.host.as_str()).selectable(false));
                ui.separator();
            }
        });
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
