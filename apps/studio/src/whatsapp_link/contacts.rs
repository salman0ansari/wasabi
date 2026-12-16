//! Authenticated, locally observed contact/chat picker. Opening a row is a
//! SQLite/navigation action only; the separate text composer starts blank.
use std::{sync::atomic::Ordering, time::Duration};

use crate::{durable_text::DurableText, shell};
use eframe::egui::{self, Context, Id, Key, PointerButton};
use wasabi_backend::{
    application::{Error, Ticket},
    whatsapp_text::{LinkedChat, contacts::LinkedDirectory},
};

use super::{
    Session, Status, contact_block, group_create, phone_lookup,
    star_action::fresh_activation,
    wire::{Contact, Control, SELF_CHAT_TITLE, Scope},
};

pub(super) struct Batch {
    pub(super) scope: Scope,
    pub(super) sequence: u64,
    pub(super) rows: Vec<Contact>,
}

#[derive(Default)]
pub(super) struct Picker {
    scope: Option<Scope>,
    epoch: Option<u64>,
    importing: Option<(u64, Ticket<()>)>,
    gap: bool,
    gap_ticket: Option<Ticket<()>>,
    gap_recorded: bool,
    generation: u64,
    form: Option<Form>,
    phone: phone_lookup::Panel,
    group_create: group_create::Panel,
    blocking: contact_block::Panel,
}

struct Form {
    scope: Scope,
    epoch: u64,
    window: u64,
    selection: u64,
    query: String,
    generation: u64,
    read: Option<Ticket<LinkedDirectory>>,
    directory: Option<LinkedDirectory>,
    read_failed: bool,
    opening: Option<(Opening, Ticket<LinkedChat>)>,
    note: Option<&'static str>,
    focus: bool,
}

#[derive(Clone, Copy)]
enum Opening {
    Contact { existing: bool },
    OwnChat,
}

fn linked(session: Option<&Session>) -> Option<Scope> {
    match session.map(Session::status) {
        Some(Status::Linked(scope)) => Some(scope),
        _ => None,
    }
}

impl Picker {
    pub(super) fn poll(
        &mut self,
        ctx: &Context,
        session: Option<&mut Session>,
        store: &DurableText,
    ) {
        self.phone.poll(ctx, session.as_deref(), store);
        self.group_create.poll(ctx, store, session.as_deref());
        self.blocking.poll(ctx, session.as_deref());
        let Some(session) = session else {
            return;
        };
        let Some(scope) = linked(Some(session)) else {
            return;
        };
        if self.epoch != Some(session.epoch) {
            self.epoch = Some(session.epoch);
            let changed = self.scope != Some(scope);
            self.scope = Some(scope);
            self.importing = None;
            if changed {
                self.gap_ticket = None;
                self.gap_recorded = false;
                self.gap = false;
            }
            self.generation = self.generation.wrapping_add(1);
        }
        let lost = session.contacts_incomplete.load(Ordering::Acquire);
        if lost && !self.gap {
            self.gap = true;
            self.generation = self.generation.wrapping_add(1);
        }
        if self.gap && !self.gap_recorded {
            if let Some(result) = self.gap_ticket.as_ref().and_then(Ticket::poll) {
                self.gap_ticket = None;
                self.gap_recorded = result.is_ok();
                self.generation = self.generation.wrapping_add(1);
            }
            if self.gap_ticket.is_none() && !self.gap_recorded {
                match store.mark_whatsapp_contacts_incomplete(scope) {
                    Ok(ticket) => self.gap_ticket = Some(ticket),
                    Err(Error::QueueFull) => {}
                    Err(_) => self.gap_recorded = true, // Still suppressed in this view.
                }
            }
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        if let Some((sequence, ticket)) = &self.importing {
            let Some(result) = ticket.poll() else {
                ctx.request_repaint_after(Duration::from_millis(45));
                return;
            };
            let batch = *sequence;
            self.importing = None;
            self.generation = self.generation.wrapping_add(1);
            let stored = result.is_ok() && !self.gap;
            if !stored {
                session.contacts_incomplete.store(true, Ordering::Release);
            }
            if !session.reply(Control::SavedContacts { batch, stored }) {
                session.stop();
            }
            ctx.request_repaint();
        }
        if let Ok(batch) = session.contact_rows.try_recv() {
            let sequence = batch.sequence;
            if batch.scope == scope
                && !self.gap
                && let Ok(ticket) = store.ingest_whatsapp_contacts(scope, batch.rows)
            {
                self.importing = Some((sequence, ticket));
            } else {
                session.contacts_incomplete.store(true, Ordering::Release);
                if !session.reply(Control::SavedContacts {
                    batch: sequence,
                    stored: false,
                }) {
                    session.stop();
                }
            }
            ctx.request_repaint();
        }
    }

    pub(super) fn catalogue_generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn catalogue_stable(&self) -> bool {
        self.importing.is_none() && self.gap_ticket.is_none()
    }

    pub(super) fn available(&self, session: Option<&Session>) -> bool {
        linked(session).is_some()
    }

    pub(super) fn open(&mut self, ctx: &Context, session: Option<&Session>) {
        let Some(scope) = linked(session) else {
            return;
        };
        let Some(session) = session else {
            return;
        };
        ctx.memory_mut(|memory| memory.close_popup());
        self.phone.close();
        self.group_create.close();
        self.blocking.close();
        self.form = Some(Form {
            scope,
            epoch: session.epoch,
            window: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            query: String::new(),
            generation: self.generation,
            read: None,
            directory: None,
            read_failed: false,
            opening: None,
            note: None,
            focus: true,
        });
        ctx.request_repaint();
    }

    pub(super) fn is_open(&self) -> bool {
        self.form.is_some()
    }

    pub(super) fn close(&mut self, ctx: &Context) {
        self.form = None;
        self.phone.close();
        self.group_create.close();
        self.blocking.close();
        ctx.memory_mut(|memory| memory.surrender_focus(query_id()));
        egui::text_edit::TextEditState::default().store(ctx, query_id());
        ctx.request_repaint();
    }

    pub(super) fn retire_phone(&mut self) {
        self.phone.close();
    }

    pub(super) fn phone_pending(&self) -> bool {
        self.phone.pending()
    }

    pub(super) fn retire_group_create(&mut self) {
        self.group_create.close();
    }

    pub(super) fn group_create_pending(&self) -> bool {
        self.group_create.pending()
    }

    pub(super) fn retire_blocking(&mut self) {
        self.blocking.close();
    }
    pub(super) fn blocking_pending(&self) -> bool {
        self.blocking.pending()
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        session: Option<&Session>,
        store: &DurableText,
    ) -> Option<LinkedChat> {
        if self.group_create.is_open() {
            let opened = self.group_create.show(ctx, store, session);
            if opened.is_some() {
                self.close(ctx);
            }
            return opened;
        }
        if self.phone.is_open() {
            let opened = self.phone.show(ctx, store, session);
            if opened.is_some() {
                self.close(ctx);
            }
            return opened;
        }
        let Some(form) = &mut self.form else {
            return None;
        };
        let unavailable = linked(session) != Some(form.scope)
            || session.is_none_or(|s| s.epoch != form.epoch)
            || form.window != shell::view_session_id(ctx)
            || form.selection != shell::selection_generation(ctx)
            || ctx.input(|input| {
                input.viewport().close_requested() || input.key_pressed(Key::Escape)
            });
        if unavailable {
            self.close(ctx);
            return None;
        }
        if self.blocking.is_open() {
            if self.gap || self.importing.is_some() {
                self.blocking.close();
            } else {
                self.blocking.show(ctx, store, session);
            }
            return None;
        }
        let self_route = session
            .and_then(|worker| worker.self_chat_offer(form.scope))
            .map(|offer| offer.capsule);
        if let Some((opening, ticket)) = &form.opening
            && let Some(result) = ticket.poll()
        {
            let opening = *opening;
            form.opening = None;
            match result {
                Ok(chat)
                    if chat.scope == form.scope
                        && match opening {
                            Opening::Contact { existing } => {
                                chat.peer != form.scope && (existing || !self.gap)
                            }
                            Opening::OwnChat => {
                                chat.peer == form.scope
                                    && chat.group.is_none()
                                    && chat.label == SELF_CHAT_TITLE
                                    && self_route.is_some()
                            }
                        } =>
                {
                    self.close(ctx);
                    return Some(chat);
                }
                _ => {
                    form.note = Some(match opening {
                        Opening::Contact { .. } => {
                            "That contact changed or is unavailable. Choose again from the refreshed list."
                        }
                        Opening::OwnChat => {
                            "Couldn’t open your own chat. If it’s archived, find it in Archived chats."
                        }
                    });
                    form.directory = None;
                    form.read = None;
                }
            }
        }
        if form.generation != self.generation {
            form.generation = self.generation;
            form.directory = None;
            form.read = None;
            form.read_failed = false;
        }
        if let Some(result) = form.read.as_ref().and_then(Ticket::poll) {
            form.read = None;
            match result {
                Ok(directory) => form.directory = Some(directory),
                Err(_) => form.read_failed = true,
            }
        }
        if form.directory.is_none() && form.read.is_none() && !form.read_failed {
            match store.whatsapp_directory(form.scope) {
                Ok(ticket) => form.read = Some(ticket),
                Err(Error::QueueFull) => {}
                Err(_) => form.read_failed = true,
            }
        }

        let modal = egui::Modal::new(Id::new("whatsapp-contact-picker")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("New WhatsApp chat");
            ui.label("Choose a saved contact seen on this link or an existing WhatsApp chat.");
            let open_self = self_route.is_some() && fresh_activation(ctx,
                &ui.add_enabled(form.opening.is_none(), egui::Button::new(SELF_CHAT_TITLE))
                   .on_hover_text("Open your own WhatsApp text chat. Nothing is sent."));
            let input = ui.add(egui::TextEdit::singleline(&mut form.query)
                .id(query_id()).char_limit(80).desired_width(440.).hint_text("Search name or phone ending"));
            if form.focus {
                input.request_focus();
                form.focus = false;
            }
            if let Some(note) = form.note { ui.weak(note); }
            if form.read_failed {
                ui.weak("Couldn’t read the saved WhatsApp contacts.");
                if ui.button("Retry local list").clicked() {
                    form.read_failed = false;
                    ctx.request_repaint();
                }
            }
            let mut choice = None;
            let mut block_choice=None;
            if let Some(directory) = &form.directory {
                let incomplete = self.gap || directory.contacts_incomplete;
                if incomplete {
                    ui.weak("The saved contact list is incomplete. Only existing WhatsApp chats are available.");
                }
                let query = form.query.trim().to_lowercase();
                let visible: Vec<_> = directory.rows.iter()
                    .filter(|row| (!incomplete || row.existing_chat) && (query.is_empty()
                        || row.caption.to_lowercase().contains(&query)
                        || row.phone_ending.as_ref().is_some_and(|end|end.contains(&query))))
                    .collect();
                if visible.is_empty() {
                    ui.label(if query.is_empty() {
                        "No contacts or direct chats saved from this link yet."
                    } else { "No matching contacts or chats." });
                }
                egui::ScrollArea::vertical().max_height(282.).show_rows(ui,27.,visible.len(),|ui,range| {
                    for index in range {
                        let row = visible[index];
                        let detail = match (&row.phone_ending,row.existing_chat) {
                            (Some(end),true) => format!("Existing chat · Ends in {end}"),
                            (Some(end),false) => format!("Saved contact · Ends in {end}"),
                            (None,_) => "Existing chat".to_owned(),
                        };
                        ui.horizontal(|ui| {
                            let privacy=(!incomplete).then(|| row.block_choice()).flatten();
                            let reserve=if privacy.is_some(){230.0}else{146.0};
                            let w = (ui.available_width() - reserve).max(72.0);
                            let button = ui.add_enabled_ui(form.opening.is_none() && self.importing.is_none(), |ui| {
                                ui.add_sized([w,24.0],egui::Button::new(&row.caption).truncate())
                            }).inner;
                            ui.small(detail);
                            if let Some(saved)=privacy {
                                let button=ui.add_enabled(
                                    form.opening.is_none() && self.importing.is_none() && !self.blocking.pending(),
                                    egui::Button::new("Privacy…"),
                                ).on_hover_text("Review Block or Unblock on WhatsApp");
                                if fresh_activation(ctx,&button){block_choice=Some(saved);}
                            }
                            if button.clicked_by(PointerButton::Primary) || (button.has_focus()
                                && !button.gained_focus() && ui.input(|input|input.events.iter().any(|event|
                                    matches!(event,egui::Event::Key { key:Key::Enter|Key::Space,
                                        pressed:true,repeat:false,modifiers:egui::Modifiers::NONE,.. }))))
                            {
                                if button.enabled() { choice=Some((row.choice,row.existing_chat)); }
                            }
                        });
                    }
                });
            } else if form.read.is_some() {
                ui.weak("Loading local contacts…");
            }
            ui.weak("Choosing a contact opens a blank composer. It does not send anything.");
            let find=ui.add_enabled(!self.phone.pending() && form.opening.is_none(),
                egui::Button::new("Find by phone number…"));
            let eligible_group=!self.gap && self.importing.is_none()
                && form.directory.as_ref().is_some_and(|directory|!directory.contacts_incomplete
                    && directory.rows.iter().any(|row|row.group_member.is_some()));
            let create=eligible_group && fresh_activation(ctx,&ui.add_enabled(
                !self.group_create.pending() && form.opening.is_none(),
                egui::Button::new("New WhatsApp group…")));
            (choice,block_choice,ui.button("Cancel").clicked(), fresh_activation(ctx,&find),create,open_self)
        });
        let (choice, block_choice, cancel, find_phone, create_group, open_self) = modal.inner;
        if cancel || modal.should_close() {
            self.close(ctx);
            return None;
        }
        if open_self && let Some(route) = self_route {
            match store.open_whatsapp_self_chat(form.scope, route) {
                Ok(ticket) => {
                    form.opening = Some((Opening::OwnChat, ticket));
                    form.note = None;
                    ctx.request_repaint_after(Duration::from_millis(45));
                }
                Err(_) => form.note = Some("Couldn’t open your own chat. Nothing was sent."),
            }
            return None;
        }
        if let Some(choice) = block_choice {
            if let Some(worker) = session {
                ctx.memory_mut(|memory| memory.surrender_focus(query_id()));
                self.blocking.open(ctx, store, worker, form.scope, choice);
            }
            return None;
        }
        if create_group {
            if let Some(worker) = session {
                ctx.memory_mut(|memory| memory.surrender_focus(query_id()));
                egui::text_edit::TextEditState::default().store(ctx, query_id());
                self.group_create.open(ctx, store, worker);
                ctx.request_repaint();
            }
            return None;
        }
        if find_phone {
            if let Some(worker) = session {
                ctx.memory_mut(|memory| memory.surrender_focus(query_id()));
                egui::text_edit::TextEditState::default().store(ctx, query_id());
                self.phone.open(ctx, store, worker);
                ctx.request_repaint();
            }
            return None;
        }
        if let Some((choice, existing)) = choice {
            match store.open_whatsapp_contact(form.scope, choice) {
                Ok(ticket) => {
                    form.opening = Some((Opening::Contact { existing }, ticket));
                    form.note = None;
                }
                Err(_) => form.note = Some("Couldn’t open this contact. Nothing was sent."),
            }
        }
        if (form.directory.is_none() && !form.read_failed)
            || form.read.is_some()
            || form.opening.is_some()
            || self.importing.is_some()
            || self.gap_ticket.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(45));
        }
        None
    }
}

fn query_id() -> Id {
    Id::new("whatsapp-contact-query")
}
