//! Conversation Favourites are a saved Inbox partition, independent of Pins
//! and message stars. The tray never derives membership from loaded Inbox rows.
use std::collections::BTreeSet;

use eframe::egui::Ui;
use wasabi_backend::inbox_state::{Cursor, Filter, Page};

use super::{DurableText, Error, Model, Ticket};

const PAGE_SIZE: usize = 32;

#[derive(Default)]
pub(super) struct Favourites {
    open: bool,
    epoch: u64,
    next: Option<Cursor>,
    pending: Option<Ticket<Page>>,
    first: bool,
    order: Vec<u64>,
    seen: BTreeSet<u64>,
    lazy_history: BTreeSet<u64>,
    error: Option<&'static str>,
}

impl Favourites {
    fn restart(&mut self, epoch: u64) {
        self.epoch = epoch;
        self.next = None;
        self.pending = None;
        self.first = self.open;
        self.order.clear();
        self.seen.clear();
        self.error = None;
    }
}

impl DurableText {
    pub(crate) fn is_linked_favourite(&self, chat: u64) -> bool {
        self.is_whatsapp_chat(chat) && self.controls.is_favourite(chat)
    }

    pub(crate) fn select_favourites_tray(&mut self, open: bool) {
        self.favourites.open = open;
        self.favourites.restart(self.controls.favourites_epoch());
        self.cancel_pending_open();
    }

    pub(super) fn poll_favourites(&mut self, model: &mut Model) -> bool {
        // A page describes the membership and sort keys that existed when
        // its request began. Never append it after observing a newer key.
        let epoch = self.controls.favourites_epoch();
        let was_open = self.favourites.open;
        if self.favourites.epoch != epoch {
            self.favourites.restart(epoch);
        }
        if was_open {
            if let Some(result) = self.favourites.pending.as_ref().and_then(Ticket::poll) {
                self.favourites.pending = None;
                match result {
                    Ok(page) => self.attach_favourites_page(model, page),
                    Err(_) => self.favourites.error = Some("Couldn't load Favourites."),
                }
            }
            if self.favourites.first && self.favourites.pending.is_none() {
                self.request_favourites_page();
            }
        }
        let mut read_history = false;
        if let Some(active) = model.active_chat()
            && self.favourites.lazy_history.remove(&active.id)
            && active.messages.is_empty()
            && let Some(chat) = self.chats.get_mut(&active.id)
            && chat.read.is_none()
        {
            chat.refresh = true;
            read_history = true;
        }
        read_history || self.favourites.pending.is_some() || self.favourites.first
    }

    fn attach_favourites_page(&mut self, model: &mut Model, page: Page) {
        for row in page.rows {
            let Ok(id) = u64::try_from(row.id) else {
                continue;
            };
            if id == 0
                || row.preferences.archived
                || !row.preferences.favourite
                || !self.controls.apply_chat_summary(model, &row)
                || !self.controls.is_favourite(id)
            {
                continue;
            }
            if row.latest.is_some() && !model.chats.iter().any(|chat| chat.id == id) {
                self.favourites.lazy_history.insert(id);
            }
            self.attach_saved_summary(model, id, row);
            if self.favourites.seen.insert(id) {
                self.favourites.order.push(id);
            }
        }
        self.favourites.next = page.next;
        self.favourites.epoch = self.controls.favourites_epoch();
        self.favourites.error = None;
    }

    fn request_favourites_page(&mut self) {
        if !self.favourites.open || self.favourites.pending.is_some() {
            return;
        }
        self.favourites.first = false;
        match self
            .app
            .inbox_page(Filter::Favourites, self.favourites.next, PAGE_SIZE)
        {
            Ok(ticket) => {
                self.favourites.pending = Some(ticket);
                self.favourites.error = None;
            }
            Err(Error::QueueFull) => self.favourites.error = Some("Local storage is busy."),
            Err(_) => self.favourites.error = Some("Couldn't start loading Favourites."),
        }
    }

    pub(crate) fn favourites_order(&self) -> &[u64] {
        &self.favourites.order
    }

    pub(crate) fn favourites_unfinished(&self) -> bool {
        self.favourites.first
            || self.favourites.pending.is_some()
            || self.favourites.error.is_some()
    }

    pub(crate) fn favourites_page_controls(&mut self, ui: &mut Ui, interactive: bool) {
        ui.indent("favourite-pages", |ui| {
            if self.favourites.pending.is_some() || self.favourites.first {
                ui.weak("Reading Favourites…");
            } else {
                if let Some(error) = self.favourites.error {
                    ui.weak(error);
                }
                let action = if self.favourites.error.is_some() {
                    Some("Retry Favourites")
                } else {
                    self.favourites.next.map(|_| "Load more Favourites")
                };
                if let Some(action) = action
                    && ui
                        .add_enabled(interactive, eframe::egui::Button::new(action))
                        .clicked()
                {
                    self.request_favourites_page();
                    ui.ctx().request_repaint();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests;
