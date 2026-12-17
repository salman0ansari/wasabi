//! Exact words, UTC-date or sender navigation in one locally saved WhatsApp chat.
//! One local actor read at a time; never request or change linked history.
use std::time::{Duration, Instant};

use eframe::egui::{self, Context, Id, Key, Modifiers};
use wasabi_backend::{
    Message, MessageContext,
    application::Ticket,
    whatsapp_text::{compose_drafts::Route, find},
};

use crate::{
    model::Model,
    shell,
    whatsapp_link::{fresh_link_activation, wire},
};

use super::DurableText;

const WAIT: Duration = Duration::from_millis(45);
const DEBOUNCE: Duration = Duration::from_millis(150);
const MAX_HITS: usize = 8 * find::PAGE_SIZE;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Visit {
    actor: u128,
    window: u64,
    selection: u64,
    chat: u64,
    route: Route,
}

impl Visit {
    fn at(ctx: &Context, app: &DurableText, model: &Model) -> Option<Self> {
        let chat = model.active_id()?;
        if app.archived_locally(chat) || !crate::inbox::inbox_scope_allows(ctx, app, chat) {
            return None;
        }
        Some(Self {
            actor: app.reading_scope_nonce(),
            window: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            chat,
            route: app.whatsapp_compose_route(chat)?,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Words,
    Date,
    GroupSender { source: i64, epoch: u64 },
}

fn utc_day(value: &str) -> Option<find::UtcDay> {
    let chars = value.as_bytes();
    if chars.len() != 10
        || !chars.iter().enumerate().all(|(i, ch)| {
            if matches!(i, 4 | 7) {
                *ch == b'-'
            } else {
                ch.is_ascii_digit()
            }
        })
    {
        return None;
    }
    let at = format!("{value}T00:00:00Z")
        .parse::<jiff::Timestamp>()
        .ok()?;
    find::UtcDay::from_midnight_ms(at.as_millisecond())
}

struct View {
    visit: Visit,
    serial: u64,
    revision: u64,
    mode: Mode,
    date: String,
    query: String,
    due: Option<Instant>,
    rows: Vec<Message>,
    sender_context: Option<(MessageContext, bool)>,
    selected: usize,
    next: Option<find::Cursor>,
    notice: Option<&'static str>,
    focus: bool,
}

impl View {
    fn edit(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.rows.clear();
        self.sender_context = None;
        self.selected = 0;
        self.next = None;
        self.notice = None;
        if self.mode == Mode::Date {
            self.due = None; // Dates are explicit, never debounced/autosubmitted.
            return;
        }
        if matches!(self.mode, Mode::GroupSender { .. }) {
            self.due = Some(Instant::now());
            return;
        }
        let query = self.query.trim();
        if query.len() > 512
            || query.split_whitespace().nth(16).is_some()
            || query
                .chars()
                .any(|ch| ch.is_control() && !ch.is_whitespace())
        {
            self.notice = Some("Use up to 16 words and 512 bytes.");
            self.due = None;
        } else {
            self.due = (!query.is_empty()).then(|| Instant::now() + DEBOUNCE);
        }
    }

    fn page(
        &self,
        app: &DurableText,
        cursor: Option<find::Cursor>,
    ) -> Result<Ticket<find::Page>, wasabi_backend::application::Error> {
        match self.mode {
            Mode::GroupSender { source, .. } => {
                app.app
                    .whatsapp_group_sender_page(self.visit.route, source, cursor)
            }
            _ => app
                .app
                .whatsapp_find_page(self.visit.route, self.query.trim(), cursor),
        }
    }

    fn original(
        &self,
        app: &DurableText,
        target: i64,
    ) -> Result<Ticket<MessageContext>, wasabi_backend::application::Error> {
        match self.mode {
            Mode::GroupSender { source, .. } => {
                app.app
                    .whatsapp_group_sender_context(self.visit.route, source, target)
            }
            _ => app
                .app
                .whatsapp_find_context(self.visit.route, self.query.trim(), target),
        }
    }
}

type Stamp = (u64, u64);

enum Read {
    Page {
        stamp: Stamp,
        older: bool,
        ticket: Ticket<find::Page>,
    },
    Open {
        stamp: Stamp,
        target: i64,
        ticket: Ticket<MessageContext>,
    },
    Date {
        stamp: Stamp,
        day: find::UtcDay,
        ticket: Ticket<Option<MessageContext>>,
    },
}

#[derive(Clone, Copy)]
enum Action {
    Stay,
    Close,
    Older,
    Newer,
    Refresh,
    Open,
    Mode(Mode),
    JumpDate(find::UtcDay),
    Back,
}

#[derive(Default)]
pub(super) struct FindPanel {
    view: Option<View>,
    // The token is retired by its stamp, not by throwing away queue custody.
    // At most one page or context command can be outstanding for this owner.
    pending: Option<Read>,
    serial: u64,
}

fn show_sender_context(
    ui: &mut egui::Ui,
    app: &DurableText,
    model: &Model,
    context: &MessageContext,
    modal: Id,
    jump: bool,
) -> Action {
    let ctx = ui.ctx().clone();
    ui.heading("Original saved group message");
    ui.add(egui::Label::new(&model.selected().name).truncate());
    ui.weak("Nearby saved original group texts. Opening this context does not mark messages read.");
    egui::ScrollArea::vertical()
        .id_salt((modal, "saved-sender-context", context.anchor))
        .max_height((ctx.screen_rect().height() - 200.0).clamp(75.0, 420.0))
        .show(ui, |ui| {
            for row in &context.rows {
                let anchor = row.id == context.anchor;
                if anchor {
                    let badge = ui.strong("Selected message");
                    if jump {
                        badge.scroll_to_me(Some(egui::Align::Center));
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    let label = row
                        .group_author
                        .as_ref()
                        .and_then(|author| author.label.as_deref())
                        .unwrap_or("Group participant");
                    ui.weak(label);
                    ui.weak(app.activity_clock().format(row.created_ms).label);
                });
                let body = if !anchor && row.body.len() > 1_200 {
                    format!("{}…", &row.body[..row.body.floor_char_boundary(1_200)])
                } else {
                    row.body.clone()
                };
                ui.label(body);
                ui.separator();
            }
        });
    ui.horizontal_wrapped(|ui| {
        if fresh_link_activation(&ctx, &ui.button("Back to sender messages")) {
            Action::Back
        } else if fresh_link_activation(&ctx, &ui.button("Close")) {
            Action::Close
        } else {
            Action::Stay
        }
    })
    .inner
}

impl FindPanel {
    fn close(&mut self, ctx: &Context) {
        if let Some(view) = self.view.take() {
            let day =
                Id::new(("linked-saved-find", view.visit.window, view.serial)).with("utc-date");
            ctx.memory_mut(|memory| memory.surrender_focus(day));
            egui::text_edit::TextEditState::default().store(ctx, day);
        }
    }

    fn affected(&self, account: wire::Scope, events: &[wire::Mutation]) -> bool {
        self.view.as_ref().is_some_and(|view| {
            let route = view.visit.route;
            route.account == account
                && events
                    .iter()
                    .any(|event| event.peer == route.peer && event.group == route.group)
        })
    }

    fn show(
        &mut self,
        ctx: &Context,
        app: &DurableText,
        model: &Model,
        sender_epoch: Option<u64>,
    ) -> Option<(u64, Mode, MessageContext)> {
        if ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape)) {
            self.close(ctx);
            ctx.request_repaint();
            return None;
        }
        let view = self.view.as_mut()?;
        if Visit::at(ctx, app, model) != Some(view.visit)
            || matches!(view.mode, Mode::GroupSender { epoch, .. } if sender_epoch != Some(epoch))
        {
            self.close(ctx);
            ctx.request_repaint();
            return None;
        }

        let mut ready_open = None;
        if let Some(read) = self.pending.take() {
            let current = (view.serial, view.revision);
            match read {
                Read::Page {
                    stamp,
                    older,
                    ticket,
                } => match ticket.poll() {
                    None => {
                        self.pending = Some(Read::Page {
                            stamp,
                            older,
                            ticket,
                        })
                    }
                    Some(Ok(page)) if stamp == current => {
                        let from = view.rows.len();
                        view.rows
                            .extend(page.rows.into_iter().take(MAX_HITS - from));
                        view.next = page.next;
                        if older && view.rows.len() > from {
                            view.selected = from;
                        }
                    }
                    Some(Err(_)) if stamp == current => {
                        view.notice = Some("Couldn’t read saved matches. Refresh to try again.");
                    }
                    _ => {}
                },
                Read::Open {
                    stamp,
                    target,
                    ticket,
                } => match ticket.poll() {
                    None => {
                        self.pending = Some(Read::Open {
                            stamp,
                            target,
                            ticket,
                        })
                    }
                    Some(Ok(context)) if stamp == current && context.anchor == target => {
                        ready_open = Some((stamp, context));
                    }
                    Some(_) if stamp == current => {
                        view.edit();
                        view.due = None;
                        view.notice =
                            Some("That match is no longer available. Refresh the search.");
                    }
                    _ => {}
                },
                Read::Date { stamp, day, ticket } => match ticket.poll() {
                    None => self.pending = Some(Read::Date { stamp, day, ticket }),
                    Some(Ok(Some(context)))
                        if stamp == current
                            && view.mode == Mode::Date
                            && context.rows.iter().any(|row| {
                                row.id == context.anchor
                                    && row.conversation == view.visit.route.conversation
                                    && day.contains(row.created_ms)
                                    && !row.revoked_on_whatsapp
                            }) =>
                    {
                        ready_open = Some((stamp, context));
                    }
                    Some(Ok(None)) if stamp == current => {
                        view.notice = Some("No saved messages matched that UTC date.");
                    }
                    Some(_) if stamp == current => {
                        view.notice =
                            Some("Couldn’t open that saved date. The current view was kept.");
                    }
                    _ => {}
                },
            }
        }
        if self.pending.is_some() {
            ctx.request_repaint_after(WAIT);
        }

        let busy = self.pending.is_some() || ready_open.is_some() || view.due.is_some();
        let modal_id = Id::new(("linked-saved-find", view.visit.window, view.serial));
        let modal = egui::Modal::new(modal_id).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 32.0).clamp(160.0, 530.0));
            if let Some((context, jump)) = &mut view.sender_context {
                return show_sender_context(ui, app, model, context, modal_id, std::mem::take(jump));
            }
            let sender = matches!(view.mode, Mode::GroupSender { .. });
            ui.heading(if sender { "Saved messages by this sender" } else { "Find in this WhatsApp chat" });
            ui.add(egui::Label::new(&model.selected().name).truncate());
            if sender {
                ui.weak("Original texts already saved from this exact sender in this group. No history is fetched.");
            } else {
                let mode = ui.horizontal_wrapped(|ui| {
                    let mut selected = None;
                    for (mode, caption) in [(Mode::Words, "Words"), (Mode::Date, "Jump to date")] {
                        let option = ui.selectable_label(view.mode == mode, caption);
                        if view.mode != mode && fresh_link_activation(ctx, &option) {
                            selected = Some(mode);
                        }
                    }
                    selected
                }).inner;
                if let Some(mode) = mode {
                    return Action::Mode(mode);
                }
            }
            if view.mode == Mode::Date {
                let field = modal_id.with("utc-date");
                ui.label("Enter a UTC date to open the first saved message on that day.");
                let date = ui.add(egui::TextEdit::singleline(&mut view.date).id(field)
                    .char_limit(10).hint_text("YYYY-MM-DD").desired_width(175.0));
                if view.focus && ui.input(|i| !i.pointer.any_down() && !i.key_down(Key::Enter) && !i.key_down(Key::Space)) {
                    view.focus = false;
                    date.request_focus();
                }
                if date.changed() {
                    view.edit();
                    ctx.request_repaint();
                }
                let day = utc_day(&view.date);
                if !view.date.is_empty() && day.is_none() {
                    ui.weak("Use a valid UTC date as YYYY-MM-DD (1970 or later).");
                }
                if let Some(note) = view.notice {
                    ui.weak(note);
                } else if busy {
                    ui.weak("Checking saved messages…");
                }
                return ui.horizontal_wrapped(|ui| {
                    if ui.button("Close").clicked() {
                        return Action::Close;
                    }
                    let jump = ui.add_enabled(!busy && !date.changed() && day.is_some(),
                        egui::Button::new("Open date in chat"));
                    if fresh_link_activation(ctx, &jump) && let Some(day) = day {
                        return Action::JumpDate(day);
                    }
                    Action::Stay
                }).inner;
            }
            let (step, changed) = if sender {
                (None, false)
            } else {
                let field = modal_id.with("query");
                let step = ui.memory(|memory| memory.has_focus(field)).then(|| {
                    ui.input(|input| input.events.iter().find_map(|event| match event {
                        egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. }
                            if *modifiers == Modifiers::NONE => Some(Action::Older),
                        egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. }
                            if *modifiers == Modifiers::SHIFT => Some(Action::Newer),
                        _ => None,
                    }))
                }).flatten();
                let query = ui.add(egui::TextEdit::singleline(&mut view.query).id(field)
                    .char_limit(512).hint_text("Find saved words").desired_width(ui.available_width()));
                if view.focus && ui.input(|i| !i.pointer.any_down() && !i.key_down(Key::Enter)) {
                    view.focus = false;
                    query.request_focus();
                }
                if step.is_some() {
                    query.request_focus();
                }
                let changed = query.changed();
                if changed {
                    view.edit();
                    ctx.request_repaint();
                }
                (step, changed)
            };
            let ready = !changed && !busy;
            let mut action = Action::Stay;
            if !view.rows.is_empty() {
                let more = if view.next.is_some() { "+" } else { "" };
                ui.weak(format!("Match {} of {}{more} saved", view.selected + 1, view.rows.len()));
                egui::ScrollArea::vertical()
                    .id_salt(("highlighted-match", view.revision, view.selected))
                    .max_height((ctx.screen_rect().height() - 215.0).clamp(75.0, 375.0))
                    .show(ui, |ui| {
                        let row = &view.rows[view.selected];
                        egui::Frame::group(ui.style()).fill(ui.visuals().selection.bg_fill.gamma_multiply(0.22)).show(ui, |ui| {
                            ui.strong(if sender { "Selected text" } else { "Selected match" });
                            if let Some(author) = row.group_author.as_ref().and_then(|author| author.label.as_deref()) {
                                ui.weak(author);
                            }
                            ui.weak(app.activity_clock().format(row.created_ms).label);
                            if let Some(media) = row.received_media { ui.strong(media.declared.kind.label()); }
                            if row.received_media.is_none_or(|media| media.has_caption) {
                                ui.label(&row.body);
                            }
                        });
                    });
            } else if changed || busy {
                ui.label(if sender { "Checking saved group texts…" } else { "Searching saved history…" });
            } else if sender && view.notice.is_none() {
                ui.label(if view.next.is_some() { "No matches in this window. Choose Older messages to look farther back." }
                    else { "No saved original texts found here." });
            } else if !sender && view.query.trim().is_empty() {
                ui.weak("Only messages already saved on this device are searched.");
            } else if view.notice.is_none() {
                ui.label(if view.next.is_some() { "No matches in this page. You can look farther back." } else { "No saved matches." });
            }
            if let Some(notice) = view.notice { ui.weak(notice); }
            let older = ready && ((!view.rows.is_empty() && view.selected + 1 < view.rows.len())
                || (view.next.is_some() && view.rows.len() < MAX_HITS));
            let newer = ready && view.selected > 0;
            if view.rows.len() == MAX_HITS && view.next.is_some() {
                ui.weak(if sender { "This view shows up to 96 saved texts." }
                    else { "This search shows the first 96 saved matches. Refine the words to look farther back." });
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Close").clicked() {
                    action = Action::Close;
                    return;
                }
                let open = ui.add_enabled(ready && !view.rows.is_empty(), egui::Button::new(
                    if sender { "View original" } else { "Open match in chat" }));
                let prev = ui.add_enabled(newer, egui::Button::new(if sender { "Newer messages" } else { "Newer match" }));
                let next = ui.add_enabled(older, egui::Button::new(if sender { "Older messages" } else { "Older match" }));
                let refresh = ui.add_enabled(ready && (sender || !view.query.trim().is_empty()), egui::Button::new("Refresh"));
                action = if fresh_link_activation(ctx, &open) {
                    Action::Open
                } else if fresh_link_activation(ctx, &prev) || (newer && matches!(step, Some(Action::Newer))) {
                    Action::Newer
                } else if fresh_link_activation(ctx, &next) || (older && matches!(step, Some(Action::Older))) {
                    Action::Older
                } else if fresh_link_activation(ctx, &refresh) {
                    Action::Refresh
                } else { Action::Stay };
            });
            action
        });
        if modal.should_close() || matches!(modal.inner, Action::Close) {
            self.close(ctx);
            ctx.request_repaint();
            return None;
        }
        if let Action::Mode(mode) = modal.inner {
            view.mode = mode;
            view.focus = true;
            view.edit();
            ctx.request_repaint();
            return None;
        }
        let stamp = (view.serial, view.revision);
        if let Some((read_stamp, context)) = ready_open
            && read_stamp == stamp
            && Visit::at(ctx, app, model) == Some(view.visit)
        {
            if matches!(view.mode, Mode::GroupSender { .. }) {
                view.sender_context = Some((context, true));
                ctx.request_repaint();
                return None;
            }
            let (chat, mode) = (view.visit.chat, view.mode);
            self.close(ctx);
            ctx.request_repaint();
            return Some((chat, mode, context));
        }
        match modal.inner {
            Action::Newer => {
                view.selected = view.selected.saturating_sub(1);
                ctx.request_repaint();
            }
            Action::Older if view.selected + 1 < view.rows.len() => {
                view.selected += 1;
                ctx.request_repaint();
            }
            Action::Older => {
                let Some(cursor) = view.next else { return None };
                self.pending = match view.page(app, Some(cursor)) {
                    Ok(ticket) => Some(Read::Page {
                        stamp,
                        older: true,
                        ticket,
                    }),
                    Err(_) => {
                        view.notice = Some("Couldn’t read older saved matches.");
                        None
                    }
                };
                ctx.request_repaint();
            }
            Action::Refresh => {
                view.edit();
                ctx.request_repaint();
            }
            Action::Open => {
                if let Some(target) = view.rows.get(view.selected).map(|row| row.id) {
                    self.pending = match view.original(app, target) {
                        Ok(ticket) => Some(Read::Open {
                            stamp,
                            target,
                            ticket,
                        }),
                        Err(_) => {
                            view.notice = Some("Couldn’t open this saved match.");
                            None
                        }
                    };
                    ctx.request_repaint();
                }
            }
            Action::JumpDate(day) => {
                view.notice = None;
                self.pending = match app.app.whatsapp_date_context(view.visit.route, day) {
                    Ok(ticket) => Some(Read::Date { stamp, day, ticket }),
                    Err(_) => {
                        view.notice = Some("Couldn’t look up that saved date.");
                        None
                    }
                };
                ctx.request_repaint();
            }
            Action::Back => {
                view.sender_context = None;
                ctx.request_repaint();
            }
            Action::Stay | Action::Close | Action::Mode(_) => {}
        }
        if self.pending.is_none()
            && let Some(due) = view.due
        {
            let now = Instant::now();
            if due > now {
                ctx.request_repaint_after(due.saturating_duration_since(now));
            } else {
                view.due = None;
                self.pending = match view.page(app, None) {
                    Ok(ticket) => Some(Read::Page {
                        stamp: (view.serial, view.revision),
                        older: false,
                        ticket,
                    }),
                    Err(_) => {
                        view.notice = Some("Couldn’t search saved messages. Refresh to try again.");
                        None
                    }
                };
                ctx.request_repaint();
            }
        }
        None
    }
}

impl DurableText {
    pub(crate) fn linked_find_available(&self, ctx: &Context, model: &Model) -> bool {
        Visit::at(ctx, self, model).is_some()
    }

    pub(crate) fn begin_linked_find(&mut self, ctx: &Context, model: &Model) {
        self.begin_linked_find_mode(ctx, model, Mode::Words);
    }

    pub(crate) fn begin_linked_group_sender(
        &mut self,
        ctx: &Context,
        model: &Model,
        source: u64,
        epoch: u64,
    ) {
        let Some(chat) = model.active_id() else {
            return;
        };
        let Ok(id) = i64::try_from(source) else {
            return;
        };
        if self.linked_find_open()
            || self.linked_find.pending.is_some()
            || self.context_chat(chat).is_some()
            || self.history_pending(chat)
            || !crate::inbox::ordinary_linked_route(ctx, self, chat)
            || !model
                .selected()
                .messages
                .iter()
                .any(|row| row.id == source && self.linked_group_sender_candidate(row))
        {
            return;
        }
        self.begin_linked_find_mode(ctx, model, Mode::GroupSender { source: id, epoch });
    }

    fn begin_linked_find_mode(&mut self, ctx: &Context, model: &Model, mode: Mode) {
        let Some(visit) = Visit::at(ctx, self, model) else {
            return;
        };
        let sender = matches!(mode, Mode::GroupSender { .. });
        if sender && !visit.route.group {
            return;
        }
        let Some(serial) = self.linked_find.serial.checked_add(1) else {
            return;
        };
        self.linked_find.serial = serial;
        self.linked_find.view = Some(View {
            visit,
            serial,
            revision: 0,
            mode,
            date: String::new(),
            query: String::new(),
            due: sender.then(Instant::now),
            rows: Vec::new(),
            sender_context: None,
            selected: 0,
            next: None,
            notice: None,
            focus: true,
        });
        ctx.request_repaint();
    }

    pub(crate) fn linked_find_open(&self) -> bool {
        self.linked_find.view.is_some()
    }

    pub(crate) fn close_linked_find(&mut self, ctx: &Context) {
        self.linked_find.close(ctx);
    }

    pub(crate) fn retire_linked_find(&mut self) {
        let complete = match &self.linked_find.pending {
            Some(Read::Page { ticket, .. }) => ticket.poll().is_some(),
            Some(Read::Open { ticket, .. }) => ticket.poll().is_some(),
            Some(Read::Date { ticket, .. }) => ticket.poll().is_some(),
            None => false,
        };
        if complete {
            self.linked_find.pending = None;
        }
    }

    pub(crate) fn linked_find_affected(
        &self,
        account: wire::Scope,
        events: &[wire::Mutation],
    ) -> bool {
        self.linked_find.affected(account, events)
    }

    pub(crate) fn linked_find_changed_chat(&mut self, chat: i64) {
        if self
            .linked_find
            .view
            .as_ref()
            .is_some_and(|view| view.visit.route.conversation == chat)
        {
            self.invalidate_linked_find();
        }
    }

    pub(crate) fn revoke_changed_group_sender(
        &mut self,
        ctx: &Context,
        account: wire::Scope,
        events: &[wire::Mutation],
    ) {
        if self
            .linked_find
            .view
            .as_ref()
            .is_some_and(|view| matches!(view.mode, Mode::GroupSender { .. }))
            && self.linked_find.affected(account, events)
        {
            // Do not paint an older ready result while intake is still in
            // flight, even if admitting that authenticated change fails.
            self.linked_find.close(ctx);
            ctx.request_repaint();
        }
    }

    pub(crate) fn invalidate_linked_find(&mut self) {
        if let Some(view) = &mut self.linked_find.view {
            view.edit();
        }
    }

    pub(crate) fn linked_find_cover(
        &mut self,
        ctx: &Context,
        model: &mut Model,
        sender_epoch: Option<u64>,
    ) {
        let mut panel = std::mem::take(&mut self.linked_find);
        let choice = panel.show(ctx, self, model, sender_epoch);
        self.linked_find = panel;
        if let Some((chat, mode, context)) = choice
            && model.active_id() == Some(chat)
            && let Ok(anchor) = u64::try_from(context.anchor)
        {
            let opened = match mode {
                Mode::Words => {
                    self.install_linked_context_window(model.selected(), anchor, context)
                }
                Mode::Date => self.install_linked_date_window(model.selected(), anchor, context),
                Mode::GroupSender { .. } => false,
            };
            if opened {
                model.jump_to = Some(anchor);
                ctx.request_repaint();
            }
        }
    }
}
