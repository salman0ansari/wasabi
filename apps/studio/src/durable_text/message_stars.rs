//! SQLite-only star controls. The timeline paints verified metadata and emits
//! a small intent; all exact reads, CAS and history opens use existing tickets.

use std::collections::{BTreeMap, VecDeque};

use eframe::egui::{self, Context, Id};
use wasabi_backend::application::{Error, LocalApplication, Ticket};
use wasabi_backend::message_stars::{StarCursor, StarOutcome, StarPage, StarScope, StarState};
use wasabi_backend::{ConversationId, Error as StoreError, MessageContext, MessageId};

use super::DurableText;

pub(super) mod rail;

const PAGE: usize = 12;
const MARKERS: usize = 100;
const CACHE: usize = 192;
const PREVIEW_CHARS: usize = 90;

#[derive(Clone, Copy)]
pub(crate) enum StarIntent {
    Probe(u64),
    Set(u64, bool),
    OpenSaved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StarMenu {
    Check,
    Checking,
    Saving,
    Retry,
    Ready(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    chat: ConversationId,
    selection: u64,
}

enum Active {
    Lookup {
        id: MessageId,
        reconcile: bool,
        ticket: Ticket<StarState>,
    },
    Write {
        id: MessageId,
        ticket: Ticket<StarOutcome>,
    },
}

#[derive(Default)]
struct Review {
    id: Option<MessageId>,
    ready: Option<StarState>,
    notice: Option<&'static str>,
}

enum Preview {
    Pending,
    Ready(String),
    Unavailable,
    Missing,
}

struct SavedRow {
    id: MessageId,
    preview: Preview,
}

enum SavedAction {
    First,
    Next,
    Retry,
    Open(MessageId),
    Close,
}

#[derive(Default)]
struct Saved {
    pending: Option<Ticket<StarPage>>,
    preview: Option<(MessageId, Ticket<MessageContext>)>,
    rows: Vec<SavedRow>,
    through: Option<StarCursor>,
    retry_at: Option<Option<StarCursor>>,
    next: Option<StarCursor>,
    ready: bool,
    notice: Option<&'static str>,
}

impl Saved {
    fn request(&mut self, app: &LocalApplication, chat: ConversationId, after: Option<StarCursor>) {
        if self.pending.is_some() {
            return;
        }
        self.notice = None;
        self.retry_at = None;
        // Detail reads from the previous page must not be applied to a new one.
        self.preview = None;
        match app.starred_messages(StarScope::Conversation(chat), after, PAGE) {
            Ok(ticket) => {
                self.pending = Some(ticket);
                self.through = after;
            }
            Err(_) => {
                self.retry_at = Some(after);
                self.notice = Some("Couldn't load saved stars. Try again.");
            }
        }
    }

    fn poll(&mut self, app: &LocalApplication, chat: ConversationId) -> Vec<StarState> {
        let mut metadata = Vec::new();
        if let Some(result) = self.pending.as_ref().and_then(Ticket::poll) {
            self.pending = None;
            match result {
                Ok(page) if valid_page(&page, chat, PAGE) => {
                    self.rows = page
                        .rows
                        .iter()
                        .map(|row| SavedRow {
                            id: row.version.message(),
                            preview: Preview::Pending,
                        })
                        .collect();
                    self.ready = true;
                    self.next = page.next;
                    metadata = page.rows;
                }
                Ok(_) => {
                    self.retry_at = Some(self.through);
                    self.notice = Some("Couldn't verify these saved stars.");
                }
                Err(_) => {
                    self.retry_at = Some(self.through);
                    self.notice = Some("Couldn't read saved stars. Try again.");
                }
            }
        }
        if let Some((id, ticket)) = &self.preview
            && let Some(result) = ticket.poll()
        {
            let id = *id;
            self.preview = None;
            if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
                row.preview = match result {
                    Ok(reply) => {
                        snippet(chat, id, reply).map_or(Preview::Unavailable, Preview::Ready)
                    }
                    Err(Error::Local(StoreError::MissingReference)) => Preview::Missing,
                    Err(_) => Preview::Unavailable,
                };
            }
        }
        // Read descriptions only for a single verified page, each by exact id.
        // No whole-history queries, image decode, or preview byte persistence.
        if self.pending.is_none()
            && self.retry_at.is_none()
            && self.preview.is_none()
            && let Some(row) = self
                .rows
                .iter_mut()
                .find(|row| matches!(row.preview, Preview::Pending))
        {
            match app.context_around(chat, row.id, 0) {
                Ok(ticket) => self.preview = Some((row.id, ticket)),
                Err(_) => {
                    row.preview = Preview::Unavailable;
                }
            }
        }
        metadata
    }

    fn repaint(&self) -> bool {
        self.pending.is_some()
            || self.preview.is_some()
            || self.retry_at.is_none()
                && self
                    .rows
                    .iter()
                    .any(|row| matches!(row.preview, Preview::Pending))
    }

    fn show(&self, ctx: &Context) -> Option<SavedAction> {
        let modal = egui::Modal::new(Id::new("sqlite-saved-stars")).show(ctx, |ui| {
            ui.set_min_width(320.);
            ui.set_max_width(400.);
            ui.heading("Saved stars");
            ui.weak("Only in this private SQLite chat");
            ui.add_space(8.);
            let mut action = None;
            if let Some(notice) = self.notice {
                ui.label(notice);
            }
            if self.pending.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading saved stars…");
                });
            } else if self.ready && self.rows.is_empty() && self.retry_at.is_none() {
                ui.label("No starred messages in this chat.");
            }
            egui::ScrollArea::vertical()
                .max_height(312.)
                .show(ui, |ui| {
                    for (index, row) in self.rows.iter().enumerate() {
                        let label = match &row.preview {
                            Preview::Pending => "Loading message preview…",
                            Preview::Ready(label) => label.as_str(),
                            Preview::Unavailable => "Preview unavailable",
                            Preview::Missing => "Message no longer available",
                        };
                        if ui
                            .push_id(row.id, |ui| {
                                ui.add_enabled_ui(!matches!(row.preview, Preview::Missing), |ui| {
                                    ui.add_sized(
                                        [ui.available_width(), 34.],
                                        egui::Button::new(format!("{}  {label}", index + 1)),
                                    )
                                    .on_hover_text("Open this exact message")
                                    .clicked()
                                })
                                .inner
                            })
                            .inner
                        {
                            action = Some(SavedAction::Open(row.id));
                        }
                    }
                });
            ui.add_space(8.);
            ui.horizontal(|ui| {
                if self.retry_at.is_some() && ui.button("Retry").clicked() {
                    action = Some(SavedAction::Retry);
                }
                if self.pending.is_none() && self.retry_at.is_none() {
                    if self.through.is_some() && ui.button("First page").clicked() {
                        action = Some(SavedAction::First);
                    }
                    if self.next.is_some() && ui.button("Next page").clicked() {
                        action = Some(SavedAction::Next);
                    }
                }
                if ui.button("Close").clicked() {
                    action = Some(SavedAction::Close);
                }
            });
            action
        });
        if modal.should_close() {
            Some(SavedAction::Close)
        } else {
            modal.inner
        }
    }
}

fn valid_star(state: StarState, chat: ConversationId, id: MessageId) -> bool {
    state.version.conversation() == chat && state.version.message() == id && id > 0
}

fn valid_page(page: &StarPage, chat: ConversationId, limit: usize) -> bool {
    page.rows.len() <= limit
        && page
            .rows
            .windows(2)
            .all(|rows| rows[0].version.message() > rows[1].version.message())
        && page
            .rows
            .iter()
            .all(|row| row.starred && valid_star(*row, chat, row.version.message()))
}

fn snippet(chat: ConversationId, id: MessageId, context: MessageContext) -> Option<String> {
    if context.anchor != id || context.rows.len() != 1 {
        return None;
    }
    let row = context.rows.into_iter().next()?;
    if row.id != id || row.conversation != chat {
        return None;
    }
    let mut text: String = row
        .body
        .chars()
        .map(|c| {
            if c.is_control() || c.is_whitespace() {
                ' '
            } else {
                c
            }
        })
        .take(PREVIEW_CHARS + 1)
        .collect();
    if let Some((offset, _)) = text.char_indices().nth(PREVIEW_CHARS) {
        text.truncate(offset);
        text.push('…');
    }
    if text.trim().is_empty() {
        #[cfg(target_os = "linux")]
        if row.image.is_some() {
            return Some("Photo".into());
        }
        Some("Saved message".into())
    } else {
        Some(text)
    }
}

#[derive(Default)]
pub(super) struct MessageStars {
    scope: Option<Scope>,
    review: Review,
    work: Option<Active>,
    markers: Option<Ticket<StarPage>>,
    saved: Option<Saved>,
    known: BTreeMap<MessageId, StarState>,
    fifo: VecDeque<MessageId>,
}

impl MessageStars {
    fn select(&mut self, app: &LocalApplication, chat: u64, selection: u64) {
        let scope = i64::try_from(chat)
            .ok()
            .filter(|chat| *chat > 0)
            .map(|chat| Scope { chat, selection });
        if self.scope == scope {
            return;
        }
        // Discard observation for stale views. Accepted writes still drain on
        // the same worker, and are re-read if that exact chat is revisited.
        *self = Self {
            scope,
            ..Self::default()
        };
        if let Some(scope) = scope {
            self.markers = app
                .starred_messages(StarScope::Conversation(scope.chat), None, MARKERS)
                .ok();
        }
    }

    fn remember(&mut self, state: StarState) {
        let id = state.version.message();
        if self
            .known
            .get(&id)
            .is_some_and(|known| known.version.revision() > state.version.revision())
        {
            return;
        }
        if self.known.insert(id, state).is_none() {
            self.fifo.push_back(id);
            if self.fifo.len() > CACHE
                && let Some(first) = self.fifo.pop_front()
            {
                self.known.remove(&first);
            }
        }
    }

    fn probe(
        &mut self,
        app: &LocalApplication,
        chat: ConversationId,
        id: MessageId,
        reconcile: bool,
    ) {
        if reconcile {
            self.known.remove(&id);
            self.fifo.retain(|old| *old != id);
        }
        self.review = Review {
            id: Some(id),
            ..Review::default()
        };
        match app.message_star(chat, id) {
            Ok(ticket) => {
                self.work = Some(Active::Lookup {
                    id,
                    reconcile,
                    ticket,
                })
            }
            Err(_) => self.review.notice = Some("Couldn't read the saved star. Try again."),
        }
    }

    /// True only when the current actor accepted a typed star mutation.
    fn dispatch(&mut self, app: &LocalApplication, intent: StarIntent) -> bool {
        let Some(Scope { chat, .. }) = self.scope else {
            return false;
        };
        match intent {
            StarIntent::OpenSaved => {
                if self.saved.is_none() {
                    let mut saved = Saved::default();
                    saved.request(app, chat, None);
                    self.saved = Some(saved);
                }
            }
            StarIntent::Probe(id) => {
                if self.work.is_none()
                    && let Ok(id) = MessageId::try_from(id)
                {
                    self.probe(app, chat, id, false);
                }
            }
            StarIntent::Set(id, desired) => {
                let Ok(id) = MessageId::try_from(id) else {
                    return false;
                };
                if self.work.is_some() || self.review.id != Some(id) {
                    return false;
                }
                let Some(current) = self
                    .review
                    .ready
                    .filter(|state| valid_star(*state, chat, id) && state.starred != desired)
                else {
                    return false;
                };
                match app.set_message_star(current.version, desired) {
                    Ok(ticket) => {
                        self.review.notice = None;
                        self.work = Some(Active::Write { id, ticket });
                        return true;
                    }
                    Err(Error::QueueFull) => {
                        self.review.notice = Some("Busy. Star change wasn't accepted.")
                    }
                    Err(_) => self.review.notice = Some("Couldn't request a star change."),
                }
            }
        }
        false
    }

    fn snapshot(&self, chat: u64, selection: u64, id: u64) -> (StarMenu, Option<&'static str>) {
        let (Ok(chat), Ok(id)) = (ConversationId::try_from(chat), MessageId::try_from(id)) else {
            return (StarMenu::Check, None);
        };
        if self.scope != Some(Scope { chat, selection }) || self.review.id != Some(id) {
            return (StarMenu::Check, None);
        }
        let menu = match self.work {
            Some(Active::Lookup { .. }) => StarMenu::Checking,
            Some(Active::Write { .. }) => StarMenu::Saving,
            None => self
                .review
                .ready
                .map_or(StarMenu::Retry, |state| StarMenu::Ready(state.starred)),
        };
        (menu, self.review.notice)
    }

    fn glyph(&self, chat: u64, selection: u64, id: u64) -> bool {
        let (Ok(chat), Ok(id)) = (ConversationId::try_from(chat), MessageId::try_from(id)) else {
            return false;
        };
        self.scope == Some(Scope { chat, selection })
            && self.known.get(&id).is_some_and(|state| state.starred)
    }

    fn poll(&mut self, app: &LocalApplication) -> bool {
        let Some(Scope { chat, .. }) = self.scope else {
            return false;
        };
        let mut changed = false;
        if let Some(result) = self.markers.as_ref().and_then(Ticket::poll) {
            self.markers = None;
            if let Ok(page) = result
                && valid_page(&page, chat, MARKERS)
            {
                for state in page.rows {
                    self.remember(state);
                }
                changed = true;
            }
        }
        match self.work.as_ref() {
            Some(Active::Lookup {
                id,
                reconcile,
                ticket,
            }) => {
                if let Some(result) = ticket.poll() {
                    let (id, reconcile) = (*id, *reconcile);
                    self.work = None;
                    changed = true;
                    if let Ok(state) = result
                        && valid_star(state, chat, id)
                    {
                        self.remember(state);
                        self.review.ready = Some(state);
                        self.review.notice =
                            reconcile.then_some("Showing the verified saved state.");
                    } else {
                        self.review.notice = Some("Couldn't verify the saved star. Try again.");
                    }
                }
            }
            Some(Active::Write { id, ticket }) => {
                if let Some(result) = ticket.poll() {
                    let id = *id;
                    self.work = None;
                    changed = true;
                    match result {
                        Ok(outcome) => {
                            let (state, note) = match outcome {
                                StarOutcome::Applied(state) | StarOutcome::Unchanged(state) => {
                                    (state, None)
                                }
                                StarOutcome::Refresh(state) => {
                                    (state, Some("Star changed. Review the saved state."))
                                }
                            };
                            if valid_star(state, chat, id) {
                                self.remember(state);
                                self.review.ready = Some(state);
                                self.review.notice = note;
                            } else {
                                self.probe(app, chat, id, true);
                            }
                        }
                        // Read just once to reconcile; do not send the write again.
                        Err(_) => self.probe(app, chat, id, true),
                    }
                }
            }
            None => {}
        }
        if let Some(saved) = &mut self.saved {
            let states = saved.poll(app, chat);
            changed |= saved.repaint();
            for state in states {
                self.remember(state);
            }
        }
        changed || self.markers.is_some() || self.work.is_some()
    }

    fn show(&mut self, app: &LocalApplication, ctx: &Context) -> Option<(u64, u64)> {
        let Scope { chat, .. } = self.scope?;
        let saved = self.saved.as_mut()?;
        match saved.show(ctx) {
            Some(SavedAction::First) => saved.request(app, chat, None),
            Some(SavedAction::Next) => {
                if let Some(after) = saved.next {
                    saved.request(app, chat, Some(after));
                }
            }
            Some(SavedAction::Retry) => {
                if let Some(after) = saved.retry_at {
                    saved.request(app, chat, after);
                }
            }
            Some(SavedAction::Open(id)) => {
                self.saved = None;
                return Some((chat as u64, id as u64));
            }
            Some(SavedAction::Close) => self.saved = None,
            None => return None,
        }
        ctx.request_repaint();
        None
    }
}

impl DurableText {
    pub(crate) fn message_star_glyph(&self, chat: u64, selection: u64, id: u64) -> bool {
        self.message_stars.glyph(chat, selection, id)
    }

    pub(crate) fn message_star_menu(
        &self,
        chat: u64,
        selection: u64,
        id: u64,
    ) -> (StarMenu, Option<&'static str>) {
        self.message_stars.snapshot(chat, selection, id)
    }

    pub(crate) fn message_stars_open(&self) -> bool {
        self.message_stars.saved.is_some()
    }

    pub(crate) fn leave_message_stars_view(&mut self) {
        // Match the old empty-scope reset without ever handing an invalid
        // conversation ID to the local application.
        if self.message_stars.scope.is_some() {
            self.message_stars = MessageStars::default();
        }
    }

    pub(crate) fn update_message_stars(
        &mut self,
        ctx: &Context,
        chat: u64,
        selection: u64,
        intent: Option<StarIntent>,
    ) {
        self.message_stars.select(&self.app, chat, selection);
        if let Some(intent) = intent
            && self.message_stars.dispatch(&self.app, intent)
        {
            self.starred_rail.refresh_after_accepted_mutation(&self.app);
        }
        if self.message_stars.poll(&self.app) {
            ctx.request_repaint();
        }
    }

    pub(crate) fn show_saved_stars(&mut self, ctx: &Context, selected: u64) {
        if let Some((chat, target)) = self.message_stars.show(&self.app, ctx)
            && chat == selected
        {
            // Reuse the scoped context route; no near-match replacement,
            // timeline clone, archive mutation or synthetic read receipt.
            self.open_search_hit(chat, target);
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests;
