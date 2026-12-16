//! Alternate linked Inbox with honest last-observed settings. This is a
//! view over already saved chats; provider actions are separate explicit reviews.
mod settings;

use std::{
    sync::atomic::Ordering,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use eframe::egui::{self, Context, Id};
use wasabi_backend::{
    application::{Error, Ticket},
    whatsapp_text::inbox_settings::{Cursor, Entry, Filter, Page},
};

use crate::{durable_text::DurableText, shell};

use super::{
    Session, Status,
    wire::{Control, InboxObservation, Scope},
};

const REDRAW: Duration = Duration::from_millis(45);

pub(super) struct Batch {
    pub(super) scope: Scope,
    pub(super) sequence: u64,
    pub(super) rows: Vec<InboxObservation>,
}

#[derive(Clone, Copy)]
struct Visit {
    account: Scope,
    actor: u128,
    epoch: u64,
    view: u64,
    selection: u64,
}

impl Visit {
    fn current(&self, ctx: &Context, durable: &DurableText, worker: &Session) -> bool {
        worker.epoch == self.epoch
            && account(worker) == Some(self.account)
            && durable.reading_scope_nonce() == self.actor
            && shell::view_session_id(ctx) == self.view
            && shell::selection_generation(ctx) == self.selection
            && !ctx.input(|input| input.viewport().close_requested())
    }

    fn exact_row(&self, durable: &DurableText, row: &Entry) -> Option<u64> {
        let chat = u64::try_from(row.chat).ok()?;
        let route = durable.whatsapp_chat_route(chat)?;
        (route.account == self.account && route.peer == row.peer && route.group == row.group)
            .then_some(chat)
    }
}

enum Read {
    Dirty,
    Loading(Ticket<Page>),
    Ready(Page),
    Unavailable,
}

struct Visible {
    visit: Visit,
    filter: Filter,
    read: Read,
    suppressed: bool,
}

enum Pending {
    Write(u64, Ticket<()>),
    Ack(u64, bool),
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    account: Option<Scope>,
    pending: Option<Pending>,
    lost: bool,
    gap_write: Option<Ticket<()>>,
    gap_attempted: bool,
    view: Option<Visible>,
    settings: settings::Flow,
}

enum Action {
    Stay,
    Close,
    Filter(Filter),
    Next(Cursor),
    Refresh,
    Open(u64),
    Review(settings::Target),
}

fn account(worker: &Session) -> Option<Scope> {
    match worker.status() {
        Status::Linked(scope) if worker.live.load(Ordering::Acquire) => Some(scope),
        _ => None,
    }
}

impl Panel {
    pub(super) fn available(&self, session: Option<&Session>) -> bool {
        session.and_then(account).is_some()
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn open(&mut self, ctx: &Context, durable: &DurableText, session: Option<&Session>) {
        let Some(worker) = session else {
            return;
        };
        let Some(account) = account(worker) else {
            return;
        };
        self.view = Some(Visible {
            visit: Visit {
                account,
                actor: durable.reading_scope_nonce(),
                epoch: worker.epoch,
                view: shell::view_session_id(ctx),
                selection: shell::selection_generation(ctx),
            },
            filter: Filter::Saved,
            read: Read::Dirty,
            suppressed: false,
        });
        ctx.request_repaint();
    }

    pub(super) fn close(&mut self) {
        self.view = None;
        self.settings.dismiss();
    }

    pub(super) fn invalidate(&mut self) {
        if let Some(view) = &mut self.view {
            view.read = Read::Dirty;
        }
    }

    fn mark_gap(&mut self, worker: &Session) {
        if !self.lost {
            self.lost = true;
            self.invalidate();
        }
        worker.inbox_incomplete.store(true, Ordering::Release);
    }

    pub(super) fn poll(&mut self, ctx: &Context, session: Option<&Session>, store: &DurableText) {
        let Some(worker) = session else {
            return;
        };
        if self.settings.poll(ctx, worker) {
            self.invalidate();
        }
        let Some(scope) = account(worker) else {
            self.settings.dismiss();
            return;
        };
        if self.epoch != Some(worker.epoch) {
            self.epoch = Some(worker.epoch);
            self.pending = None;
        }
        if self.account != Some(scope) {
            self.account = Some(scope);
            self.lost = false;
            self.gap_attempted = false;
            self.gap_write = None;
        }
        if worker.inbox_incomplete.load(Ordering::Acquire) {
            self.mark_gap(worker);
        }
        if self.lost && !self.gap_attempted {
            if self.gap_write.as_ref().and_then(Ticket::poll).is_some() {
                self.gap_write = None;
                self.gap_attempted = true;
            } else if self.gap_write.is_none() {
                match store.mark_observed_inbox_gap(scope) {
                    Ok(ticket) => self.gap_write = Some(ticket),
                    Err(Error::QueueFull) => {} // definitely not admitted
                    Err(_) => self.gap_attempted = true,
                }
            }
            if !self.gap_attempted {
                ctx.request_repaint_after(REDRAW);
            }
        }
        if let Some(Pending::Write(sequence, ticket)) = &self.pending {
            let Some(result) = ticket.poll() else {
                ctx.request_repaint_after(REDRAW);
                return;
            };
            let sequence = *sequence;
            if result.is_err() {
                self.mark_gap(worker);
            }
            self.pending = Some(Pending::Ack(sequence, result.is_ok()));
        }
        if let Some(Pending::Ack(sequence, stored)) = &self.pending {
            if !worker.reply(Control::SavedInboxObservation {
                batch: *sequence,
                stored: *stored && !self.lost,
            }) {
                ctx.request_repaint_after(REDRAW);
                return;
            }
            self.pending = None;
        }
        if let Ok(batch) = worker.inbox_rows.try_recv() {
            if batch.scope == scope {
                self.settings.retire_if_setting_updated(&batch.rows);
            }
            if batch.scope == scope
                && !self.lost
                && let Ok(ticket) = store.admit_observed_inbox(scope, batch.rows)
            {
                self.invalidate();
                self.pending = Some(Pending::Write(batch.sequence, ticket));
            } else {
                self.mark_gap(worker);
                self.pending = Some(Pending::Ack(batch.sequence, false));
            }
            ctx.request_repaint_after(REDRAW);
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        session: Option<&Session>,
    ) -> Option<u64> {
        let mut visible = self.view.take()?;
        let Some(worker) = session.filter(|worker| visible.visit.current(ctx, durable, worker))
        else {
            self.settings.dismiss();
            ctx.request_repaint();
            return None;
        };
        if self.settings.is_reviewing() {
            let keep =
                self.settings
                    .show_review(ctx, durable, worker, visible.suppressed || self.lost);
            if keep {
                // A confirmed handoff, a cancelled review or a gap can
                // change the visible controls, even without changing the
                // observed remote setting itself.
                if !self.settings.is_reviewing() {
                    visible.read = Read::Dirty;
                }
                self.view = Some(visible);
            }
            return None;
        }
        let account = visible.visit.account;
        if (self.lost || worker.inbox_incomplete.load(Ordering::Acquire)) && !visible.suppressed {
            visible.suppressed = true;
            visible.filter = Filter::Saved;
            visible.read = Read::Dirty;
        }
        let suppressed = visible.suppressed;
        let load = |filter, before| match durable
            .observed_inbox_page(account, filter, before, suppressed)
        {
            Ok(ticket) => Read::Loading(ticket),
            Err(_) => Read::Unavailable,
        };
        visible.read = match visible.read {
            Read::Dirty => load(visible.filter, None),
            Read::Loading(ticket) => match ticket.poll() {
                None => Read::Loading(ticket),
                Some(Ok(page)) if page.incomplete && visible.filter != Filter::Saved => {
                    visible.filter = Filter::Saved;
                    visible.suppressed = true;
                    load(Filter::Saved, None)
                }
                Some(Ok(page)) => {
                    visible.suppressed |= page.incomplete;
                    self.settings.observe(&page);
                    Read::Ready(page)
                }
                Some(Err(_)) => Read::Unavailable,
            },
            other => other,
        };
        let dlg = egui::Modal::new(Id::new(("linked-inbox", visible.visit.view))).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading("WhatsApp Inbox");
            ui.weak("Already saved chats. These are last-observed WhatsApp settings, separate from Studio’s own settings.");
            if visible.suppressed {
                ui.label("Some settings updates were missed. Showing saved chats without WhatsApp filters or pin order.");
            }
            let mut action = Action::Stay;
            if let Some(note) = self.settings.general_note() {
                ui.weak(note);
            }
            ui.horizontal_wrapped(|ui| {
                for (value, label) in [
                    (Filter::Saved, "All saved"),
                    (Filter::Archived, "Observed archived"),
                    (Filter::Pinned, "Observed pinned"),
                    (Filter::Muted, "Last marked muted"),
                    (Filter::MarkedUnread, "Marked unread"),
                ] {
                    if (value == Filter::Saved || !visible.suppressed)
                        && ui.selectable_label(visible.filter == value, label).clicked()
                    {
                        action = Action::Filter(value);
                    }
                }
            });
            match &visible.read {
                Read::Dirty | Read::Loading(_) => {
                    ui.spinner();
                    ctx.request_repaint_after(REDRAW);
                }
                Read::Unavailable => {
                    ui.label("The local WhatsApp Inbox is unavailable.");
                    if ui.button("Try local read again").clicked() {
                        action = Action::Refresh;
                    }
                }
                Read::Ready(page) => {
                    if page.rows.is_empty() {
                        ui.label(if visible.filter == Filter::Saved {
                            "No WhatsApp chats saved for this connection."
                        } else {
                            "No saved chats match that observed setting."
                        });
                    } else if !visible.suppressed {
                        ui.weak("Observed pins first, then most recently saved.");
                    }
                    egui::ScrollArea::vertical().id_salt(visible.filter as i64).max_height(365.0).show(ui, |ui| {
                        for row in &page.rows {
                            ui.push_id(row.chat, |ui| {
                                if ui
                                    .add_enabled(
                                        visible.visit.exact_row(durable, row).is_some(),
                                        egui::Button::new(&row.title),
                                    )
                                    .clicked()
                                    && matches!(action, Action::Stay)
                                    && let Some(chat) = visible.visit.exact_row(durable, row)
                                {
                                    action = Action::Open(chat);
                                }
                                if !visible.suppressed && row.peer != visible.visit.account {
                                    let flags = captions(ctx, row);
                                    ui.weak(flags);
                                    if let Some(chat) = visible.visit.exact_row(durable, row) {
                                        if let Some(note) = self.settings.status(chat) {
                                            ui.weak(note);
                                        } else if self.settings.can_review(chat)
                                            && ui.small_button("WhatsApp settings…").clicked()
                                            && matches!(action, Action::Stay)
                                        {
                                            action = Action::Review(settings::Target::from_row(chat, row));
                                        }
                                    }
                                }
                                ui.separator();
                            });
                        }
                    });
                    if let Some(next) = page.next
                        && ui.button("More saved chats").clicked()
                        && matches!(action, Action::Stay)
                    {
                        action = Action::Next(next);
                    }
                    if ui.button("Refresh saved view").clicked() && matches!(action, Action::Stay) {
                        action = Action::Refresh;
                    }
                }
            }
            if ui.button("Close").clicked() {
                Action::Close
            } else {
                action
            }
        });
        if dlg.should_close() || matches!(dlg.inner, Action::Close) {
            ctx.request_repaint();
            return None;
        }
        if let Action::Open(chat) = dlg.inner {
            if visible.visit.current(ctx, durable, worker) {
                return Some(chat);
            }
            return None;
        }
        let load = |filter, before| match durable.observed_inbox_page(
            account,
            filter,
            before,
            visible.suppressed,
        ) {
            Ok(ticket) => Read::Loading(ticket),
            Err(_) => Read::Unavailable,
        };
        visible.read = match dlg.inner {
            Action::Filter(filter) => {
                visible.filter = filter;
                load(filter, None)
            }
            Action::Refresh => load(visible.filter, None),
            Action::Next(cursor) => load(visible.filter, Some(cursor)),
            Action::Review(target) => {
                if !visible.suppressed
                    && visible.visit.current(ctx, durable, worker)
                    && !worker.inbox_incomplete.load(Ordering::Acquire)
                {
                    self.settings.start(ctx, visible.visit, target);
                }
                visible.read
            }
            Action::Stay | Action::Close | Action::Open(_) => visible.read,
        };
        self.view = Some(visible);
        None
    }
}

fn captions(ctx: &Context, row: &Entry) -> String {
    let mut flags = Vec::with_capacity(4);
    if let Some(archived) = row.archived {
        flags.push(if archived { "Archived" } else { "Unarchived" }.to_owned());
    }
    if let Some(pinned) = row.pinned {
        flags.push(if pinned { "Pinned" } else { "Unpinned" }.to_owned());
    }
    if let Some(muted) = row.muted {
        let text = match (muted, row.mute_until_ms) {
            (false, _) => "Unmuted".into(),
            (true, Some(-1)) => "Muted indefinitely".into(),
            (true, Some(until)) if until > 0 => {
                let remaining = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .and_then(|now| i64::try_from(now.as_millis()).ok())
                    .map(|now| until.saturating_sub(now));
                match remaining {
                    Some(n) if n <= 0 => "Observed mute expired".into(),
                    Some(n) => {
                        ctx.request_repaint_after(
                            Duration::from_millis(n as u64).min(Duration::from_secs(60)),
                        );
                        jiff::Timestamp::from_millisecond(until).map_or_else(
                            |_| "Timed mute".into(),
                            |expiry| format!("Muted until {expiry}"),
                        )
                    }
                    None => "Muted at last observation".into(),
                }
            }
            (true, _) => "Muted · expiry unknown".into(),
        };
        flags.push(text);
    }
    if let Some(read) = row.read_mark {
        flags.push(if read { "Marked read" } else { "Marked unread" }.into());
    }
    if flags.is_empty() {
        "No reliable settings observed".into()
    } else {
        flags.join(" · ")
    }
}
