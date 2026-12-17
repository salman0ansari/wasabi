//! Local conversation preferences in the SQLite preview. Widget state reflects a completed
//! command or an authoritative snapshot, never an optimistic checkmark.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

use eframe::egui::{self, Response, Ui};
use wasabi_backend::application::{Error, LocalApplication, PreferenceResult, Ticket};
use wasabi_backend::inbox_state::{Change, ChatSummary, Filter, Page, Preferences};

use super::unread::{Badge, Snapshot};
use crate::model::Model;
#[cfg(target_os = "linux")]
use wasabi_backend::whatsapp_text::compose_drafts::Route;

const INBOX_LIMIT: usize = 100;
const SUMMARY_LIMIT: usize = 4;
const CONFLICT: &str = "Preferences changed elsewhere. Latest values loaded; retry if needed.";

#[derive(Default)]
struct Tracked {
    observed: Preferences,
    verified: bool,
    read: Option<Ticket<ChatSummary>>,
    unread: Option<Snapshot>,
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
    inbox_order_dirty: bool,
    inbox_head: BTreeSet<u64>,
    inbox_notice: Option<&'static str>,
    archive_epoch: u64,
    favourites_epoch: u64,
}

enum MenuAction {
    Preference(Change),
    Open(ChatMenu),
}

pub(super) enum ChatMenu {
    Gallery,
    Rename,
    SavedPdfs,
    #[cfg(target_os = "linux")]
    SavedSendStatus,
}

pub(super) struct MenuAvailability {
    pub(super) disabled: bool,
    pub(super) gallery: bool,
    pub(super) rename: bool,
    pub(super) saved_pdfs: bool,
    #[cfg(target_os = "linux")]
    pub(super) saved_send_status: bool,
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
        // First page absence is not a membership signal. Resolve the
        // bounded startup model's remaining identities directly.
        let unresolved: Vec<_> = self
            .states
            .iter()
            .filter_map(|(&id, state)| (!state.verified).then_some(id))
            .collect();
        for id in unresolved {
            let row = app.conversation_summary(id as i64)?.wait()?;
            self.apply_chat_summary(model, &row);
        }
        self.inbox_order_dirty = false;
        self.merge_verified_inbox_order(model);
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
            verified: true,
            refresh: true,
            ..Tracked::default()
        });
    }

    pub(super) fn track_discovered_direct(&mut self, id: u64) {
        let state = self.states.entry(id).or_default();
        if !state.verified {
            state.refresh = true;
        }
    }

    pub(super) fn archive_epoch(&self) -> u64 {
        self.archive_epoch
    }

    pub(super) fn favourites_epoch(&self) -> u64 {
        self.favourites_epoch
    }

    pub(super) fn is_favourite(&self, id: u64) -> bool {
        self.states.get(&id).is_some_and(|state| {
            state.verified && state.observed.favourite && !state.observed.archived
        })
    }

    pub(super) fn is_archived(&self, id: u64) -> Option<bool> {
        self.states
            .get(&id)
            .filter(|state| state.verified)
            .map(|state| state.observed.archived)
    }

    pub(super) fn has_archived(&self) -> bool {
        self.states
            .values()
            .any(|state| state.verified && state.observed.archived)
    }

    pub(super) fn unread_badge(&self, id: u64) -> Option<Badge> {
        self.states.get(&id)?.unread.map(Snapshot::badge)
    }

    pub(super) fn unread_loading(&self, id: u64) -> bool {
        self.states
            .get(&id)
            .is_some_and(|state| state.refresh || state.read.is_some())
    }

    pub(super) fn mark_inbox_dirty(&mut self) {
        self.refresh_inbox = true;
    }

    #[cfg(target_os = "linux")]
    pub(super) fn invalidate_incoming_summary(&mut self, id: u64) {
        if self.is_favourite(id) {
            // Sorting by latest means even unchanged preferences require the
            // open Favourites controller to discard its older page/cursor.
            self.favourites_epoch = self.favourites_epoch.wrapping_add(1);
        }
        if let Some(state) = self.states.get_mut(&id) {
            state.read = None;
            state.unread = None;
            state.read_failed = false;
            state.refresh = true;
        }
        self.inbox = None;
        self.mark_inbox_dirty();
    }

    pub(super) fn refresh_summary(&mut self, id: u64) {
        if let Some(state) = self.states.get_mut(&id) {
            state.refresh = true;
            state.read_failed = false;
        }
    }

    pub(super) fn apply_chat_summary(&mut self, model: &mut Model, row: &ChatSummary) -> bool {
        let state = self.states.entry(row.id as u64).or_default();
        if row.preferences.revision < state.observed.revision {
            return false;
        }
        if Self::observe_summary(state, model, row, &mut self.favourites_epoch) {
            self.archive_epoch = self.archive_epoch.wrapping_add(1);
        }
        self.inbox_order_dirty = true;
        true
    }

    fn observe_summary(
        state: &mut Tracked,
        model: &mut Model,
        row: &ChatSummary,
        favourites_epoch: &mut u64,
    ) -> bool {
        let id = row.id as u64;
        let snapshot = Snapshot::from_summary(row);
        if row.preferences.revision < state.observed.revision
            || state.unread.is_some_and(|prior| {
                prior.revision == snapshot.revision && prior.latest > snapshot.latest
            })
        {
            return false;
        }
        let archive_changed = Self::observe(state, model, id, row.preferences, favourites_epoch);
        if state.observed.favourite
            && !state.observed.archived
            && state.unread.and_then(|row| row.latest) != snapshot.latest
        {
            *favourites_epoch = favourites_epoch.wrapping_add(1);
        }
        state.unread = Some(snapshot);
        if let Some(chat) = model.chats.iter_mut().find(|chat| chat.id == id) {
            chat.unread = snapshot.count;
        }
        archive_changed
    }

    fn observe(
        state: &mut Tracked,
        model: &mut Model,
        id: u64,
        prefs: Preferences,
        favourites_epoch: &mut u64,
    ) -> bool {
        if prefs.revision < state.observed.revision {
            return false;
        }
        let archive_changed = prefs.archived != state.observed.archived;
        let before = (state.verified && state.observed.favourite && !state.observed.archived)
            .then_some(state.observed.pinned);
        let after = (prefs.favourite && !prefs.archived).then_some(prefs.pinned);
        if before != after {
            *favourites_epoch = favourites_epoch.wrapping_add(1);
        }
        state.verified = true;
        state.observed = prefs;
        if let Some(chat) = model.chats.iter_mut().find(|chat| chat.id == id) {
            chat.pinned = prefs.pinned;
            chat.muted = prefs.muted;
        }
        archive_changed
    }

    fn apply_page(&mut self, model: &mut Model, page: Page) {
        let mut rank = BTreeMap::new();
        for (index, row) in page.rows.into_iter().enumerate() {
            let id = row.id as u64;
            if let Some(state) = self.states.get_mut(&id) {
                rank.insert(id, index);
                if Self::observe_summary(state, model, &row, &mut self.favourites_epoch) {
                    self.archive_epoch = self.archive_epoch.wrapping_add(1);
                }
            }
        }
        // Preserve identities, drafts and timelines. The backend controls
        // pinned and recency order for ordinary chats.
        model
            .chats
            .sort_by_key(|chat| rank.get(&chat.id).copied().unwrap_or(usize::MAX));
        self.inbox_head = rank.into_keys().collect();
        self.inbox_order_dirty = true;
    }

    fn merge_verified_inbox_order(&self, model: &mut Model) -> bool {
        // Keep the actor's authoritative first-page order. Merge the remaining
        // loaded rows by the same rank using accepted local summaries: pinned
        // first, newest saved message ID first, then conversation ID.
        let known: Vec<_> = model
            .chats
            .iter()
            .enumerate()
            .filter_map(|(slot, chat)| {
                if self.inbox_head.contains(&chat.id) {
                    return None;
                }
                let state = self.states.get(&chat.id)?;
                let summary = state.unread?;
                (state.verified
                    && !state.observed.archived
                    && !state.read_failed
                    && state.write.is_none()
                    && summary.revision == state.observed.revision)
                    .then_some((
                        slot,
                        (
                            Reverse(state.observed.pinned),
                            Reverse(summary.latest.unwrap_or(0)),
                            chat.id,
                        ),
                    ))
            })
            .collect();
        if known.windows(2).all(|pair| pair[0].1 <= pair[1].1) {
            return false;
        }
        let mut ranked: Vec<_> = known.iter().map(|(_, rank)| *rank).collect();
        ranked.sort_unstable();
        let mut destination: BTreeMap<_, _> = model
            .chats
            .iter()
            .enumerate()
            .map(|(slot, chat)| (chat.id, slot))
            .collect();
        // Only use the known rows' slots. An archive, stale revision or
        // missing summary is not evidence of recency or empty history.
        for ((slot, _), (_, _, chat)) in known.into_iter().zip(ranked) {
            destination.insert(chat, slot);
        }
        model.chats.sort_by_key(|chat| destination[&chat.id]);
        true
    }

    fn submit(&mut self, app: &LocalApplication, id: u64, change: Change) {
        let Some(state) = self.states.get_mut(&id) else {
            return;
        };
        if !state.verified
            || state.write.is_some()
            || state.read.is_some()
            || state.refresh
            || (state.observed.archived && !matches!(change, Change::Archive(false)))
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
        availability: MenuAvailability,
    ) -> Option<ChatMenu> {
        let state = self.states.get_mut(&chat)?;
        let popup = anchor.id.with(chat);
        if !ui.is_enabled() {
            // A previously opened popup is not a second input surface
            // while a gallery, saved-star modal, or other overlay owns it.
            ui.memory_mut(|memory| {
                if memory.is_popup_open(popup) {
                    memory.close_popup();
                }
            });
            return None;
        }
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
                let can_write = !availability.disabled
                    && state.verified
                    && state.write.is_none()
                    && state.read.is_none()
                    && !state.refresh
                    && !state.read_failed;
                let can_change = can_write && !prefs.archived;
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
                let archive = if prefs.archived {
                    "Restore to chats"
                } else {
                    "Archive locally"
                };
                let archive_clicked = ui
                    .add_enabled(can_write, egui::Button::new(archive))
                    .clicked();
                let favourite = if prefs.favourite {
                    "Remove from Favourites"
                } else {
                    "Add to Favourites"
                };
                let favourite_clicked = !prefs.archived
                    && ui
                        .add_enabled(can_change, egui::Button::new(favourite))
                        .clicked();
                let unread = state
                    .unread
                    .filter(|unread| unread.revision == prefs.revision);
                let unread_change = if prefs.archived {
                    None
                } else if let Some(unread) = unread {
                    let (label, change) = unread.action();
                    ui.add_enabled(can_change, egui::Button::new(label))
                        .clicked()
                        .then_some(MenuAction::Preference(change))
                } else {
                    ui.weak(if state.refresh || state.read.is_some() {
                        "Checking local unread status…"
                    } else {
                        "Unread status unavailable"
                    });
                    None
                };
                let rename = availability.rename
                    && ui
                        .add_enabled(
                            can_change,
                            egui::Button::new(super::local_chat_rename::ACTION),
                        )
                        .clicked();
                ui.separator();
                let gallery = ui
                    .add_enabled(
                        availability.gallery,
                        egui::Button::new(super::gallery::ACTION).min_size(egui::vec2(112., 28.)),
                    )
                    .clicked();
                let saved_pdfs = availability.saved_pdfs
                    && ui
                        .add_enabled(can_change, egui::Button::new(super::pdf_tray::ACTION))
                        .clicked();
                #[cfg(target_os = "linux")]
                if availability.saved_send_status && !availability.disabled {
                    let review = ui.button(super::linked_send_review::ACTION);
                    if crate::whatsapp_link::fresh_link_activation(ui.ctx(), &review) {
                        return Some(MenuAction::Open(ChatMenu::SavedSendStatus));
                    }
                }
                ui.separator();
                ui.weak("Local preference only");
                ui.small("Doesn't change device notifications.");
                if archive_clicked {
                    Some(MenuAction::Preference(Change::Archive(!prefs.archived)))
                } else if pin_clicked {
                    Some(MenuAction::Preference(Change::Pin(!prefs.pinned)))
                } else if mute_clicked {
                    Some(MenuAction::Preference(Change::Mute(!prefs.muted)))
                } else if favourite_clicked {
                    Some(MenuAction::Preference(Change::Favourite(!prefs.favourite)))
                } else if gallery {
                    Some(MenuAction::Open(ChatMenu::Gallery))
                } else if rename {
                    Some(MenuAction::Open(ChatMenu::Rename))
                } else if saved_pdfs {
                    Some(MenuAction::Open(ChatMenu::SavedPdfs))
                } else {
                    unread_change
                }
            },
        )
        .flatten();
        match next {
            Some(MenuAction::Preference(change)) => {
                self.submit(app, chat, change);
                ui.ctx().request_repaint();
                None
            }
            Some(MenuAction::Open(menu)) => {
                ui.memory_mut(|memory| {
                    if memory.is_popup_open(popup) {
                        memory.close_popup();
                    }
                });
                Some(menu)
            }
            None => None,
        }
    }

    pub(super) fn poll(&mut self, app: &LocalApplication, model: &mut Model) -> bool {
        let mut pending = false;
        let mut reads = self
            .states
            .values()
            .filter(|state| state.read.is_some())
            .count();
        for (&id, state) in &mut self.states {
            if let Some(result) = state.write.as_ref().and_then(Ticket::poll) {
                state.write = None;
                match result {
                    Ok(PreferenceResult::Applied(prefs)) => {
                        if Self::observe(state, model, id, prefs, &mut self.favourites_epoch) {
                            self.archive_epoch = self.archive_epoch.wrapping_add(1);
                        }
                        state.notice = None;
                        state.refresh = true;
                        self.refresh_inbox = true;
                    }
                    Ok(PreferenceResult::Refresh(prefs)) => {
                        if Self::observe(state, model, id, prefs, &mut self.favourites_epoch) {
                            self.archive_epoch = self.archive_epoch.wrapping_add(1);
                        }
                        state.notice = Some(CONFLICT);
                        state.refresh = true;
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
                reads -= 1;
                match result {
                    Ok(row) if row.id == id as i64 => {
                        if row.preferences.revision > state.observed.revision {
                            self.refresh_inbox = true;
                        }
                        if Self::observe_summary(state, model, &row, &mut self.favourites_epoch) {
                            self.archive_epoch = self.archive_epoch.wrapping_add(1);
                        }
                        self.inbox_order_dirty = true;
                        if state.notice != Some(CONFLICT) {
                            state.notice = None;
                        }
                    }
                    _ => {
                        state.read_failed = true;
                        state.notice = Some(
                            "Could not read saved chat preferences. Reopen the menu to try again.",
                        );
                    }
                }
            }
            if reads < SUMMARY_LIMIT
                && state.refresh
                && state.read.is_none()
                && state.write.is_none()
            {
                match app.conversation_summary(id as i64) {
                    Ok(ticket) => {
                        state.read = Some(ticket);
                        state.refresh = false;
                        reads += 1;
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
        let reordered =
            std::mem::take(&mut self.inbox_order_dirty) && self.merge_verified_inbox_order(model);
        pending || self.inbox.is_some() || self.refresh_inbox || reordered
    }
}

#[cfg(target_os = "linux")]
impl super::DurableText {
    /// Current local preference only. Showing this choice never requests a read.
    pub(crate) fn sidebar_favourite(&self, chat: u64) -> Option<(Route, i64, bool)> {
        let route = self.whatsapp_saved_route(chat)?;
        let state = self.controls.states.get(&chat)?;
        (state.verified
            && !state.observed.archived
            && !state.refresh
            && !state.read_failed
            && state.read.is_none()
            && state.write.is_none())
        .then_some((route, state.observed.revision, state.observed.favourite))
    }

    pub(crate) fn apply_sidebar_favourite(&mut self, choice: (Route, i64, bool)) {
        let (route, _, was_favourite) = choice;
        let Ok(chat) = u64::try_from(route.conversation) else {
            return;
        };
        if self.sidebar_favourite(chat) == Some(choice) {
            self.controls
                .submit(&self.app, chat, Change::Favourite(!was_favourite));
        }
    }
}

#[cfg(test)]
mod tests;
