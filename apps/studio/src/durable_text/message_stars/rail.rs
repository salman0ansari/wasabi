//! Nonmodal, SQLite-only Starred sidebar and its scoped Studio handoff.
//! Browsing uses read-only tickets; only an explicit, reverified row click
//! may hand a historical view to the existing saved-chat route.

use std::{collections::BTreeMap, time::Duration};

use crate::{model::Model, shell};
use eframe::egui::{self, Ui};
use wasabi_backend::{
    ConversationId, MessageContext, MessageId,
    application::{LocalApplication, Ticket},
    inbox_state::ChatSummary,
    message_stars::{StarCursor, StarPage, StarRevision, StarScope, StarState},
};

use super::{DurableText, snippet};

const PAGE: usize = 12;
const OPEN_RADIUS: usize = 12;

/// `session` must come from the owning DurableText instance, never from chat
/// IDs, disk paths, or a cached egui value. `pane` changes on each entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::durable_text) struct Pane {
    pub session: u128,
    pub pane: u64,
}

/// Re-read the real shell selection and overlay owner before polling, taking
/// an intent, and applying a verified result in the same frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::durable_text) struct Owner {
    pub pane: Pane,
    pub selection: u64,
    pub active_chat: Option<u64>,
}

#[derive(Clone, Copy)]
struct Older {
    cursor: StarCursor,
    before: MessageId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::durable_text) struct RowAction {
    pane: Pane,
    page: u64,
    star: StarRevision,
}

#[derive(Clone, Copy)]
pub(in crate::durable_text) enum Intent {
    First,
    Next,
    Retry,
    Open(RowAction),
}

pub(in crate::durable_text) struct VerifiedOpen {
    pub owner: Owner,
    /// Exact current typed identity; not a synthetic Model row.
    pub chat: ChatSummary,
    /// The exact historical anchor and bounded same-chat neighbors.
    pub context: MessageContext,
}

#[derive(Default)]
pub(in crate::durable_text) struct Tick {
    pub repaint: bool,
    pub opened: Option<VerifiedOpen>,
}

enum Detail<T> {
    Pending,
    Ready(T),
    Unavailable,
}

struct Entry {
    star: StarRevision,
    preview: Detail<String>,
}

enum DetailRead {
    Chat(ConversationId, Ticket<ChatSummary>),
    Body(StarRevision, Ticket<MessageContext>),
}

enum OpenRead {
    Chat(Ticket<ChatSummary>),
    Context(ChatSummary, Ticket<MessageContext>),
    Star(ChatSummary, MessageContext, Ticket<StarState>),
}

struct Opening {
    owner: Owner,
    action: RowAction,
    read: OpenRead,
}

enum OpeningResult {
    Pending(OpenRead),
    Verified(VerifiedOpen),
    Changed,
    Unavailable,
}

fn exact_context(ctx: &MessageContext, chat: ConversationId, id: MessageId) -> bool {
    id > 0
        && chat > 0
        && ctx.anchor == id
        && ctx.rows.windows(2).all(|rows| rows[0].id < rows[1].id)
        && ctx
            .rows
            .iter()
            .all(|row| row.id > 0 && row.conversation == chat)
        && ctx.rows.iter().any(|row| row.id == id)
        && ctx.rows.iter().filter(|row| row.id < id).count() <= OPEN_RADIUS
        && ctx.rows.iter().filter(|row| row.id > id).count() <= OPEN_RADIUS
}

fn valid_page(page: &StarPage, older: Option<Older>) -> bool {
    page.rows.len() <= PAGE
        && page.next.is_none_or(|_| page.rows.len() == PAGE)
        && page
            .rows
            .windows(2)
            .all(|rows| rows[0].version.message() > rows[1].version.message())
        && page.rows.iter().all(|state| {
            let v = state.version;
            state.starred
                && v.conversation() > 0
                && v.message() > 0
                && v.revision() > 0
                && older.is_none_or(|older| v.message() < older.before)
        })
}

fn step_open(app: &LocalApplication, job: Opening) -> OpeningResult {
    let ver = job.action.star;
    let chat = ver.conversation();
    let id = ver.message();
    match job.read {
        OpenRead::Chat(ticket) => match ticket.poll() {
            None => OpeningResult::Pending(OpenRead::Chat(ticket)),
            Some(Ok(row)) if row.id == chat && row.latest.is_some_and(|latest| latest >= id) => {
                match app.context_around(chat, id, OPEN_RADIUS) {
                    Ok(ticket) => OpeningResult::Pending(OpenRead::Context(row, ticket)),
                    Err(_) => OpeningResult::Unavailable,
                }
            }
            Some(_) => OpeningResult::Unavailable,
        },
        OpenRead::Context(row, ticket) => match ticket.poll() {
            None => OpeningResult::Pending(OpenRead::Context(row, ticket)),
            Some(Ok(ctx)) if exact_context(&ctx, chat, id) => match app.message_star(chat, id) {
                Ok(ticket) => OpeningResult::Pending(OpenRead::Star(row, ctx, ticket)),
                Err(_) => OpeningResult::Unavailable,
            },
            Some(_) => OpeningResult::Unavailable,
        },
        OpenRead::Star(row, ctx, ticket) => match ticket.poll() {
            None => OpeningResult::Pending(OpenRead::Star(row, ctx, ticket)),
            // Equality includes the opaque profile identity and revision.
            Some(Ok(state)) if state.starred && state.version == ver => {
                OpeningResult::Verified(VerifiedOpen {
                    owner: job.owner,
                    chat: row,
                    context: ctx,
                })
            }
            Some(Ok(_)) => OpeningResult::Changed,
            Some(Err(_)) => OpeningResult::Unavailable,
        },
    }
}

#[derive(Default)]
pub(in crate::durable_text) struct StarredRail {
    pane: Option<Pane>,
    page: u64,
    seek: Option<Older>,
    next: Option<Older>,
    read: Option<Ticket<StarPage>>,
    detail: Option<DetailRead>,
    entries: Vec<Entry>,
    chats: BTreeMap<ConversationId, Detail<ChatSummary>>,
    loaded: bool,
    failed: bool,
    notice: Option<&'static str>,
    opening: Option<Opening>,
}

impl StarredRail {
    pub fn enter(&mut self, app: &LocalApplication, pane: Pane) {
        *self = Self {
            pane: Some(pane),
            page: self.page,
            ..Self::default()
        };
        self.request(app, None);
    }

    pub fn leave(&mut self) {
        *self = Self {
            page: self.page,
            ..Self::default()
        };
    }

    pub(super) fn refresh_after_accepted_mutation(&mut self, app: &LocalApplication) {
        if self.pane.is_some() {
            // This is a read behind the accepted write on the same FIFO,
            // not a guessed membership change or a retry of that write.
            // Reuse the viewed boundary and drop all older read/open tickets.
            self.request(app, self.seek);
        }
    }

    fn request(&mut self, app: &LocalApplication, seek: Option<Older>) {
        self.page = self.page.wrapping_add(1);
        self.seek = seek;
        self.next = None;
        self.read = None;
        self.detail = None;
        self.entries.clear();
        self.chats.clear();
        self.loaded = false;
        self.failed = false;
        self.notice = None;
        self.opening = None;
        match app.starred_messages(StarScope::All, seek.map(|seek| seek.cursor), PAGE) {
            Ok(ticket) => self.read = Some(ticket),
            Err(_) => self.fail_page(),
        }
    }

    fn fail_page(&mut self) {
        self.failed = true;
        self.notice = Some("Couldn't read starred messages. Try again.");
    }

    fn accept_page(&mut self, page: StarPage) {
        if !valid_page(&page, self.seek) {
            self.fail_page();
            return;
        }
        self.next = page.next.zip(page.rows.last()).map(|(cursor, row)| Older {
            cursor,
            before: row.version.message(),
        });
        for row in page.rows {
            self.chats
                .entry(row.version.conversation())
                .or_insert(Detail::Pending);
            self.entries.push(Entry {
                star: row.version,
                preview: Detail::Pending,
            });
        }
        self.loaded = true;
        self.notice = None;
    }

    fn poll_list(&mut self, app: &LocalApplication) {
        if let Some(result) = self.read.as_ref().and_then(Ticket::poll) {
            self.read = None;
            match result {
                Ok(page) => self.accept_page(page),
                Err(_) => self.fail_page(),
            }
        }
        if let Some(read) = self.detail.take() {
            match read {
                DetailRead::Chat(id, ticket) => match ticket.poll() {
                    None => self.detail = Some(DetailRead::Chat(id, ticket)),
                    Some(result) => {
                        let slot = self.chats.get_mut(&id).expect("current page chat");
                        *slot = match result {
                            Ok(row) if row.id == id && row.latest.is_some() => Detail::Ready(row),
                            _ => Detail::Unavailable,
                        };
                    }
                },
                DetailRead::Body(ver, ticket) => match ticket.poll() {
                    None => self.detail = Some(DetailRead::Body(ver, ticket)),
                    Some(result) => {
                        let entry = self
                            .entries
                            .iter_mut()
                            .find(|entry| entry.star == ver)
                            .expect("current page star");
                        entry.preview = result
                            .ok()
                            .and_then(|ctx| snippet(ver.conversation(), ver.message(), ctx))
                            .map_or(Detail::Unavailable, Detail::Ready);
                    }
                },
            }
        }
        if self.detail.is_some() || self.opening.is_some() {
            return;
        }
        // At most one detail read outstanding; no unrelated chat/view scans.
        if let Some((&id, state)) = self
            .chats
            .iter_mut()
            .find(|(_, state)| matches!(state, Detail::Pending))
        {
            match app.conversation_summary(id) {
                Ok(ticket) => self.detail = Some(DetailRead::Chat(id, ticket)),
                Err(_) => *state = Detail::Unavailable,
            }
        } else if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| matches!(entry.preview, Detail::Pending))
        {
            let ver = entry.star;
            if !matches!(self.chats.get(&ver.conversation()), Some(Detail::Ready(_))) {
                entry.preview = Detail::Unavailable;
            } else {
                match app.context_around(ver.conversation(), ver.message(), 0) {
                    Ok(ticket) => self.detail = Some(DetailRead::Body(ver, ticket)),
                    Err(_) => entry.preview = Detail::Unavailable,
                }
            }
        }
    }

    fn actionable(&self, action: RowAction) -> bool {
        self.pane == Some(action.pane)
            && action.page == self.page
            && self.loaded
            && self
                .entries
                .iter()
                .any(|entry| entry.star == action.star && matches!(entry.preview, Detail::Ready(_)))
            && matches!(
                self.chats.get(&action.star.conversation()),
                Some(Detail::Ready(chat)) if chat.latest.is_some_and(|latest| latest >= action.star.message())
            )
    }

    pub fn accept(
        &mut self,
        app: &LocalApplication,
        owner: Owner,
        interactive: bool,
        intent: Intent,
    ) {
        if self.pane != Some(owner.pane) || !interactive {
            self.opening = None;
            return;
        }
        match intent {
            Intent::First if self.read.is_none() => self.request(app, None),
            Intent::Next if self.read.is_none() && self.next.is_some() => {
                self.request(app, self.next)
            }
            Intent::Retry if self.failed => self.request(app, self.seek),
            Intent::Open(action) if self.opening.is_none() && self.actionable(action) => {
                self.notice = None;
                match app.conversation_summary(action.star.conversation()) {
                    Ok(ticket) => {
                        self.opening = Some(Opening {
                            owner,
                            action,
                            read: OpenRead::Chat(ticket),
                        })
                    }
                    Err(_) => {
                        self.notice = Some("Couldn't start opening this message. Try again.");
                    }
                }
            }
            _ => {}
        }
    }

    pub fn poll(&mut self, app: &LocalApplication, owner: Owner, interactive: bool) -> Tick {
        if self.pane != Some(owner.pane) {
            self.leave();
            return Tick::default();
        }
        self.poll_list(app);
        let mut opened = None;
        if let Some(job) = self.opening.take()
            && interactive
            && job.owner == owner
            && self.actionable(job.action)
        {
            let action = job.action;
            match step_open(app, job) {
                OpeningResult::Pending(read) => {
                    self.opening = Some(Opening {
                        owner,
                        action,
                        read,
                    })
                }
                OpeningResult::Verified(value) => opened = Some(value),
                OpeningResult::Changed => {
                    self.notice = Some("This star changed. Refresh the list before opening it.");
                    if let Some(entry) = self
                        .entries
                        .iter_mut()
                        .find(|entry| entry.star == action.star)
                    {
                        entry.preview = Detail::Unavailable;
                    }
                }
                OpeningResult::Unavailable => {
                    self.notice = Some("Couldn't verify this message. Your current chat was kept.");
                }
            }
        }
        Tick {
            repaint: self.read.is_some()
                || self.detail.is_some()
                || self.opening.is_some()
                || self
                    .chats
                    .values()
                    .any(|state| matches!(state, Detail::Pending))
                || self
                    .entries
                    .iter()
                    .any(|entry| matches!(entry.preview, Detail::Pending)),
            opened,
        }
    }

    /// Draw only the sidebar contents. No modal, key interception, app state
    /// mutation, or guessed label before the exact typed summary arrives.
    pub fn show(&self, ui: &mut Ui, interactive: bool) -> Option<Intent> {
        let pane = self.pane?;
        ui.add_space(8.0);
        ui.weak("Across local chats, including archived");
        if let Some(notice) = self.notice {
            ui.label(notice);
        }
        if self.read.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading starred messages…");
            });
        } else if self.loaded && self.entries.is_empty() {
            ui.label(if self.seek.is_some() {
                "No more starred messages."
            } else {
                "No starred messages yet."
            });
        }
        if self.opening.is_some() {
            ui.weak("Verifying this saved message…");
        }

        let mut intent = None;
        ui.horizontal_wrapped(|ui| {
            if self.failed
                && ui
                    .add_enabled(interactive, egui::Button::new("Retry"))
                    .clicked()
            {
                intent = Some(Intent::Retry);
            } else if self.loaded {
                let action = if self.seek.is_some() {
                    "First page"
                } else {
                    "Refresh"
                };
                if ui
                    .add_enabled(interactive, egui::Button::new(action))
                    .clicked()
                {
                    intent = Some(Intent::First);
                }
                if self.next.is_some()
                    && ui
                        .add_enabled(interactive, egui::Button::new("Next page"))
                        .clicked()
                {
                    intent = Some(Intent::Next);
                }
            }
        });
        egui::ScrollArea::vertical()
            .id_salt(("global-stars", self.page))
            .show(ui, |ui| {
                for entry in &self.entries {
                    let key = entry.star;
                    let action = RowAction {
                        pane,
                        page: self.page,
                        star: key,
                    };
                    let (name, archived) = match self.chats.get(&key.conversation()) {
                        Some(Detail::Ready(row)) => (row.label.as_str(), row.preferences.archived),
                        Some(Detail::Pending) => ("Reading chat identity…", false),
                        _ => ("Chat unavailable", false),
                    };
                    let preview = match &entry.preview {
                        Detail::Pending => "Reading message preview…",
                        Detail::Unavailable => "Message unavailable",
                        Detail::Ready(value) => value.as_str(),
                    };
                    let clicked = ui
                        .push_id((key.conversation(), key.message()), |ui| {
                            let label = if archived {
                                format!("{name} · Archived")
                            } else {
                                name.into()
                            };
                            ui.add(egui::Label::new(label).truncate());
                            ui.add_enabled(
                                interactive && self.opening.is_none() && self.actionable(action),
                                egui::Button::new(preview).wrap(),
                            )
                            .on_hover_text("Open this exact message")
                            .clicked()
                        })
                        .inner;
                    if clicked {
                        intent = Some(Intent::Open(action));
                    }
                    ui.separator();
                }
            });
        intent
    }
}

impl DurableText {
    pub(crate) fn enter_starred_rail(&mut self) {
        let pane = Pane {
            session: self.reading_scope_nonce(),
            pane: self.starred_rail.page.wrapping_add(1),
        };
        self.starred_rail.enter(&self.app, pane);
    }

    pub(crate) fn leave_starred_rail(&mut self) {
        self.starred_rail.leave();
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn wait_for_starred_activation_for_test(&mut self) {
        for _ in 0..3 {
            let job = self
                .starred_rail
                .opening
                .as_ref()
                .expect("click started opening");
            let owner = job.owner;
            let final_ticket = matches!(job.read, OpenRead::Star(..));
            // The real FIFO worker completes every earlier request before
            // this exact read. Leave the final result unclaimed for Studio.
            self.app
                .conversation_summary(job.action.star.conversation())
                .unwrap()
                .wait()
                .unwrap();
            if final_ticket {
                return;
            }
            assert!(
                self.starred_rail
                    .poll(&self.app, owner, true)
                    .opened
                    .is_none()
            );
        }
        panic!("star opening did not reach its final read");
    }

    pub(crate) fn show_starred_rail(&mut self, ui: &mut Ui, model: &mut Model, interactive: bool) {
        let Some(pane) = self.starred_rail.pane else {
            return;
        };
        let owner = Owner {
            pane: Pane {
                session: self.reading_scope_nonce(),
                ..pane
            },
            selection: shell::selection_generation(ui.ctx()),
            active_chat: model.active_id(),
        };
        if let Some(intent) = self.starred_rail.show(ui, interactive) {
            self.starred_rail
                .accept(&self.app, owner, interactive, intent);
        }
        let Tick { repaint, opened } = self.starred_rail.poll(&self.app, owner, interactive);
        if repaint {
            ui.ctx().request_repaint_after(Duration::from_millis(24));
        }
        let Some(opened) = opened else {
            return;
        };
        // Only this explicit, fully settled row click may change the pane.
        if !interactive
            || opened.owner != owner
            || shell::selection_generation(ui.ctx()) != owner.selection
            || model.active_id() != owner.active_chat
        {
            return;
        }
        let id = opened.chat.id as u64;
        if !self.controls.apply_chat_summary(model, &opened.chat) {
            self.starred_rail.notice = Some("Chat changed. Refresh the list and try again.");
            return;
        }
        let was_known = model.chats.iter().any(|chat| chat.id == id);
        self.attach_saved_summary(model, id, opened.chat);
        let Some(chat) = model.chats.iter().find(|chat| chat.id == id) else {
            return;
        };
        let anchor = opened.context.anchor as u64;
        if self.install_starred_window(chat, anchor, opened.context) {
            if !was_known {
                self.chats.entry(id).or_default().refresh = true;
            }
            shell::open_saved_chat(ui, model, id);
            model.jump_to = Some(anchor);
        }
    }
}

#[cfg(test)]
mod rail_tests;
