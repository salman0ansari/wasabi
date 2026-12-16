//! SQLite search and historical context are projections, separate from the
//! latest chat page and composer draft. Dropped tickets cannot update either.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use wasabi_backend::{
    Delivery, MessageContext, SearchPage, SearchText, SearchVisibility, VisibleSearchCursor,
    VisibleSearchPage, VisibleSearchText,
};

use super::{
    Chat, DurableText, Error, LatestRead, LocalApplication, Message, Model, PAGE_LIMIT, Row, Ticket,
};

mod earlier;

const MATCH_PAGE: usize = 20;
const MAX_SHOWN: usize = 200;
const MAX_SCOPES: usize = 64;
const MAX_PENDING: usize = 4;
const RADIUS: usize = 12;
const DEBOUNCE: Duration = Duration::from_millis(130);

pub(crate) struct Hit {
    pub chat: u64,
    pub message: Message,
}

#[derive(Default)]
pub(super) struct Search {
    query: String,
    global: bool,
    scope: Vec<u64>,
    rows: Vec<Hit>,
    next: Option<i64>,
    error: Option<&'static str>,
    wake: Option<Instant>,
    batch: Option<Batch>,
    partition: Option<Partition>,
}

struct Partition {
    visibility: SearchVisibility,
    revision: u64,
    next: Option<VisibleSearchCursor>,
    read: Option<Ticket<VisibleSearchPage>>,
    unloaded: bool,
}

struct Batch {
    before: Option<i64>,
    next_scope: usize,
    reads: Vec<Ticket<SearchPage>>,
    latest: Vec<Row>,
    more: bool,
    global_next: Option<i64>,
}

impl Search {
    /// A local accepted text write can change matches/tokens without changing
    /// the query, scope or partition epoch. Discard any older result/cursor;
    /// the next bounded read is behind the accepted command on the same actor.
    pub(super) fn invalidate_after_text_write(&mut self, now: Instant) {
        self.rows.clear();
        self.next = None;
        self.batch = None;
        self.wake = None;
        if let Some(partition) = &mut self.partition {
            partition.next = None;
            partition.read = None;
            partition.unloaded = false;
        }
        if self.query.is_empty() || (self.partition.is_none() && self.scope.is_empty()) {
            return;
        }
        if self.query.len() > 512
            || self.query.split_whitespace().nth(16).is_some()
            || (self.partition.is_none() && !self.global && self.scope.len() > MAX_SCOPES)
        {
            return;
        }
        self.error = None;
        self.wake = Some(now);
    }

    fn update(&mut self, query: &str, global: bool, mut scope: Vec<u64>, now: Instant) {
        let query = query.trim();
        scope.sort_unstable();
        scope.dedup();
        if self.partition.is_none()
            && self.query == query
            && self.global == global
            && self.scope == scope
        {
            return;
        }
        *self = Self {
            query: query.into(),
            global,
            scope,
            ..Self::default()
        };
        if self.query.is_empty() || self.scope.is_empty() {
            return;
        }
        if !global && self.scope.len() > MAX_SCOPES {
            self.error = Some("Too many chats for this filter. Try All or a narrower filter.");
        } else if self.query.len() > 512 || self.query.split_whitespace().nth(16).is_some() {
            self.error = Some("Use up to 16 search terms and 512 bytes.");
        } else {
            self.wake = Some(now + DEBOUNCE);
        }
    }

    fn update_partition(
        &mut self,
        query: &str,
        visibility: SearchVisibility,
        revision: u64,
        mut scope: Vec<u64>,
        now: Instant,
    ) {
        let query = query.trim();
        scope.sort_unstable();
        scope.dedup();
        if self.query == query
            && self.scope == scope
            && self
                .partition
                .as_ref()
                .is_some_and(|p| p.visibility == visibility && p.revision == revision)
        {
            return;
        }
        *self = Self {
            query: query.to_owned(),
            global: true,
            scope,
            partition: Some(Partition {
                visibility,
                revision,
                next: None,
                read: None,
                unloaded: false,
            }),
            ..Self::default()
        };
        if query.is_empty() {
            return;
        }
        if query.len() > 512 || query.split_whitespace().nth(16).is_some() {
            self.error = Some("Use up to 16 search terms and 512 bytes.");
        } else {
            self.wake = Some(now + DEBOUNCE);
        }
    }

    fn poll_partition(&mut self, app: &LocalApplication, now: Instant) {
        let partition = self.partition.as_mut().expect("partition query");
        if self.wake.is_some_and(|time| time <= now) {
            self.wake = None;
            match app.search_visible_messages(VisibleSearchText {
                query: &self.query,
                conversation: None,
                before: partition.next,
                limit: MATCH_PAGE,
                visibility: partition.visibility,
            }) {
                Ok(ticket) => partition.read = Some(ticket),
                Err(Error::QueueFull) => self.error = Some("Search is busy. Try again."),
                Err(Error::Local(wasabi_backend::Error::Invalid(_))) => {
                    self.error =
                        Some("Use up to 16 search terms and 512 bytes, or restart this view.");
                }
                Err(_) => self.error = Some("Couldn't start local message search."),
            }
        }
        let Some(result) = partition.read.as_ref().and_then(Ticket::poll) else {
            return;
        };
        partition.read = None;
        let Ok(page) = result else {
            self.error = Some("Couldn't load local message results. Try again.");
            return;
        };
        partition.next = page.next;
        partition.unloaded |= page.rows.iter().any(|row| {
            self.scope
                .binary_search(&(row.conversation as u64))
                .is_err()
        });
        self.push_hits(page.rows);
    }

    fn push_hits(&mut self, rows: Vec<Row>) {
        for row in rows {
            if self.rows.len() == MAX_SHOWN {
                break;
            }
            if self.scope.binary_search(&(row.conversation as u64)).is_ok()
                && !self.rows.iter().any(|hit| hit.message.id == row.id as u64)
            {
                self.rows.push(Hit {
                    chat: row.conversation as u64,
                    message: super::project_row(row),
                });
            }
        }
    }

    fn pending(&self) -> bool {
        self.wake.is_some()
            || self.batch.is_some()
            || self.partition.as_ref().is_some_and(|p| p.read.is_some())
    }

    fn has_more(&self) -> bool {
        self.next.is_some() || self.partition.as_ref().is_some_and(|p| p.next.is_some())
    }

    fn start(&mut self, before: Option<i64>) {
        self.error = None;
        self.batch = Some(Batch {
            before,
            next_scope: 0,
            reads: Vec::new(),
            latest: Vec::new(),
            more: false,
            global_next: None,
        });
    }

    fn fail(&mut self, message: &'static str) {
        self.error = Some(message);
        self.batch = None;
    }

    fn poll(&mut self, app: &LocalApplication, now: Instant) {
        if self.partition.is_some() {
            self.poll_partition(app, now);
            return;
        }
        if self.wake.is_some_and(|time| time <= now) {
            self.wake = None;
            self.start(None);
        }
        let Some(batch) = &mut self.batch else { return };
        let streams = if self.global { 1 } else { self.scope.len() };
        while batch.next_scope < streams && batch.reads.len() < MAX_PENDING {
            let conversation = if self.global {
                None
            } else {
                Some(self.scope[batch.next_scope] as i64)
            };
            match app.search_messages(SearchText {
                query: &self.query,
                conversation,
                before: batch.before,
                limit: MATCH_PAGE,
            }) {
                Ok(ticket) => {
                    batch.reads.push(ticket);
                    batch.next_scope += 1;
                }
                Err(Error::QueueFull) => {
                    self.fail("Search is busy. Try again.");
                    return;
                }
                Err(Error::Local(wasabi_backend::Error::Invalid(_))) => {
                    self.fail("Use up to 16 search terms and 512 bytes.");
                    return;
                }
                Err(_) => {
                    self.fail("Couldn't start local message search.");
                    return;
                }
            }
        }
        let mut index = 0;
        while index < batch.reads.len() {
            let Some(result) = batch.reads[index].poll() else {
                index += 1;
                continue;
            };
            batch.reads.swap_remove(index);
            let Ok(page) = result else {
                self.fail("Couldn't load local message results. Try again.");
                return;
            };
            batch.more |= page.next_before.is_some();
            batch.global_next = page.next_before;
            batch.latest.extend(
                page.rows
                    .into_iter()
                    .filter(|row| self.scope.binary_search(&(row.conversation as u64)).is_ok()),
            );
            batch
                .latest
                .sort_unstable_by_key(|row| std::cmp::Reverse(row.id));
            batch.latest.dedup_by_key(|row| row.id);
            batch.more |= batch.latest.len() > MATCH_PAGE;
            batch.latest.truncate(MATCH_PAGE);
        }
        if batch.next_scope != streams || !batch.reads.is_empty() {
            return;
        }
        let batch = self.batch.take().expect("completed batch");
        self.next = if self.global {
            batch.global_next
        } else if batch.more {
            batch.latest.last().map(|row| row.id)
        } else {
            None
        };
        self.push_hits(batch.latest);
    }
}

#[derive(Default)]
pub(super) struct Navigation {
    view: Option<ContextView>,
    pending: Option<TimelineRead>,
    #[cfg(target_os = "linux")]
    linked_quote: Option<LinkedQuoteRead>,
    error: Option<(u64, &'static str)>,
    earlier: earlier::EarlierState,
}
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum QuotePane {
    Timeline,
    Earlier,
    Context(u64),
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct QuoteVisit {
    actor: u128,
    window: u64,
    selection: u64,
    route: wasabi_backend::whatsapp_text::compose_drafts::Route,
    pane: QuotePane,
    source: u64,
    target: u64,
}

#[cfg(target_os = "linux")]
struct LinkedQuoteRead {
    visit: QuoteVisit,
    ticket: Ticket<MessageContext>,
}

struct ContextView {
    chat: Chat,
    anchor: Option<u64>,
    linked_find_highlight: Option<u64>,
    linked_date: bool,
    checkpoint_on_latest: bool,
    phases: HashMap<u64, Delivery>,
    images: std::collections::HashSet<u64>,
}
enum TimelineRead {
    Context {
        chat: u64,
        target: u64,
        ticket: Ticket<MessageContext>,
    },
    Latest {
        chat: u64,
        checkpoint: bool,
        ticket: LatestRead,
    },
    Earlier(earlier::EarlierRead),
}
impl TimelineRead {
    fn chat(&self) -> u64 {
        match self {
            Self::Context { chat, .. } | Self::Latest { chat, .. } => *chat,
            Self::Earlier(read) => read.boundary.chat,
        }
    }
}

impl DurableText {
    #[cfg(target_os = "linux")]
    pub(super) fn project_linked_history_change(
        &mut self,
        delta: &wasabi_backend::whatsapp_text::lifecycle::Delta,
    ) {
        let chat = delta.chat as u64;
        if let Some(view) = &mut self.navigation.view
            && view.chat.id == chat
        {
            super::whatsapp_text::update_linked_rows(&mut view.chat.messages, delta);
            if view.linked_find_highlight == u64::try_from(delta.message).ok() {
                view.linked_find_highlight = None;
            }
        }
        if self
            .navigation
            .linked_quote
            .as_ref()
            .is_some_and(|read| read.visit.route.conversation == delta.chat)
        {
            self.navigation.linked_quote = None;
        }
        if self
            .navigation
            .pending
            .as_ref()
            .is_some_and(|read| read.chat() == chat)
        {
            // No ordered old reply may put changed content back on screen.
            // Keep whatever view is already open, including its scroll owner.
            self.navigation.pending = None;
        }
    }

    pub(crate) fn update_search(
        &mut self,
        query: &str,
        global: bool,
        scope: Vec<u64>,
        now: Instant,
    ) {
        self.search.update(query, global, scope, now);
        self.search.poll(&self.app, now);
    }
    pub(crate) fn update_partition_search(
        &mut self,
        query: &str,
        archived: bool,
        scope: Vec<u64>,
        now: Instant,
    ) {
        let visibility = if archived {
            SearchVisibility::Archived
        } else {
            SearchVisibility::Inbox
        };
        self.search
            .update_partition(query, visibility, self.controls.archive_epoch(), scope, now);
        self.search.poll(&self.app, now);
    }
    pub(crate) fn update_whatsapp_inbox_search(
        &mut self,
        query: &str,
        visibility: SearchVisibility,
        scope: Vec<u64>,
        now: Instant,
    ) {
        self.search
            .update_partition(query, visibility, self.controls.archive_epoch(), scope, now);
        self.search.poll(&self.app, now);
    }
    pub(crate) fn search_rows(&self) -> &[Hit] {
        &self.search.rows
    }
    pub(crate) fn search_has_unloaded_chats(&self) -> bool {
        self.search
            .partition
            .as_ref()
            .is_some_and(|partition| partition.unloaded)
    }
    pub(crate) fn search_waiting(&self) -> bool {
        self.search.pending()
    }
    pub(crate) fn search_error(&self) -> Option<&'static str> {
        self.search.error
    }
    pub(crate) fn search_more(&self) -> bool {
        !self.search_waiting() && self.search.has_more() && !self.search_capped()
    }
    pub(crate) fn search_capped(&self) -> bool {
        self.search.rows.len() == MAX_SHOWN && self.search.has_more()
    }
    pub(crate) fn search_can_retry(&self) -> bool {
        self.search.error.is_some()
            && self.search.query.len() <= 512
            && self.search.query.split_whitespace().nth(16).is_none()
            && !self
                .search
                .query
                .chars()
                .any(|c| c.is_control() && !c.is_whitespace())
            && (self.search.global || self.search.scope.len() <= MAX_SCOPES)
    }
    pub(crate) fn continue_search(&mut self) {
        if !self.search_waiting() && (self.search_more() || self.search_can_retry()) {
            if self.search.partition.is_some() {
                self.search.error = None;
                self.search.wake = Some(Instant::now());
            } else {
                self.search.start(self.search.next);
            }
        }
    }
    pub(crate) fn clear_history_view(&mut self) {
        self.navigation = Navigation::default();
    }
    pub(crate) fn cancel_pending_open(&mut self) {
        #[cfg(target_os = "linux")]
        self.cancel_linked_quote_jump();
        if matches!(self.navigation.pending, Some(TimelineRead::Context { .. })) {
            self.navigation.pending = None;
        }
    }
    pub(crate) fn open_search_hit(&mut self, chat: u64, target: u64) {
        #[cfg(target_os = "linux")]
        self.cancel_linked_quote_jump();
        self.navigation.error = None;
        self.navigation.pending = match self.app.context_around(chat as i64, target as i64, RADIUS)
        {
            Ok(ticket) => Some(TimelineRead::Context {
                chat,
                target,
                ticket,
            }),
            Err(_) => {
                self.navigation.error =
                    Some((chat, "Couldn't request this message. Try opening it again."));
                None
            }
        };
    }
    pub(crate) fn return_latest(&mut self, chat: u64) {
        #[cfg(target_os = "linux")]
        self.cancel_linked_quote_jump();
        self.navigation.error = None;
        #[cfg(target_os = "linux")]
        let page = if let Some(route) = self.whatsapp_saved_route(chat) {
            self.app
                .whatsapp_page_with_previews(route, PAGE_LIMIT, false)
                .map(LatestRead::Linked)
        } else {
            self.app
                .page(chat as i64, None, PAGE_LIMIT)
                .map(LatestRead::Plain)
        };
        #[cfg(not(target_os = "linux"))]
        let page = self
            .app
            .page(chat as i64, None, PAGE_LIMIT)
            .map(LatestRead::Plain);
        self.navigation.pending = match page {
            Ok(ticket) => Some(TimelineRead::Latest {
                chat,
                checkpoint: self
                    .navigation
                    .view
                    .as_ref()
                    .filter(|view| view.chat.id == chat)
                    .is_none_or(|view| view.checkpoint_on_latest),
                ticket,
            }),
            Err(_) => {
                self.navigation.error =
                    Some((chat, "Couldn't request latest messages. Try again."));
                None
            }
        };
    }
    /// Same app-owned latest cache, a separate neutral earlier window.
    /// Never turn a resumed anchor into an exact search hit or its highlight.
    pub(super) fn install_saved_reading_window(
        &mut self,
        current: &Chat,
        anchor: u64,
        context: MessageContext,
    ) -> bool {
        self.install_context_view(current, anchor, context, None)
    }

    pub(super) fn install_starred_window(
        &mut self,
        current: &Chat,
        anchor: u64,
        context: MessageContext,
    ) -> bool {
        if self.install_context_view(current, anchor, context, Some(anchor)) {
            self.navigation.pending = None;
            true
        } else {
            false
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn install_linked_context_window(
        &mut self,
        current: &Chat,
        anchor: u64,
        context: MessageContext,
    ) -> bool {
        if !self.install_context_view(current, anchor, context, Some(anchor)) {
            return false;
        }
        self.navigation.pending = None;
        self.cancel_linked_quote_jump();
        if let Some(view) = &mut self.navigation.view {
            view.linked_find_highlight = Some(anchor);
            view.checkpoint_on_latest = false;
        }
        true
    }

    #[cfg(target_os = "linux")]
    pub(super) fn install_linked_date_window(
        &mut self,
        current: &Chat,
        anchor: u64,
        context: MessageContext,
    ) -> bool {
        if !self.install_linked_context_window(current, anchor, context) {
            return false;
        }
        if let Some(view) = &mut self.navigation.view {
            view.linked_date = true;
        }
        true
    }

    pub(crate) fn linked_date_open(&self, chat: u64) -> bool {
        self.navigation
            .view
            .as_ref()
            .is_some_and(|view| view.chat.id == chat && view.linked_date)
    }

    pub(crate) fn linked_find_highlight(&self, chat: u64) -> Option<u64> {
        self.navigation
            .view
            .as_ref()
            .filter(|view| view.chat.id == chat)?
            .linked_find_highlight
    }

    fn install_context_view(
        &mut self,
        current: &Chat,
        anchor: u64,
        context: MessageContext,
        explicit_hit: Option<u64>,
    ) -> bool {
        if context.anchor as u64 != anchor
            || context.rows.len() > 201
            || !context.rows.iter().any(|row| row.id as u64 == anchor)
            || context
                .rows
                .iter()
                .any(|row| row.id <= 0 || row.conversation as u64 != current.id)
            || !context.rows.windows(2).all(|pair| pair[0].id < pair[1].id)
        {
            return false;
        }
        let mut phases = HashMap::new();
        let mut images = std::collections::HashSet::new();
        let messages = context
            .rows
            .into_iter()
            .map(|row| {
                phases.insert(row.id as u64, row.delivery);
                if row.image.is_some() {
                    images.insert(row.id as u64);
                }
                super::project_row(row)
            })
            .collect();
        let mut chat = current.clone();
        chat.messages = messages;
        chat.draft.clear();
        chat.reply_to = None;
        self.navigation.error = None;
        self.navigation.earlier = earlier::EarlierState::default();
        self.navigation.view = Some(ContextView {
            chat,
            anchor: explicit_hit,
            linked_find_highlight: None,
            linked_date: false,
            checkpoint_on_latest: true,
            phases,
            images,
        });
        true
    }

    pub(super) fn clear_saved_reading_window(&mut self, chat: u64) {
        if self
            .navigation
            .view
            .as_ref()
            .is_some_and(|view| view.chat.id == chat && view.anchor.is_none())
        {
            self.navigation.view = None;
            self.navigation.earlier = earlier::EarlierState::default();
        }
    }

    pub(crate) fn context_chat(&self, chat: u64) -> Option<(&Chat, Option<u64>)> {
        let view = self
            .navigation
            .view
            .as_ref()
            .filter(|view| view.chat.id == chat)?;
        Some((&view.chat, view.anchor))
    }
    pub(super) fn context_is_image(&self, id: u64) -> bool {
        self.navigation
            .view
            .as_ref()
            .is_some_and(|view| view.images.contains(&id))
    }

    pub(super) fn context_phase(&self, id: u64) -> Option<Delivery> {
        self.navigation.view.as_ref()?.phases.get(&id).copied()
    }
    pub(crate) fn history_notice(&self, chat: u64) -> Option<&'static str> {
        #[cfg(target_os = "linux")]
        if self
            .navigation
            .linked_quote
            .as_ref()
            .is_some_and(|read| u64::try_from(read.visit.route.conversation).ok() == Some(chat))
        {
            return Some("Opening quoted message…");
        }
        if let Some(read) = self
            .navigation
            .pending
            .as_ref()
            .filter(|read| read.chat() == chat)
        {
            return Some(match read {
                TimelineRead::Context { .. } => "Opening message context…",
                TimelineRead::Latest { .. } => "Loading latest messages…",
                TimelineRead::Earlier(_) => "Loading earlier messages…",
            });
        }
        if let Some((_, message)) = self.navigation.error.filter(|(id, _)| *id == chat) {
            return Some(message);
        }
        self.context_chat(chat).map(|(_, anchor)| {
            if anchor.is_some() {
                "Message context"
            } else {
                "Earlier history"
            }
        })
    }
    pub(crate) fn history_pending(&self, chat: u64) -> bool {
        #[cfg(target_os = "linux")]
        if self
            .navigation
            .linked_quote
            .as_ref()
            .is_some_and(|read| u64::try_from(read.visit.route.conversation).ok() == Some(chat))
        {
            return true;
        }
        self.navigation
            .pending
            .as_ref()
            .is_some_and(|read| read.chat() == chat)
    }
    /// Run after inbox input and before the timeline paints; only a ticket
    /// owned by the current active chat can still effect a view change.
    pub(crate) fn poll_history_view(&mut self, model: &mut Model) -> bool {
        let Some(read) = &self.navigation.pending else {
            return false;
        };
        let chat = read.chat();
        if model.active_id() != Some(chat) {
            self.navigation.pending = None;
            return false;
        }
        match read {
            TimelineRead::Earlier(_) => return self.poll_earlier(model),
            TimelineRead::Context { ticket, target, .. } => {
                let Some(result) = ticket.poll() else {
                    return true;
                };
                let target = *target;
                self.navigation.pending = None;
                match result {
                    Ok(ctx) if ctx.anchor == target as i64 => {
                        let selected = model.selected();
                        let mut historical = Chat {
                            id: selected.id,
                            name: selected.name.clone(),
                            initials: selected.initials.clone(),
                            about: selected.about.clone(),
                            unread: selected.unread,
                            group: selected.group,
                            pinned: selected.pinned,
                            muted: selected.muted,
                            messages: Vec::with_capacity(ctx.rows.len()),
                            draft: String::new(),
                            reply_to: None,
                        };
                        let mut phases = HashMap::new();
                        let mut images = std::collections::HashSet::new();
                        for row in ctx.rows {
                            phases.insert(row.id as u64, row.delivery);
                            if row.image.is_some() {
                                images.insert(row.id as u64);
                            }
                            historical.messages.push(super::project_row(row));
                        }
                        self.navigation.view = Some(ContextView {
                            chat: historical,
                            anchor: Some(target),
                            linked_find_highlight: None,
                            linked_date: false,
                            checkpoint_on_latest: true,
                            phases,
                            images,
                        });
                        model.jump_to = Some(target);
                    }
                    _ => {
                        self.navigation.error = Some((
                            chat,
                            "Couldn't open this message. The current view was kept.",
                        ))
                    }
                }
            }
            TimelineRead::Latest {
                ticket, checkpoint, ..
            } => {
                let Some(result) = ticket.poll() else {
                    return true;
                };
                let checkpoint = *checkpoint;
                self.navigation.pending = None;
                match result {
                    Ok(page) => {
                        self.replace_latest_page(model.selected_mut(), page);
                        self.navigation.view = None;
                        self.navigation.earlier = earlier::EarlierState::default();
                        model.jump_to = model.selected().messages.last().map(|row| row.id);
                        if checkpoint {
                            self.returned_to_latest(chat);
                        }
                    }
                    Err(_) => {
                        self.navigation.error =
                            Some((chat, "Couldn't load latest messages. Try again."))
                    }
                }
            }
        }
        false
    }
}

#[cfg(target_os = "linux")]
impl DurableText {
    fn quote_visit(
        &self,
        ctx: &eframe::egui::Context,
        model: &Model,
        source: u64,
        target: u64,
    ) -> Option<QuoteVisit> {
        let current = model.active_chat()?;
        let chat = current.id;
        let route = self.whatsapp_compose_route(chat)?;
        if !model.query.trim().is_empty()
            || !crate::inbox::ordinary_linked_route(ctx, self, chat)
            || crate::timeline::find_open(ctx, chat)
            || ctx.memory(|memory| memory.top_modal_layer().is_some())
            || ctx.input(|input| {
                input.viewport().close_requested() || input.key_pressed(eframe::egui::Key::Escape)
            })
        {
            return None;
        }
        let (pane, rows) = match self.context_chat(chat) {
            Some((chat, Some(anchor))) => (QuotePane::Context(anchor), &chat.messages),
            Some((chat, None)) => (QuotePane::Earlier, &chat.messages),
            None => (QuotePane::Timeline, &current.messages),
        };
        if source == target
            || !rows.iter().any(|row| {
                row.id == source && row.reply_to == Some(target) && !row.revoked_on_whatsapp
            })
        {
            return None;
        }
        Some(QuoteVisit {
            actor: self.reading_scope_nonce(),
            window: crate::shell::view_session_id(ctx),
            selection: crate::shell::selection_generation(ctx),
            route,
            pane,
            source,
            target,
        })
    }

    pub(crate) fn begin_linked_quote_jump(
        &mut self,
        ctx: &eframe::egui::Context,
        model: &Model,
        source: u64,
        target: u64,
    ) {
        if self.navigation.pending.is_some() || self.navigation.linked_quote.is_some() {
            return;
        }
        let Some(visit) = self.quote_visit(ctx, model, source, target) else {
            return;
        };
        let (Ok(source_id), Ok(target_id)) = (i64::try_from(source), i64::try_from(target)) else {
            return;
        };
        self.navigation.error = None;
        match self
            .app
            .whatsapp_quote_context(visit.route, source_id, target_id)
        {
            Ok(ticket) => self.navigation.linked_quote = Some(LinkedQuoteRead { visit, ticket }),
            Err(_) => {
                self.navigation.error = Some((
                    visit.route.conversation as u64,
                    "Couldn't open the saved quote.",
                ))
            }
        }
        ctx.request_repaint();
    }

    pub(crate) fn cancel_linked_quote_jump(&mut self) {
        self.navigation.linked_quote = None;
    }

    pub(crate) fn poll_linked_quote_jump(
        &mut self,
        ctx: &eframe::egui::Context,
        model: &mut Model,
        allowed: bool,
    ) -> bool {
        let Some(read) = &self.navigation.linked_quote else {
            return false;
        };
        let visit = read.visit;
        if !allowed
            || self.navigation.pending.is_some()
            || self.quote_visit(ctx, model, visit.source, visit.target) != Some(visit)
        {
            self.cancel_linked_quote_jump();
            return false;
        }
        let Some(result) = read.ticket.poll() else {
            return true;
        };
        self.cancel_linked_quote_jump();
        if let Ok(context) = result
            && self.install_linked_context_window(model.selected(), visit.target, context)
        {
            // Do not reselect, mark read, or set a persistent reading anchor.
            model.jump_to = Some(visit.target);
        } else {
            self.navigation.error = Some((
                visit.route.conversation as u64,
                "Saved quoted message unavailable. The current view was kept.",
            ));
        }
        ctx.request_repaint();
        false
    }
}

#[cfg(test)]
mod tests;
