//! Authoritative, local-only archive discovery. This tray holds identity
//! pages, not a second copy of a conversation, draft or timeline.
use std::collections::BTreeSet;

use eframe::egui::Ui;
use wasabi_backend::inbox_state::{ChatSummary, ConversationKind, Cursor, Filter, Page};

use super::{DurableText, Error, Model, Ticket};
use crate::model::Chat;

const ARCHIVE_PAGE: usize = 32;

#[derive(Default)]
pub(super) struct Archive {
    open: bool,
    epoch: u64,
    order: Vec<u64>,
    seen: BTreeSet<u64>,
    history_started: BTreeSet<u64>,
    hydrated: BTreeSet<u64>,
    next: Option<Cursor>,
    pending: Option<Ticket<Page>>,
    first: bool,
    notice: Option<&'static str>,
}

impl Archive {
    fn restart(&mut self, epoch: u64) {
        self.epoch = epoch;
        self.order.clear();
        self.seen.clear();
        self.next = None;
        self.pending = None;
        self.first = self.open;
        self.notice = None;
    }
}

impl DurableText {
    pub(super) fn initialize_archive(&mut self, model: &mut Model) -> bool {
        match self
            .app
            .inbox_page(Filter::Archived, None, ARCHIVE_PAGE)
            .and_then(Ticket::wait)
        {
            Ok(page) => {
                self.attach_archive_page(model, page);
                true
            }
            Err(_) => {
                self.archive.notice = Some("Couldn't read archived chats.");
                false
            }
        }
    }

    fn attach_archive_page(&mut self, model: &mut Model, page: Page) {
        for row in page.rows {
            let Ok(id) = u64::try_from(row.id) else {
                continue;
            };
            if id == 0
                || !row.preferences.archived
                || !self.controls.apply_chat_summary(model, &row)
            {
                continue;
            }
            self.attach_saved_summary(model, id, row);
            self.archive.hydrated.insert(id);
            if self.archive.seen.insert(id) {
                self.archive.order.push(id);
            }
        }
        self.archive.next = page.next;
        self.archive.epoch = self.controls.archive_epoch();
        self.archive.notice = None;
    }

    // Both authoritative trays hydrate the same chat model and worker state.
    pub(super) fn attach_saved_summary(&mut self, model: &mut Model, id: u64, row: ChatSummary) {
        let ChatSummary {
            label,
            kind,
            preferences,
            latest,
            unread,
            ..
        } = row;
        if kind == ConversationKind::FixtureGroup {
            self.attach_saved_group(model, id, label, preferences, latest.is_some(), unread);
        } else if !model.chats.iter().any(|chat| chat.id == id) {
            let initials = label
                .split_whitespace()
                .filter_map(|word| word.chars().next())
                .take(2)
                .flat_map(char::to_uppercase)
                .collect();
            model.chats.push(Chat {
                id,
                name: label,
                initials,
                about: format!("Local chat #{id} · No delivery"),
                unread: usize::try_from(unread).unwrap_or_default(),
                group: false,
                pinned: preferences.pinned,
                muted: preferences.muted,
                messages: Vec::new(),
                draft: String::new(),
                reply_to: None,
            });
            self.chats.entry(id).or_default();
        }
    }

    pub(super) fn poll_archive(&mut self, model: &mut Model) -> bool {
        let epoch = self.controls.archive_epoch();
        if self.archive.epoch != epoch {
            // A newer CAS/read invalidates every earlier page and cursor.
            self.archive.restart(epoch);
            self.cancel_pending_open();
        }
        if let Some(result) = self.archive.pending.as_ref().and_then(Ticket::poll) {
            self.archive.pending = None;
            match result {
                Ok(page) => self.attach_archive_page(model, page),
                Err(_) => self.archive.notice = Some("Couldn't read archived chats."),
            }
        }
        if self.archive.first && self.archive.pending.is_none() {
            self.request_archive_page();
        }

        let mut history_requested = false;
        if let Some(active) = model.active_chat()
            && self.archive.hydrated.contains(&active.id)
            && self.archive.history_started.insert(active.id)
            && let Some(history) = self.chats.get_mut(&active.id)
            && !history.refresh
            && history.read.is_none()
            && active.messages.is_empty()
        {
            history.refresh = true;
            history_requested = true;
        }
        history_requested || self.archive.pending.is_some() || self.archive.first
    }

    fn request_archive_page(&mut self) {
        if self.archive.pending.is_some() {
            return;
        }
        self.archive.first = false;
        match self
            .app
            .inbox_page(Filter::Archived, self.archive.next, ARCHIVE_PAGE)
        {
            Ok(ticket) => {
                self.archive.pending = Some(ticket);
                self.archive.notice = None;
            }
            Err(Error::QueueFull) => {
                self.archive.notice = Some("Saved chats are busy. Try again.");
            }
            Err(_) => self.archive.notice = Some("Couldn't start archive lookup."),
        }
    }

    pub(crate) fn select_archive_tray(&mut self, open: bool) {
        self.archive.open = open;
        self.archive.restart(self.controls.archive_epoch());
        self.cancel_pending_open();
    }

    pub(crate) fn may_discover_archive(&self) -> bool {
        self.controls.has_archived()
    }

    pub(super) fn showing_archive_tray(&self) -> bool {
        self.archive.open
    }

    pub(crate) fn archive_contains(&self, chat: u64, archived: bool) -> bool {
        self.controls.is_archived(chat) == Some(archived)
            && (!archived || self.archive.seen.contains(&chat))
    }

    pub(crate) fn archive_order(&self) -> &[u64] {
        &self.archive.order
    }

    pub(crate) fn archived_locally(&self, chat: u64) -> bool {
        self.controls.is_archived(chat) == Some(true)
    }

    pub(crate) fn archive_unfinished(&self) -> bool {
        self.archive.first || self.archive.pending.is_some() || self.archive.notice.is_some()
    }

    pub(crate) fn more_archived_chats(&self) -> bool {
        self.archive.next.is_some()
    }

    pub(crate) fn archive_page_controls(&mut self, ui: &mut Ui) {
        if self.archive.pending.is_some() || self.archive.first {
            ui.indent("archive-loading", |ui| {
                ui.weak("Reading archived chats…");
            });
        } else if self.archive.notice.is_some() || self.archive.next.is_some() {
            ui.indent("archive-pages", |ui| {
                if let Some(note) = self.archive.notice {
                    ui.weak(note);
                }
                let action = if self.archive.notice.is_some() {
                    "Retry archived chats"
                } else {
                    "Load more archived chats"
                };
                if ui.button(action).clicked() {
                    self.request_archive_page();
                    ui.ctx().request_repaint();
                }
            });
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
