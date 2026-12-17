//! Review or open context for exact saved linked unread messages without
//! scrolling the live chat, changing read state or starting a connection.
use std::time::Duration;

use eframe::egui::{self, Align, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{
        compose_drafts::Route,
        unread::{self, Content, Cursor, OriginalChoice},
    },
};

use crate::{
    durable_text::{DurableText, unread::Badge},
    model::Model,
    shell, timeline,
};

use super::wire::{Mutation, Scope};

const POLL: Duration = Duration::from_millis(45);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Visit {
    view: u64,
    actor: u128,
    selection: u64,
    chat: u64,
    route: Route,
}

impl Visit {
    fn at(ctx: &Context, durable: &DurableText, model: &Model) -> Option<Self> {
        let chat = model.active_id()?;
        let selection = shell::selection_generation(ctx);
        if !model.query.trim().is_empty()
            || timeline::find_open(ctx, chat)
            || timeline::durable_message_menu_open(ctx, chat, selection)
            || !durable.archive_contains(chat, false)
            || !crate::inbox::inbox_scope_allows(ctx, durable, chat)
        {
            return None;
        }
        Some(Self {
            view: shell::view_session_id(ctx),
            actor: durable.reading_scope_nonce(),
            selection,
            chat,
            route: durable.whatsapp_compose_route(chat)?,
        })
    }
}

enum Screen {
    Loading(Ticket<unread::Page>),
    Ready {
        rows: Vec<unread::Item>,
        next: Option<Cursor>,
    },
    Changed,
    Failed,
}

enum OriginalScreen {
    Loading {
        anchor: i64,
        ticket: Ticket<unread::Original>,
    },
    Ready {
        window: unread::Original,
        jump: bool,
    },
    Unavailable,
}

enum Retired {
    Page(Ticket<unread::Page>),
    Original(Ticket<unread::Original>),
}

impl Retired {
    fn finished(&self) -> bool {
        match self {
            Self::Page(ticket) => ticket.poll().is_some(),
            Self::Original(ticket) => ticket.poll().is_some(),
        }
    }
}

struct View {
    visit: Visit,
    serial: u64,
    page: u64,
    screen: Screen,
    original: Option<OriginalScreen>,
    original_blocked: bool,
    armed: bool,
}

impl View {
    fn retire_original(&mut self) -> Option<Retired> {
        match self.original.take() {
            Some(OriginalScreen::Loading { ticket, .. }) => Some(Retired::Original(ticket)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Action {
    Stay,
    Close,
    First,
    Next(Cursor),
    Original(OriginalChoice),
    BackToUnread,
}

#[derive(Default)]
pub(super) struct Panel {
    view: Option<View>,
    // A lost foreground does not allow piling up further page reads.
    retired: Option<Retired>,
    serial: u64,
}

impl Panel {
    pub(super) fn can_open(&self, durable: &DurableText, chat: u64) -> bool {
        self.view.is_none()
            && self.retired.is_none()
            && durable.archive_contains(chat, false)
            && durable.whatsapp_compose_route(chat).is_some()
            && matches!(durable.unread_badge(chat), Some(Badge::Count(_)))
    }

    pub(super) fn open(&mut self, ctx: &Context, durable: &DurableText, model: &Model) {
        let Some(visit) = Visit::at(ctx, durable, model)
            .filter(|visit| self.can_open(durable, visit.chat) && !closing(ctx))
        else {
            return;
        };
        let Some(serial) = self.serial.checked_add(1) else {
            return;
        };
        self.serial = serial;
        self.view = Some(View {
            visit,
            serial,
            page: 0,
            screen: load(durable, visit, None),
            original: None,
            original_blocked: false,
            armed: false,
        });
        ctx.request_repaint();
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn close(&mut self) {
        if let Some(mut view) = self.view.take() {
            if let Some(job) = view.retire_original() {
                self.retired = Some(job);
            } else if let Screen::Loading(ticket) = view.screen {
                self.retired = Some(Retired::Page(ticket));
            }
        }
    }

    pub(super) fn poll_retired(&mut self, ctx: &Context) {
        if let Some(job) = &self.retired {
            if job.finished() {
                self.retired = None;
            } else {
                ctx.request_repaint_after(POLL);
            }
        }
    }

    pub(super) fn affected(&self, account: Scope, events: &[Mutation]) -> bool {
        self.view.as_ref().is_some_and(|view| {
            let route = view.visit.route;
            route.account == account
                && events
                    .iter()
                    .any(|event| event.peer == route.peer && event.group == route.group)
        })
    }

    pub(super) fn changed_chat(&mut self, chat: i64) {
        if self
            .view
            .as_ref()
            .is_some_and(|view| view.visit.route.conversation == chat)
        {
            self.changed();
        }
    }

    pub(super) fn changed(&mut self) {
        if let Some(view) = &mut self.view {
            if let Some(job) = view.retire_original() {
                self.retired = Some(job);
            }
            if let Screen::Loading(ticket) = std::mem::replace(&mut view.screen, Screen::Changed) {
                self.retired = Some(Retired::Page(ticket));
            }
            view.armed = false;
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        can_open_original: bool,
    ) {
        if closing(ctx)
            || self
                .view
                .as_ref()
                .is_none_or(|view| Visit::at(ctx, durable, model) != Some(view.visit))
        {
            self.close();
            ctx.request_repaint();
            return;
        }
        let Some(view) = &mut self.view else {
            return;
        };
        if let Screen::Loading(ticket) = &view.screen {
            if let Some(result) = ticket.poll() {
                view.screen = match result {
                    Ok(unread::Page::Saved { rows, next }) => Screen::Ready { rows, next },
                    Ok(unread::Page::Changed) => Screen::Changed,
                    Err(_) => Screen::Failed,
                };
            } else {
                ctx.request_repaint_after(POLL);
            }
        }
        // Do not revive this unread visit after losing its removal watch,
        // including if the worker exits and the chat later reconnects.
        view.original_blocked |= !can_open_original;
        let can_open_original = !view.original_blocked;
        if !can_open_original
            && matches!(
                view.original,
                Some(OriginalScreen::Loading { .. } | OriginalScreen::Ready { .. })
            )
        {
            if let Some(job) = view.retire_original() {
                self.retired = Some(job);
            }
            view.original = Some(OriginalScreen::Unavailable);
            view.armed = false;
        }
        if let Some(OriginalScreen::Loading { anchor, ticket }) = &view.original {
            if let Some(result) = ticket.poll() {
                view.original = Some(match result {
                    Ok(window) if window.anchor == *anchor => {
                        OriginalScreen::Ready { window, jump: true }
                    }
                    _ => OriginalScreen::Unavailable,
                });
            } else {
                ctx.request_repaint_after(POLL);
            }
        }
        let can_page =
            view.armed && self.retired.is_none() && !matches!(&view.screen, Screen::Loading(_));
        let modal = egui::Modal::new(Id::new(("whatsapp-saved-unread", view.visit.view, view.serial)))
            .show(ctx, |ui| {
                ui.set_width((ctx.screen_rect().width() - 32.0).clamp(160.0, 490.0));
                if let Some(original) = &mut view.original {
                    ui.heading("Original message");
                    ui.add(egui::Label::new(&model.selected().name).truncate());
                    ui.weak("Saved chat context. No messages are marked read or downloaded.");
                    match original {
                        OriginalScreen::Loading { .. } => { ui.label("Reading saved context…"); }
                        OriginalScreen::Unavailable => {
                            ui.label(if can_open_original {
                                "This exact saved unread message is no longer available."
                            } else {
                                "Couldn’t verify saved context because removal updates may be incomplete."
                            });
                        }
                        OriginalScreen::Ready { window, jump } => {
                            paint_original(ui, durable, window, std::mem::take(jump));
                        }
                    }
                    let back = ui.add_enabled(view.armed, egui::Button::new("Back to unread review"));
                    if super::star_action::fresh_activation(ctx, &back) {
                        return Action::BackToUnread;
                    }
                    return Action::Stay;
                }
                ui.heading("Saved unread messages");
                ui.add(egui::Label::new(&model.selected().name).truncate());
                ui.weak("From this chat on this device, oldest saved first. Reviewing doesn’t mark anything read or share a receipt.");
                if !can_open_original {
                    ui.weak("Opening original messages is unavailable because WhatsApp removal updates may be incomplete.");
                }
                let mut open_original = None;
                match &view.screen {
                    Screen::Loading(_) => { ui.label("Reading saved messages…"); }
                    Screen::Changed => {
                        ui.label("This unread view changed. Start again to see current saved messages.");
                    }
                    Screen::Failed => { ui.label("Couldn’t read the saved unread messages."); }
                    Screen::Ready { rows, next } => {
                        if rows.is_empty() {
                            ui.label(if next.is_some() {
                                "No unread messages in this window. You can continue reviewing."
                            } else {
                                "No more retained unread messages to show."
                            });
                        }
                        let clock = durable.activity_clock();
                        egui::ScrollArea::vertical()
                            .id_salt(("saved-unread-page", view.page))
                            .max_height((ctx.screen_rect().height() - 168.0).clamp(80.0, 420.0))
                            .show(ui, |ui| {
                                for row in rows {
                                    ui.separator();
                                    ui.horizontal_wrapped(|ui| {
                                        if view.visit.route.group {
                                            ui.strong(row.group_author.as_deref().unwrap_or("Group member"));
                                        }
                                        ui.weak(clock.format(row.created_ms).label);
                                        if row.edited {
                                            ui.weak("Edited on WhatsApp");
                                        }
                                    });
                                    match &row.content {
                                        Content::Text(text) => { ui.label(text); }
                                        Content::Attachment { kind, caption } => {
                                            ui.strong(kind.label());
                                            if let Some(text) = caption {
                                                ui.label(text);
                                            }
                                        }
                                        Content::Poll { question } => {
                                            ui.strong("WhatsApp poll");
                                            ui.label(question);
                                        }
                                    }
                                    if can_open_original {
                                        let choice = row.original_choice();
                                        let jump = ui.push_id(choice.anchor(), |ui| {
                                            ui.add_enabled(can_page, egui::Button::new("Jump to original"))
                                        }).inner;
                                        if super::star_action::fresh_activation(ctx, &jump) {
                                            open_original = Some(choice);
                                        }
                                    }
                                }
                            });
                    }
                }
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Close").clicked() {
                        return Action::Close;
                    }
                    let start = ui.add_enabled(can_page, egui::Button::new("Start from first unread"));
                    if super::star_action::fresh_activation(ctx, &start) {
                        return Action::First;
                    }
                    if let Screen::Ready { next: Some(next), .. } = &view.screen {
                        let next_button = ui.add_enabled(can_page, egui::Button::new("Continue unread review"));
                        if super::star_action::fresh_activation(ctx, &next_button) {
                            return Action::Next(*next);
                        }
                    }
                    open_original.map_or(Action::Stay, Action::Original)
                }).inner
            });
        if modal.should_close() || closing(ctx) || matches!(modal.inner, Action::Close) {
            self.close();
            ctx.request_repaint();
            return;
        }
        match modal.inner {
            Action::Stay => {
                if !view.armed
                    && ctx.input(|input| {
                        !input.pointer.any_down()
                            && !input.key_down(Key::Enter)
                            && !input.key_down(Key::Space)
                    })
                {
                    view.armed = true;
                    ctx.request_repaint();
                }
            }
            Action::First | Action::Next(_) => {
                let cursor = match modal.inner {
                    Action::Next(cursor) => Some(cursor),
                    _ => None,
                };
                view.page = view.page.wrapping_add(1);
                view.screen = load(durable, view.visit, cursor);
                view.armed = false;
                ctx.request_repaint();
            }
            Action::Original(choice)
                if can_open_original
                    && can_page
                    && view.original.is_none()
                    && Visit::at(ctx, durable, model) == Some(view.visit) =>
            {
                view.original = Some(
                    durable
                        .whatsapp_unread_original(view.visit.route, choice)
                        .map_or(OriginalScreen::Unavailable, |ticket| {
                            OriginalScreen::Loading {
                                anchor: choice.anchor(),
                                ticket,
                            }
                        }),
                );
                view.armed = false;
                ctx.request_repaint();
            }
            Action::BackToUnread => {
                if let Some(job) = view.retire_original() {
                    self.retired = Some(job);
                }
                view.armed = false;
                ctx.request_repaint();
            }
            Action::Original(_) | Action::Close => {}
        }
    }
}

fn paint_original(ui: &mut egui::Ui, durable: &DurableText, window: &unread::Original, jump: bool) {
    let clock = durable.activity_clock();
    egui::ScrollArea::vertical()
        .id_salt(("unread-original-context", window.anchor))
        .max_height((ui.ctx().screen_rect().height() - 168.0).clamp(80.0, 420.0))
        .show(ui, |ui| {
            for line in &window.lines {
                if line.message == window.anchor {
                    let marker = ui.strong("Selected unread message");
                    if jump {
                        marker.scroll_to_me(Some(Align::Center));
                    }
                }
                ui.weak(format!(
                    "{} · {}",
                    line.author,
                    clock.format(line.created_ms).label
                ));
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

fn load(durable: &DurableText, visit: Visit, cursor: Option<Cursor>) -> Screen {
    durable
        .whatsapp_unread_page(visit.route, cursor)
        .map_or(Screen::Failed, Screen::Loading)
}

fn closing(ctx: &Context) -> bool {
    ctx.input(|input| input.viewport().close_requested() || input.key_pressed(Key::Escape))
}
