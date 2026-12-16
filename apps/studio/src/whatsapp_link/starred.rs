//! Read-only linked stars for the current saved chat. No remote edits, history
//! lookup, local-star changes or ordinary timeline/reading navigation.
mod account;
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id};
use wasabi_backend::{
    MessageContext,
    application::{Error, Ticket},
    whatsapp_text::stars::{Choice, Cursor, Page},
};

use crate::{durable_text::DurableText, model::Model, shell, timeline};

use super::{
    Session, Status,
    wire::{Control, Scope, StarChange},
};

pub(super) struct Batch {
    pub(super) scope: Scope,
    pub(super) sequence: u64,
    pub(super) rows: Vec<StarChange>,
}

struct Visit {
    view: u64,
    actor: u128,
    selection: u64,
    chat: u64,
    account: Scope,
    epoch: u64,
}

impl Visit {
    fn current(
        &self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        worker: &Session,
    ) -> bool {
        self.view == shell::view_session_id(ctx)
            && self.actor == durable.reading_scope_nonce()
            && self.selection == shell::selection_generation(ctx)
            && model.active_id() == Some(self.chat)
            && model.query.trim().is_empty()
            && !timeline::find_open(ctx, self.chat)
            && durable.whatsapp_chat_scope(self.chat) == Some(self.account)
            && !durable.archived_locally(self.chat)
            && worker.epoch == self.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(), Status::Linked(account) if account == self.account)
            && !ctx.input(|input| input.viewport().close_requested())
    }
}

enum Screen {
    Dirty,
    Loading(Ticket<Page>),
    Marks(Page),
    Inspect(Ticket<MessageContext>),
    Context(MessageContext),
    Unavailable,
    Incomplete,
}

struct Visible {
    visit: Visit,
    screen: Screen,
}

enum Intake {
    Saving(u64, Ticket<u64>),
    Confirm(u64, Option<u64>),
}

#[derive(Default)]
pub(super) struct Panel {
    owner: Option<Scope>,
    epoch: Option<u64>,
    pending: Option<Intake>,
    revision: u64,
    gap: bool,
    gap_ticket: Option<Ticket<()>>,
    gap_recorded: bool,
    view: Option<Visible>,
    account: account::Panel,
}

#[derive(Clone, Copy)]
enum Action {
    None,
    Close,
    First,
    Next(Cursor),
    Inspect(Choice),
}

const REDRAW: Duration = Duration::from_millis(45);

impl Panel {
    pub(super) fn can_open(
        &self,
        session: Option<&Session>,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        session.is_some_and(|worker| {
            worker.live.load(Ordering::Acquire)
                && matches!(worker.status(), Status::Linked(account)
                    if durable.whatsapp_chat_scope(chat) == Some(account))
        }) && !durable.archived_locally(chat)
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
    ) {
        let (Some(worker), Some(chat)) = (session, model.active_id()) else {
            return;
        };
        let Status::Linked(account) = worker.status() else {
            return;
        };
        let visit = Visit {
            view: shell::view_session_id(ctx),
            actor: durable.reading_scope_nonce(),
            selection: shell::selection_generation(ctx),
            chat,
            account,
            epoch: worker.epoch,
        };
        if visit.current(ctx, durable, model, worker) {
            self.view = Some(Visible {
                visit,
                screen: Screen::Dirty,
            });
            ctx.request_repaint();
        }
    }

    pub(super) fn open_account(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        session: Option<&Session>,
    ) {
        if self.is_open() || !durable.is_workspace() {
            return;
        }
        if let Some(worker) = session {
            self.account.open(ctx, durable, worker);
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some() || self.account.is_open()
    }

    pub(super) fn close(&mut self) {
        self.view = None;
        self.account.close();
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn invalidate(&mut self) {
        self.account.invalidate();
        if let Some(view) = &mut self.view
            && !matches!(view.screen, Screen::Incomplete)
        {
            view.screen = Screen::Dirty;
        }
    }

    fn suppressed(&mut self, worker: &Session) {
        self.gap = true;
        self.account.suppress();
        worker.stars_incomplete.store(true, Ordering::Release);
        if let Some(view) = &mut self.view {
            view.screen = Screen::Incomplete;
        }
    }

    pub(super) fn poll(&mut self, ctx: &Context, session: Option<&Session>, durable: &DurableText) {
        let Some(worker) = session.filter(|s| s.live.load(Ordering::Acquire)) else {
            return;
        };
        let Status::Linked(owner) = worker.status() else {
            return;
        };
        if self.epoch != Some(worker.epoch) || self.owner != Some(owner) {
            self.epoch = Some(worker.epoch);
            self.pending = None;
            if self.owner != Some(owner) {
                self.owner = Some(owner);
                self.gap = false;
                self.gap_ticket = None;
                self.gap_recorded = false;
            }
        }
        if worker.stars_incomplete.load(Ordering::Acquire) && !self.gap {
            self.suppressed(worker);
        }
        if self.gap && !self.gap_recorded {
            if let Some(result) = self.gap_ticket.as_ref().and_then(Ticket::poll) {
                self.gap_ticket = None;
                self.gap_recorded = result.is_ok();
            }
            if self.gap_ticket.is_none() && !self.gap_recorded {
                match durable.mark_whatsapp_star_gap(owner) {
                    Ok(ticket) => self.gap_ticket = Some(ticket),
                    Err(Error::QueueFull) => {}
                    Err(_) => self.gap_recorded = true, // Locally suppressed regardless.
                }
            }
            if !self.gap_recorded {
                ctx.request_repaint_after(REDRAW);
            }
        }

        if let Some(Intake::Saving(sequence, ticket)) = &self.pending {
            let Some(result) = ticket.poll() else {
                ctx.request_repaint_after(REDRAW);
                return;
            };
            let sequence = *sequence;
            if result.is_err() {
                self.suppressed(worker);
            }
            self.pending = Some(Intake::Confirm(sequence, result.ok()));
        }
        if let Some(Intake::Confirm(batch, stored)) = &self.pending {
            if !worker.reply(Control::SavedStars {
                batch: *batch,
                stored: stored.is_some() && !self.gap,
                committed_group: if self.gap { 0 } else { stored.unwrap_or(0) },
            }) {
                ctx.request_repaint_after(REDRAW);
                return;
            }
            self.pending = None;
        }
        if let Ok(batch) = worker.star_rows.try_recv() {
            if batch.scope == owner
                && !self.gap
                && let Ok(ticket) = durable.admit_whatsapp_stars(owner, batch.rows)
            {
                // Don't keep a cached preview of a mark that is being
                // withdrawn. The next page read runs behind this write.
                self.invalidate();
                self.revision = self.revision.wrapping_add(1);
                self.pending = Some(Intake::Saving(batch.sequence, ticket));
            } else {
                self.suppressed(worker);
                self.pending = Some(Intake::Confirm(batch.sequence, None));
            }
            ctx.request_repaint_after(REDRAW);
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
    ) {
        if self.account.is_open() {
            self.account.show(ctx, durable, session, self.gap);
            return;
        }
        let Some(mut visible) = self.view.take() else {
            return;
        };
        let Some(worker) = session.filter(|s| visible.visit.current(ctx, durable, model, s)) else {
            ctx.request_repaint();
            return;
        };
        let visit = &visible.visit;
        let load = |before| match durable.whatsapp_stars(visit.account, visit.chat, before) {
            Ok(ticket) => Screen::Loading(ticket),
            Err(_) => Screen::Unavailable,
        };
        if self.gap || worker.stars_incomplete.load(Ordering::Acquire) {
            visible.screen = Screen::Incomplete;
        } else {
            visible.screen = match visible.screen {
                Screen::Dirty => load(None),
                Screen::Loading(ticket) => match ticket.poll() {
                    None => Screen::Loading(ticket),
                    Some(Ok(page)) if page.incomplete => Screen::Incomplete,
                    Some(Ok(page)) => Screen::Marks(page),
                    Some(Err(_)) => Screen::Unavailable,
                },
                Screen::Inspect(ticket) => match ticket.poll() {
                    None => Screen::Inspect(ticket),
                    Some(Ok(rows)) => Screen::Context(rows),
                    Some(Err(_)) => Screen::Unavailable,
                },
                other => other,
            };
        }
        let dlg = egui::Modal::new(Id::new(("linked-stars", visit.view, visit.chat))).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.heading("Observed WhatsApp stars");
            ui.weak("Marks seen for saved messages in this chat. Separate from local stars. Wasabi doesn’t fetch history.");
            let mut action = Action::None;
            match &visible.screen {
                Screen::Dirty | Screen::Loading(_) | Screen::Inspect(_) => {
                    ui.spinner();
                    ctx.request_repaint_after(REDRAW);
                }
                Screen::Incomplete => {
                    ui.label("Star updates were incomplete. Saved marks are hidden.");
                }
                Screen::Unavailable => {
                    ui.label("This saved view is no longer available.");
                    if ui.button("Back to observed stars").clicked() {
                        action = Action::First;
                    }
                }
                Screen::Marks(page) => {
                    if page.rows.is_empty() {
                        ui.label("No saved message matches on this page.");
                    }
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        for entry in &page.rows {
                            if ui.button(format!("View saved message #{}", entry.message)).clicked() {
                                action = Action::Inspect(entry.choice);
                            }
                            ui.label(&entry.preview);
                            ui.separator();
                        }
                    });
                    if let Some(next) = page.next
                        && ui.button("More observed marks").clicked()
                    {
                        action = Action::Next(next);
                    }
                }
                Screen::Context(result) => {
                    ui.label(format!("Saved context around message #{}", result.anchor));
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        for row in &result.rows {
                            if row.id == result.anchor {
                                ui.strong("Observed starred message");
                            }
                            if let Some(media) = row.received_media {
                                ui.weak(media.declared.kind.label());
                                if let Some(seconds)=media.declared.duration_seconds {
                                    ui.weak(format!("{}:{:02} reported",seconds/60,seconds%60));
                                }
                            }
                            if !row.body.is_empty() {
                                ui.label(row.body.chars().take(600).collect::<String>());
                            }
                            ui.separator();
                        }
                    });
                    if ui.button("Back to observed stars").clicked() {
                        action = Action::First;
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
            return;
        }
        visible.screen = match dlg.inner {
            Action::First => load(None),
            Action::Next(cursor) => load(Some(cursor)),
            Action::Inspect(choice) => {
                match durable.view_whatsapp_star(visit.account, visit.chat, choice) {
                    Ok(ticket) => Screen::Inspect(ticket),
                    Err(_) => Screen::Unavailable,
                }
            }
            Action::None | Action::Close => visible.screen,
        };
        self.view = Some(visible);
    }
}
