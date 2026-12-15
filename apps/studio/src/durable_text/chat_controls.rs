//! Pin and mute in the SQLite preview. Widget state reflects a completed
//! command or an authoritative snapshot, never an optimistic checkmark.

use std::collections::BTreeMap;

use eframe::egui::{self, Response, Ui};
use wasabi_backend::application::{Error, LocalApplication, PreferenceResult, Ticket};
use wasabi_backend::inbox_state::{Change, Filter, Page, Preferences};

use crate::model::Model;

const INBOX_LIMIT: usize = 100;

#[derive(Default)]
struct Tracked {
    observed: Preferences,
    read: Option<Ticket<Preferences>>,
    refresh: bool,
    read_failed: bool,
    write: Option<Ticket<PreferenceResult>>,
    notice: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct ChatControls {
    states: BTreeMap<u64, Tracked>,
    inbox: Option<Ticket<Page>>,
    refresh_inbox: bool,
    inbox_notice: Option<&'static str>,
}

impl ChatControls {
    pub(super) fn initialize(
        &mut self,
        app: &LocalApplication,
        model: &mut Model,
    ) -> Result<(), Error> {
        for chat in &model.chats {
            self.states.entry(chat.id).or_default();
        }
        let page = app.inbox_page(Filter::Inbox, None, INBOX_LIMIT)?.wait()?;
        self.apply_page(model, page);
        Ok(())
    }

    pub(super) fn applying(&self) -> bool {
        self.states.values().any(|state| state.write.is_some())
    }

    pub(super) fn notice(&self, id: u64) -> Option<&'static str> {
        self.states
            .get(&id)
            .and_then(|state| state.notice)
            .or(self.inbox_notice)
    }

    pub(super) fn track_inserted_group(&mut self, id: u64, observed: Preferences) {
        self.states.entry(id).or_insert_with(|| Tracked {
            observed,
            ..Tracked::default()
        });
    }

    pub(super) fn mark_inbox_dirty(&mut self) {
        self.refresh_inbox = true;
    }

    fn observe(state: &mut Tracked, model: &mut Model, id: u64, prefs: Preferences) {
        if prefs.revision < state.observed.revision {
            return;
        }
        state.observed = prefs;
        if let Some(chat) = model.chats.iter_mut().find(|chat| chat.id == id) {
            chat.pinned = prefs.pinned;
            chat.muted = prefs.muted;
        }
    }

    fn apply_page(&mut self, model: &mut Model, page: Page) {
        let mut rank = BTreeMap::new();
        for (index, row) in page.rows.into_iter().enumerate() {
            let id = row.id as u64;
            if let Some(state) = self.states.get_mut(&id) {
                rank.insert(id, index);
                Self::observe(state, model, id, row.preferences);
            }
        }
        // Preserve identities, drafts and timelines. The backend controls
        // pinned and recency order. The scoped preview does not offer archive.
        model
            .chats
            .sort_by_key(|chat| rank.get(&chat.id).copied().unwrap_or(usize::MAX));
    }

    fn submit(&mut self, app: &LocalApplication, id: u64, change: Change) {
        let Some(state) = self.states.get_mut(&id) else {
            return;
        };
        if state.write.is_some() || state.read.is_some() || state.refresh || state.observed.archived
        {
            return;
        }
        match app.update_conversation(id as i64, state.observed.revision, change) {
            Ok(ticket) => {
                state.write = Some(ticket);
                state.notice = Some("Saving chat preferences locally…");
            }
            Err(Error::QueueFull) => {
                state.notice = Some("The local queue is full. Chat preferences were not changed.");
            }
            Err(_) => state.notice = Some("Could not queue the chat preference change."),
        }
    }

    pub(super) fn menu(
        &mut self,
        app: &LocalApplication,
        ui: &mut Ui,
        chat: u64,
        anchor: &Response,
        disabled: bool,
    ) {
        let Some(state) = self.states.get_mut(&chat) else {
            return;
        };
        let popup = anchor.id.with(chat);
        if anchor.clicked() {
            ui.memory_mut(|memory| memory.toggle_popup(popup));
            if ui.memory(|memory| memory.is_popup_open(popup)) && state.write.is_none() {
                state.refresh = true;
                state.read_failed = false;
                state.notice = Some("Reading saved chat preferences…");
                ui.ctx().request_repaint();
            }
        }
        let next = egui::popup_below_widget(
            ui,
            popup,
            anchor,
            egui::PopupCloseBehavior::CloseOnClick,
            |ui| {
                ui.set_min_width(186.0);
                let prefs = state.observed;
                let can_change = !disabled
                    && !prefs.archived
                    && state.write.is_none()
                    && state.read.is_none()
                    && !state.refresh
                    && !state.read_failed;
                let pin = if prefs.pinned {
                    "Unpin chat"
                } else {
                    "Pin chat"
                };
                let mute = if prefs.muted {
                    "Unmute locally"
                } else {
                    "Mute locally"
                };
                let pin_clicked = ui.add_enabled(can_change, egui::Button::new(pin)).clicked();
                let mute_clicked = ui
                    .add_enabled(can_change, egui::Button::new(mute))
                    .clicked();
                ui.separator();
                ui.weak("Local preference only");
                ui.small("Doesn't change device notifications.");
                if prefs.archived {
                    ui.small("Archived outside this preview.");
                }
                if pin_clicked {
                    Some(Change::Pin(!prefs.pinned))
                } else if mute_clicked {
                    Some(Change::Mute(!prefs.muted))
                } else {
                    None
                }
            },
        )
        .flatten();
        if let Some(change) = next {
            self.submit(app, chat, change);
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn poll(&mut self, app: &LocalApplication, model: &mut Model) -> bool {
        let mut pending = false;
        for (&id, state) in &mut self.states {
            if let Some(result) = state.write.as_ref().and_then(Ticket::poll) {
                state.write = None;
                match result {
                    Ok(PreferenceResult::Applied(prefs)) => {
                        Self::observe(state, model, id, prefs);
                        state.notice = None;
                        self.refresh_inbox = true;
                    }
                    Ok(PreferenceResult::Refresh(prefs)) => {
                        Self::observe(state, model, id, prefs);
                        state.notice = Some(
                            "Preferences changed elsewhere. Latest values loaded; retry if needed.",
                        );
                        self.refresh_inbox = true;
                    }
                    Err(_) => {
                        state.notice = Some(
                            "Could not verify the chat change. Open Chat preferences to refresh.",
                        );
                    }
                }
            }
            if let Some(result) = state.read.as_ref().and_then(Ticket::poll) {
                state.read = None;
                match result {
                    Ok(prefs) => {
                        if prefs.revision > state.observed.revision {
                            self.refresh_inbox = true;
                        }
                        Self::observe(state, model, id, prefs);
                        state.notice = None;
                    }
                    Err(_) => {
                        state.read_failed = true;
                        state.notice = Some(
                            "Could not read saved chat preferences. Reopen the menu to try again.",
                        );
                    }
                }
            }
            if state.refresh && state.read.is_none() && state.write.is_none() {
                match app.conversation_preferences(id as i64) {
                    Ok(ticket) => {
                        state.read = Some(ticket);
                        state.refresh = false;
                    }
                    Err(Error::QueueFull) => {}
                    Err(_) => {
                        state.refresh = false;
                        state.read_failed = true;
                        state.notice = Some("Chat preferences are unavailable.");
                    }
                }
            }
            pending |= state.write.is_some() || state.read.is_some() || state.refresh;
        }
        if let Some(result) = self.inbox.as_ref().and_then(Ticket::poll) {
            self.inbox = None;
            match result {
                Ok(page) if !self.refresh_inbox => {
                    self.apply_page(model, page);
                    self.inbox_notice = None;
                }
                Ok(_) => {} // A newer applied command needs a fresher page.
                Err(_) => self.inbox_notice = Some("Could not refresh saved chat order."),
            }
        }
        if self.refresh_inbox && self.inbox.is_none() {
            match app.inbox_page(Filter::Inbox, None, INBOX_LIMIT) {
                Ok(ticket) => {
                    self.inbox = Some(ticket);
                    self.refresh_inbox = false;
                }
                Err(Error::QueueFull) => {}
                Err(_) => {
                    self.refresh_inbox = false;
                    self.inbox_notice = Some("Could not refresh saved chat order.");
                }
            }
        }
        pending || self.inbox.is_some() || self.refresh_inbox
    }
}

#[cfg(test)]
mod tests;
