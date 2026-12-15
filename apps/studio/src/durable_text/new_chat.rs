//! Explicit local conversation creation and keyset discovery. Nothing here
//! imports a contact, phone number, account or session.
use std::collections::{BTreeMap, BTreeSet};

use eframe::egui::{
    self, Color32, Context, FontId, Id, Key, Modifiers, RichText, Stroke, Ui, Vec2,
};
use wasabi_backend::{
    Error as StoreError,
    application::{Error, LocalApplication, Ticket},
    local_chat_names::LocalChatName,
    local_chats::{CreateLocalChat, LocalChat, LocalChatCursor, LocalChats},
};

use crate::{
    inbox,
    model::{Chat, Model},
    shell::{self, Palette},
};

use super::DurableText;

const PAGE: usize = 32;
const LABEL_BYTES: usize = 160;

#[derive(Clone, Copy)]
struct Selection {
    chat: Option<u64>,
    generation: u64,
}

impl Selection {
    fn at(ctx: &Context, chat: Option<u64>) -> Self {
        Self {
            chat,
            generation: shell::selection_generation(ctx),
        }
    }

    fn current(self, ctx: &Context, chat: Option<u64>) -> bool {
        self.chat == chat && self.generation == shell::selection_generation(ctx)
    }
}

struct Intent {
    key: [u8; 16],
    label: String,
}

struct Pending {
    ticket: Ticket<LocalChat>,
    owner: Selection,
}

#[derive(Default)]
struct Form {
    visible: bool,
    focus: bool,
    output_focus: Option<Id>,
    label: String,
    intent: Option<Intent>,
    pending: Option<Pending>,
    ready: Option<(u64, Selection)>,
    uncertain: bool,
    composing: bool,
    notice: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct NewChats {
    form: Form,
    labels: BTreeMap<u64, String>,
    name_versions: super::local_chat_rename::TitleVersions,
    history_started: BTreeSet<u64>,
    page: Option<Ticket<LocalChats>>,
    cursor: Option<LocalChatCursor>,
    page_known: bool,
    page_notice: Option<&'static str>,
    background_notice: Option<&'static str>,
    restore_focus: Option<Id>,
    previous_focus: Option<Id>,
}

fn initials(label: &str) -> String {
    label
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

fn modal_id() -> Id {
    Id::new("studio-new-local-chat")
}

fn label_id() -> Id {
    modal_id().with("label")
}

fn valid_label(raw: &str) -> Option<&str> {
    if raw.len() > LABEL_BYTES
        || raw
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return None;
    }
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

impl Form {
    fn submit(&mut self, app: &LocalApplication, owner: Selection) {
        if self.pending.is_some() {
            return;
        }
        if self.intent.is_none() {
            let Some(label) = valid_label(&self.label) else {
                self.notice = Some("Enter a name on one line, up to 160 bytes.");
                return;
            };
            let mut key = [0; 16];
            if getrandom::fill(&mut key).is_err() || key == [0; 16] {
                self.notice = Some("Couldn't prepare a local creation request. Try again.");
                return;
            }
            self.intent = Some(Intent {
                key,
                label: label.to_owned(),
            });
        }
        let intent = self.intent.as_ref().expect("validated creation intent");
        match app.create_local_chat(CreateLocalChat {
            label: &intent.label,
            request_key: intent.key,
        }) {
            Ok(ticket) => {
                self.pending = Some(Pending { ticket, owner });
                self.notice = None;
            }
            Err(Error::QueueFull) => {
                self.notice = Some("Local storage is busy. Retry the same request.");
            }
            Err(_) => {
                self.notice = Some("Couldn't submit this request. Retry the same creation.");
            }
        }
    }

    fn finish(&mut self, result: Result<LocalChat, Error>, owner: Selection) -> Option<LocalChat> {
        match result {
            Ok(chat) => {
                self.ready = Some((chat.id as u64, owner));
                self.intent = None;
                self.uncertain = false;
                self.notice = None;
                Some(chat)
            }
            Err(Error::Local(StoreError::Conflict | StoreError::Invalid(_))) => {
                self.intent = None;
                self.uncertain = false;
                self.notice =
                    Some("This request couldn't create a chat. No new chat was confirmed.");
                None
            }
            Err(_) => {
                // A lost reply is not proof that the commit failed. Keep
                // this exact key and canonical name, including across Hide.
                self.uncertain = true;
                self.notice = Some(
                    "Couldn't verify creation. Retry this same request, or check Chats after reopening.",
                );
                None
            }
        }
    }
}

impl NewChats {
    fn show(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        model: &Model,
        p: Palette,
        available: bool,
    ) -> Option<u64> {
        if !self.form.visible {
            return None;
        }
        if let Some((chat, owner)) = self.form.ready.take() {
            isolate(ctx);
            let open = available && owner.current(ctx, model.active_id());
            if !open {
                self.background_notice =
                    Some("Local chat saved. You stayed in your current conversation.");
            }
            self.close(ctx, None);
            return open.then_some(chat);
        }
        if !available {
            // A genuinely newer modal owns keys; do not steal focus from it.
            self.form.visible = false;
            self.form.output_focus = None;
            return None;
        }

        let can_close = self.form.pending.is_none();
        let editable = can_close && self.form.intent.is_none();
        let label_handoff = std::mem::take(&mut self.form.focus) && editable;
        let from_editor = ctx.memory(|memory| memory.has_focus(label_id()));
        let (escape, enter) = ctx.input_mut(|input| {
            let escape = input.consume_key(Modifiers::NONE, Key::Escape);
            let enter = from_editor && input.consume_key(Modifiers::NONE, Key::Enter);
            (escape, enter)
        });
        if escape && can_close {
            isolate(ctx);
            let previous = self.form.output_focus.take();
            self.close(ctx, previous);
            return None;
        }
        let composing = self.form.composing
            || ctx.input(|input| {
                input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Ime(_)))
            });
        ctx.input(|input| {
            for event in &input.events {
                match event {
                    egui::Event::Ime(egui::ImeEvent::Enabled | egui::ImeEvent::Preedit(_)) => {
                        self.form.composing = true;
                    }
                    egui::Event::Ime(egui::ImeEvent::Disabled | egui::ImeEvent::Commit(_)) => {
                        self.form.composing = false;
                    }
                    _ => {}
                }
            }
        });
        let mut submit = false;
        let mut cancel = false;
        let modal = egui::Modal::new(modal_id())
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.stroke))
                    .corner_radius(11)
                    .inner_margin(18),
            )
            .backdrop_color(Color32::from_black_alpha(if model.dark { 128 } else { 66 }))
            .show(ctx, |ui| {
                let width = (ctx.screen_rect().width() - 66.).clamp(230., 392.);
                ui.set_width(width);
                ui.label(
                    RichText::new("New local chat")
                        .size(17.)
                        .strong()
                        .color(p.ink),
                );
                ui.label(
                    RichText::new("Saved to this SQLite profile only. No contacts or delivery.")
                        .size(12.5)
                        .color(p.muted),
                );
                ui.add_space(7.);
                let label = ui.label("Chat name");
                if label_handoff {
                    ui.memory_mut(|memory| memory.request_focus(label_id()));
                }
                let edit = egui::Frame::new()
                    .fill(p.hover)
                    .inner_margin(egui::Margin::symmetric(9, 7))
                    .corner_radius(8)
                    .stroke(Stroke::new(1.0_f32, p.stroke))
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.form.label)
                                .id(label_id())
                                .char_limit(LABEL_BYTES)
                                .desired_width(width - 20.)
                                .margin(egui::Margin::ZERO)
                                .frame(false)
                                .font(FontId::proportional(15.))
                                .hint_text("Name this conversation")
                                .interactive(editable),
                        )
                        .labelled_by(label.id)
                    })
                    .inner;
                if edit.changed() {
                    self.form.notice = None;
                }
                let invalid =
                    !self.form.label.is_empty() && valid_label(&self.form.label).is_none();
                if !can_close {
                    ui.label(RichText::new("Creating the local chat…").color(p.muted));
                } else if let Some(notice) = self.form.notice {
                    ui.label(RichText::new(notice).color(p.muted));
                } else if invalid {
                    ui.label(RichText::new("Use one line, up to 160 bytes.").color(p.muted));
                }
                let ready = can_close
                    && (self.form.intent.is_some() || valid_label(&self.form.label).is_some());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let action = if self.form.intent.is_some() {
                        "Retry creation"
                    } else {
                        "Create chat"
                    };
                    submit = ui
                        .add_enabled(ready, egui::Button::new(action).corner_radius(8))
                        .clicked()
                        || (ready && enter && !composing);
                    let close = if self.form.uncertain {
                        "Hide"
                    } else {
                        "Cancel"
                    };
                    cancel = ui
                        .add_enabled(can_close, egui::Button::new(close).corner_radius(8))
                        .clicked();
                });
            });
        if label_handoff {
            // The first Area pass may only measure its position. Reapply
            // focus after registering the child; keyboard entry then works
            // without a second click or stealing focus on later frames.
            ctx.memory_mut(|memory| memory.request_focus(label_id()));
            ctx.request_repaint();
        }
        // Other render paths must never see the Enter, pasted label, or
        // dropped path from this modal in the same egui pass.
        isolate(ctx);
        if (cancel || modal.backdrop_response.clicked()) && can_close {
            let focus = self.form.output_focus.take();
            self.close(ctx, focus);
        } else if submit {
            self.form.submit(app, Selection::at(ctx, model.active_id()));
            ctx.request_repaint();
        }
        None
    }

    fn close(&mut self, ctx: &Context, restore: Option<Id>) {
        if self.form.uncertain {
            self.form.visible = false;
        } else {
            self.form = Form::default();
        }
        ctx.memory_mut(|memory| memory.surrender_focus(label_id()));
        self.restore_focus = restore;
        ctx.request_discard("new chat modal closed");
        ctx.request_repaint();
    }
}

fn isolate(ctx: &Context) {
    ctx.input_mut(|input| {
        input.events.clear();
        input.raw.dropped_files.clear();
        input.raw.hovered_files.clear();
        input.raw_scroll_delta = Vec2::ZERO;
        input.smooth_scroll_delta = Vec2::ZERO;
    });
}

impl DurableText {
    pub(super) fn initialize_local_chats(&mut self, model: &mut Model) -> bool {
        match self.app.local_chat_page(None, PAGE).and_then(Ticket::wait) {
            Ok(page) => {
                self.attach_local_chat_page(model, page);
                true
            }
            Err(_) => {
                self.new_chats.page_notice = Some("Couldn't load saved local chats.");
                false
            }
        }
    }

    fn attach_local_chat_page(&mut self, model: &mut Model, page: LocalChats) {
        self.new_chats.cursor = page.next;
        self.new_chats.page_known = true;
        self.new_chats.page_notice = None;
        for chat in page.rows {
            self.attach_local_chat(model, chat);
        }
        self.label_local_chats(model);
    }

    fn attach_local_chat(&mut self, model: &mut Model, chat: LocalChat) {
        let id = chat.id as u64;
        if self.new_chats.labels.contains_key(&id) {
            return;
        }
        let initials = initials(&chat.label);
        if model.chats.iter().any(|existing| existing.id == id) {
            self.new_chats.labels.insert(id, chat.label);
            return;
        }
        model.chats.push(Chat {
            id,
            name: chat.label.clone(),
            initials,
            about: format!("Local chat #{id} · No delivery"),
            group: false,
            unread: 0,
            pinned: false,
            muted: false,
            messages: Vec::new(),
            draft: String::new(),
            reply_to: None,
        });
        self.new_chats.labels.insert(id, chat.label);
        self.chats.entry(id).or_default();
        self.controls.track_discovered_direct(id);
        self.controls.mark_inbox_dirty();
    }

    fn label_local_chats(&self, model: &mut Model) {
        let labels = &self.new_chats.labels;
        let mut counts = BTreeMap::new();
        for chat in &model.chats {
            let label = labels.get(&chat.id).unwrap_or(&chat.name);
            *counts.entry(label.to_lowercase()).or_insert(0usize) += 1;
        }
        for chat in &mut model.chats {
            if let Some(label) = labels.get(&chat.id) {
                chat.name = if counts.get(&label.to_lowercase()).copied().unwrap_or(1) > 1 {
                    format!("{label} · #{}", chat.id)
                } else {
                    label.clone()
                };
                chat.initials = initials(label);
            }
        }
    }

    pub(super) fn local_chat_is_loaded(&self, id: u64) -> bool {
        self.new_chats.labels.contains_key(&id)
    }

    pub(super) fn apply_local_chat_name(&mut self, model: &mut Model, name: LocalChatName) -> bool {
        let Ok(id) = u64::try_from(name.chat.id) else {
            return false;
        };
        let Some(label) = self.new_chats.labels.get_mut(&id) else {
            return false;
        };
        if !self.new_chats.name_versions.observe(name.chat.id, &name) || *label == name.chat.label {
            return false;
        }
        *label = name.chat.label;
        // Relabel both sides of a duplicate-name collision. Never reorder or
        // replace a Chat (its draft, quote, selection and history stay put).
        self.label_local_chats(model);
        true
    }

    pub(super) fn poll_local_chats(&mut self, model: &mut Model) -> bool {
        if let Some(result) = self.new_chats.page.as_ref().and_then(Ticket::poll) {
            self.new_chats.page = None;
            match result {
                Ok(page) => self.attach_local_chat_page(model, page),
                Err(_) => self.new_chats.page_notice = Some("Couldn't load saved local chats."),
            }
        }
        let form = &mut self.new_chats.form;
        if let Some(result) = form
            .pending
            .as_ref()
            .and_then(|pending| pending.ticket.poll())
        {
            let pending = form.pending.take().expect("polled creation request");
            if let Some(chat) = form.finish(result, pending.owner) {
                if !form.visible {
                    self.new_chats.form = Form::default();
                    self.new_chats.background_notice =
                        Some("Local chat saved. You stayed in your current conversation.");
                }
                self.attach_local_chat(model, chat);
                self.label_local_chats(model);
            }
        }
        if let Some(active) = model.active_id()
            && self.new_chats.labels.contains_key(&active)
            && self.new_chats.history_started.insert(active)
            && let Some(chat) = self.chats.get_mut(&active)
        {
            chat.refresh = true;
        }
        self.new_chats.page.is_some() || self.new_chats.form.pending.is_some()
    }

    pub(crate) fn local_chat_create_pending(&self) -> bool {
        self.new_chats.form.pending.is_some()
    }

    pub(crate) fn new_chat_dialog_open(&self) -> bool {
        self.new_chats.form.visible
    }

    pub(crate) fn remember_new_chat_focus(&mut self, ctx: &Context) {
        if !self.new_chats.form.visible
            && let Some(focused) = ctx.memory(|memory| memory.focused())
            && focused != label_id()
        {
            self.new_chats.previous_focus = Some(focused);
        }
    }

    pub(crate) fn open_new_chat_dialog(&mut self, ctx: &Context) {
        ctx.memory_mut(|memory| memory.close_popup());
        self.new_chats.background_notice = None;
        self.new_chats.form.visible = true;
        self.new_chats.form.focus = true;
        self.new_chats.form.output_focus = self.new_chats.previous_focus;
        ctx.request_repaint();
    }

    pub(crate) fn new_chat_dialog(&mut self, ui: &Ui, model: &mut Model, available: bool) {
        if let Some(chat) = self.new_chats.show(
            &self.app,
            ui.ctx(),
            model,
            shell::palette(model.dark),
            available,
        ) {
            self.clear_history_view();
            shell::open_saved_chat(ui, model, chat);
            inbox::reveal_local_chat(ui.ctx(), chat);
        }
    }

    pub(crate) fn finish_new_chat_focus(&mut self, ctx: &Context) {
        let Some(focus) = self.new_chats.restore_focus else {
            return;
        };
        ctx.memory_mut(|memory| memory.request_focus(focus));
        if ctx
            .memory(|memory| memory.top_modal_layer())
            .is_some_and(|layer| layer.id == modal_id())
        {
            ctx.request_repaint();
        } else {
            self.new_chats.restore_focus = None;
        }
    }

    pub(crate) fn has_more_local_chats(&self) -> bool {
        !self.new_chats.page_known || self.new_chats.cursor.is_some()
    }

    pub(crate) fn local_chat_page_controls(&mut self, ui: &mut Ui) {
        if !(self.has_more_local_chats() || self.new_chats.background_notice.is_some()) {
            return;
        }
        ui.indent("saved-local-chats", |ui| {
            if let Some(note) = self.new_chats.background_notice {
                ui.weak(note);
            }
            if let Some(error) = self.new_chats.page_notice {
                ui.weak(error);
            }
            if self.new_chats.page.is_some() {
                ui.weak("Loading saved local chats…");
            } else if self.has_more_local_chats() {
                let action = if self.new_chats.page_notice.is_some() {
                    "Retry saved local chats"
                } else {
                    "Load more local chats"
                };
                if ui.button(action).clicked() {
                    match self.app.local_chat_page(self.new_chats.cursor, PAGE) {
                        Ok(ticket) => {
                            self.new_chats.page = Some(ticket);
                            self.new_chats.page_notice = None;
                        }
                        Err(Error::QueueFull) => {
                            self.new_chats.page_notice = Some("Local storage is busy. Try again.");
                        }
                        Err(_) => {
                            self.new_chats.page_notice = Some("Couldn't load saved local chats.");
                        }
                    }
                    ui.ctx().request_repaint();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests;
