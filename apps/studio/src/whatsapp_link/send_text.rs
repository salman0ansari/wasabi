//! Scoped WhatsApp text writing, separate from the local outbox. An inline
//! editor can only move to explicit review; no background send, replay or
//! generic target is accepted.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key, PointerButton};
use wasabi_backend::{
    application::{Error, Ticket},
    whatsapp_text::{
        AuthorizedText, SendTarget, Submission,
        compose_drafts::{Route, Snapshot, Version},
        relations::QuoteReview,
    },
};

use crate::{durable_text::DurableText, model::Model, shell};

use super::{
    Session, Status, TransmitReply,
    wire::{self, Attempt, Control, Scope, SendOutcome},
};

const INLINE_SAVE_DRAFT: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, Key::S);
const INLINE_REVIEW_SEND: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, Key::Enter);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Visit {
    view: u64,
    selection: u64,
    chat: u64,
    account: Scope,
    peer: Scope,
    group: bool,
    actor: u128,
    epoch: u64,
}

impl Visit {
    fn at(
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        account: Scope,
        epoch: u64,
    ) -> Option<Self> {
        let chat = model.active_id()?;
        let route = durable.whatsapp_chat_route(chat)?;
        if route.account != account {
            return None;
        }
        Some(Self {
            view: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            chat,
            account,
            peer: route.peer,
            group: route.group,
            actor: durable.reading_scope_nonce(),
            epoch,
        })
    }

    fn route(self) -> Route {
        Route {
            conversation: self.chat as i64,
            account: self.account,
            peer: self.peer,
            group: self.group,
        }
    }

    fn inline_editor(self) -> Id {
        Id::new((
            "whatsapp-inline-editor",
            self.view,
            self.selection,
            self.actor,
            self.epoch,
            self.chat,
            self.group,
        ))
    }

    fn inline_current(self, ctx: &Context, model: &Model, durable: &DurableText) -> bool {
        self.peer != self.account
            && self.current(ctx, model, durable)
            && durable.whatsapp_compose_route(self.chat) == Some(self.route())
            && crate::inbox::ordinary_linked_route(ctx, durable, self.chat)
            && durable.context_chat(self.chat).is_none()
            && model.query.trim().is_empty()
            && !crate::timeline::find_open(ctx, self.chat)
    }

    fn is_self_chat(self) -> bool {
        !self.group && self.peer == self.account
    }

    fn session(self, worker: &Session) -> bool {
        worker.epoch == self.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(),Status::Linked(account) if account==self.account)
            && (!self.is_self_chat()
                || worker
                    .self_chat_offer(self.account)
                    .is_some_and(|offer| offer.can_send))
    }

    fn current(self, ctx: &Context, model: &Model, durable: &DurableText) -> bool {
        Self::at(ctx, model, durable, self.account, self.epoch) == Some(self)
            && !durable.archived_locally(self.chat)
            && !durable.linked_date_open(self.chat)
            && ((!self.group && !self.is_self_chat())
                || (crate::inbox::ordinary_linked_route(ctx, durable, self.chat)
                    && durable.context_chat(self.chat).is_none()
                    && !durable.history_pending(self.chat)))
    }
}

enum Quote {
    Loading(Ticket<QuoteReview>),
    Ready(QuoteReview),
    Missing,
}

enum Draft {
    Loading(Ticket<Snapshot>),
    Ready {
        version: Version,
        stored: bool,
    },
    Different(Snapshot),
    Writing {
        ticket: Ticket<Version>,
        stored: bool,
    },
    Unavailable,
}

impl Draft {
    fn ready(&self) -> Option<(Version, bool)> {
        match self {
            Self::Ready { version, stored } => Some((*version, *stored)),
            _ => None,
        }
    }
}

/// Inline writing has no provider action. Only a separate read-only
/// review can admit the same confirmed draft/attempt pipeline as the modal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Dialog,
    Inline,
    InlineReview,
    InlineClose,
}

struct Form {
    visit: Visit,
    recipient_label: String,
    surface: Surface,
    inline_dirty: bool,
    emoji: Option<crate::composer::LinkedEmoji>,
    group_review: bool,
    quote: Option<Quote>,
    quote_target: Option<u64>,
    body: String,
    draft: Draft,
    discard_review: bool,
    focus_text: bool,
    format_ime: bool,
    armed: bool,
    note: Option<&'static str>,
}

impl Form {
    fn inline_review(&self) -> bool {
        self.surface == Surface::InlineReview
    }

    // An inline Reply needs the exact authenticated saved target and its
    // route kind. A lost quote never means "send plain".
    fn inline_quote_ready(&self) -> bool {
        match (self.quote_target, &self.quote) {
            (None, None) => true,
            (Some(target), Some(Quote::Ready(review))) => {
                !self.visit.is_self_chat()
                    && (review.group_caption.is_some() == self.visit.group)
                    && target > 0
                    && u64::try_from(review.message) == Ok(target)
            }
            _ => false,
        }
    }

    fn inline_send_current(&self, ctx: &Context, model: &Model, durable: &DurableText) -> bool {
        self.inline_review()
            && !self.discard_review
            && self.group_review == self.visit.group
            && self.inline_quote_ready()
            && self
                .draft
                .ready()
                .is_some_and(|(draft, _)| draft.route() == self.visit.route())
            && self.visit.inline_current(ctx, model, durable)
    }

    fn back_to_inline(&mut self, ctx: &Context) {
        if self.emoji.take().is_some() {
            forget_emoji_search(ctx, self.visit);
        }
        self.surface = Surface::Inline;
        self.group_review = false;
        self.discard_review = false;
        self.armed = false;
        self.focus_text = true;
        self.format_ime = false;
        ctx.request_repaint();
    }

    fn show_emoji(&mut self, ctx: &Context, dark: bool) {
        let Some(picker) = &mut self.emoji else {
            return;
        };
        let field = self.visit.inline_editor();
        let search = field.with("emoji-query");
        let modal = egui::Modal::new(field.with("emoji-picker")).show(ctx, |ui| {
            ui.heading("Insert emoji");
            let choice = picker.choose(ui, search, dark);
            let back = ui.button("Back to message").clicked();
            (choice, back)
        });
        if modal.should_close() || modal.inner.1 {
            self.back_to_inline(ctx);
        } else if !self.armed {
            // Opening Enter/Space and pointer releases must not choose a glyph.
            if neutral(ctx) {
                self.armed = true;
                ctx.memory_mut(|memory| memory.request_focus(search));
            }
            ctx.request_repaint();
        } else if let Some(glyph) = modal.inner.0 {
            if picker.insert(ctx, field, &mut self.body, glyph, wire::MAX_TEXT) {
                self.inline_dirty = true;
                self.note = None;
            } else {
                self.note = Some("Couldn’t insert the emoji within the message limit.");
            }
            self.back_to_inline(ctx);
        }
    }

    fn review_quote(&mut self, durable: &DurableText) {
        self.quote = self.quote_target.map(|id| {
            durable
                .review_whatsapp_quote(self.visit.account, self.visit.chat, id)
                .map_or(Quote::Missing, Quote::Loading)
        });
    }

    fn load_draft(&mut self, durable: &DurableText, saved: Snapshot, requested: Option<u64>) {
        if saved.version.route() != self.visit.route() {
            self.draft = Draft::Unavailable;
            return;
        }
        let saved_quote = saved.quote.and_then(|id| u64::try_from(id).ok());
        let had_draft = !saved.body.is_empty() || saved_quote.is_some();
        if had_draft && requested.is_some() && requested != saved_quote {
            // Do not silently reuse the text against a different target.
            self.surface = Surface::Dialog;
            self.draft = Draft::Different(saved);
            return;
        }
        self.body = saved.body;
        self.format_ime = false;
        self.quote_target = requested.or(saved_quote);
        self.inline_dirty = self.surface == Surface::Inline && requested.is_some() && !had_draft;
        if self.quote_target.is_some() && self.surface == Surface::Inline && requested.is_none() {
            // Plain Write of a quoted draft retains the original dialog.
            // Only an explicit Reply to the exact target opts in to inline.
            self.surface = Surface::Dialog;
        }
        self.review_quote(durable);
        self.draft = Draft::Ready {
            version: saved.version,
            stored: had_draft,
        };
    }

    // Return true only after a confirmed Save draft and close.
    fn poll_draft(&mut self, ctx: &Context, durable: &DurableText) -> bool {
        let mut close_after_save = false;
        match &self.draft {
            Draft::Loading(ticket) => {
                let Some(result) = ticket.poll() else {
                    ctx.request_repaint_after(Duration::from_millis(40));
                    return false;
                };
                let requested = self.quote_target;
                match result {
                    Ok(saved) => self.load_draft(durable, saved, requested),
                    Err(_) => self.draft = Draft::Unavailable,
                }
            }
            Draft::Writing { ticket, stored } => {
                let Some(result) = ticket.poll() else {
                    ctx.request_repaint_after(Duration::from_millis(40));
                    return false;
                };
                let stored = *stored;
                if let Ok(version) = result
                    && version.route() == self.visit.route()
                {
                    self.draft = Draft::Ready { version, stored };
                    self.inline_dirty = false;
                    if stored {
                        close_after_save = self.surface == Surface::InlineClose;
                        self.note = Some("Draft saved locally. Nothing was sent.");
                    } else {
                        self.body.clear();
                        self.quote = None;
                        self.quote_target = None;
                        self.group_review = false;
                        egui::text_edit::TextEditState::default().store(ctx, editor());
                        forget_inline_editor(ctx, self.visit);
                        self.note = Some("Saved draft discarded. Nothing was sent.");
                    }
                } else {
                    self.draft = Draft::Unavailable;
                    self.note =
                        Some("Couldn’t confirm the draft change. Close and reopen to check it.");
                }
            }
            _ => return false,
        }
        self.armed = false;
        ctx.request_repaint();
        close_after_save
    }

    fn write_draft(&mut self, ctx: &Context, durable: &DurableText, stored: bool) {
        let Some((version, _)) = self.draft.ready() else {
            return;
        };
        let (body, quote) = if stored {
            let quote = match &self.quote {
                None => None,
                Some(Quote::Ready(quote)) => Some(quote.choice),
                _ => return,
            };
            (self.body.as_str(), quote)
        } else {
            ("", None)
        };
        match durable.save_whatsapp_compose(version, body, quote) {
            Ok(ticket) => self.draft = Draft::Writing { ticket, stored },
            Err(Error::QueueFull) => {
                self.note = Some("Local storage is busy. No draft change was accepted.")
            }
            Err(_) => {
                self.draft = Draft::Unavailable;
                self.note = Some("This draft is not available in the current chat.");
            }
        }
        self.armed = false;
        self.discard_review = false;
        ctx.request_repaint();
    }
}

enum Pending {
    Prepare(Visit, Attempt, Ticket<AuthorizedText>),
    Worker(Visit, Attempt),
    Bind(Visit, Attempt, Scope, Ticket<()>),
    Submitted(Visit, Attempt),
    Settle(Visit, Ticket<()>),
}

#[derive(Default)]
pub(super) struct Compose {
    form: Option<Form>,
    pending: Option<Pending>,
    notice: Option<(u64, &'static str)>,
    poll_requested: bool,
}

impl Compose {
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn can_open(
        &self,
        session: Option<&Session>,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        self.pending.is_none() && durable.whatsapp_compose_route(chat).is_some_and(|route| {
            session.is_some_and(|worker| {
                worker.live.load(Ordering::Acquire)
                    && matches!(worker.status(), Status::Linked(account) if route.account == account)
                    && (route.peer != route.account || worker.self_chat_offer(route.account).is_some_and(|offer| offer.can_send))
            })
        })
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
    ) {
        self.open_form(ctx, model, durable, session);
    }

    fn open_form(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
    ) {
        if self.form.is_some() {
            return;
        }
        let Some(chat) = model.active_id() else {
            return;
        };
        if !self.can_open(session, durable, chat) {
            return;
        }
        let Some(worker) = session else {
            return;
        };
        let Status::Linked(account) = worker.status() else {
            return;
        };
        if let Some(visit) = Visit::at(ctx, model, durable, account, worker.epoch)
            && visit.current(ctx, model, durable)
            && let Some(selected) = model.active_chat()
        {
            self.form = Some(Form {
                visit,
                recipient_label: selected.name.clone(),
                surface: if visit.inline_current(ctx, model, durable)
                    && !durable.history_pending(chat)
                {
                    Surface::Inline
                } else {
                    Surface::Dialog
                },
                inline_dirty: false,
                emoji: None,
                group_review: false,
                body: String::new(),
                quote: None,
                quote_target: None,
                draft: durable
                    .read_whatsapp_compose(visit.route())
                    .map_or(Draft::Unavailable, Draft::Loading),
                discard_review: false,
                focus_text: true,
                format_ime: false,
                armed: false,
                note: None,
            });
            self.notice = None;
            ctx.request_repaint();
        }
    }

    pub(super) fn open_reply(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
        message: u64,
    ) {
        let Some(chat) = model.active_id() else {
            return;
        };
        let replyable = if durable.is_whatsapp_group(chat) {
            model
                .active_chat()
                .and_then(|chat| chat.messages.iter().find(|row| row.id == message))
                .is_some_and(|row| durable.can_linked_reply(row))
        } else {
            durable.is_linked_incoming_text(message)
        };
        if self.form.is_some()
            || durable.is_whatsapp_self_chat(chat)
            || !replyable
            || !self.can_open(session, durable, chat)
        {
            return;
        }
        self.open_form(ctx, model, durable, session);
        if let Some(form) = self
            .form
            .as_mut()
            .filter(|form| form.visit.chat == chat && form.visit.current(ctx, model, durable))
        {
            // The load resolves any saved text and quote before a new
            // target may be reviewed. It never sends or changes the draft.
            form.quote_target = Some(message);
        }
    }

    pub(super) fn revoke_quote(&mut self, chat: u64, target: u64) {
        if let Some(form) = &mut self.form
            && form.visit.chat == chat
            && form.quote_target == Some(target)
        {
            // Revoke only the old quote authority. Don't turn the user's
            // typed reply into a plain send or resurrect its cached excerpt.
            form.quote = Some(Quote::Missing);
            form.armed = false;
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.form.is_some()
    }

    pub(super) fn inline_open(&self, chat: u64) -> bool {
        self.form.as_ref().is_some_and(|form| {
            form.visit.chat == chat && form.surface == Surface::Inline && form.emoji.is_none()
        })
    }

    pub(super) fn modal_open(&self) -> bool {
        self.form
            .as_ref()
            .is_some_and(|form| form.surface != Surface::Inline || form.emoji.is_some())
    }

    pub(super) fn hide(&mut self, ctx: &Context) {
        if let Some(form) = self.form.take() {
            forget_inline_editor(ctx, form.visit);
        }
        self.poll_requested = false;
        ctx.memory_mut(|memory| memory.surrender_focus(editor()));
        // Never keep Undo/IME contents of a previous recipient in egui memory.
        egui::text_edit::TextEditState::default().store(ctx, editor());
        ctx.request_repaint();
    }

    pub(super) fn take_poll_request(&mut self) -> bool {
        std::mem::take(&mut self.poll_requested)
    }

    pub(super) fn notice(&self, chat: u64) -> Option<&'static str> {
        self.notice
            .filter(|(id, _)| *id == chat)
            .map(|(_, notice)| notice)
    }

    fn finish(&mut self, ctx: &Context, visit: Visit, note: &'static str) {
        self.notice = Some((visit.chat, note));
        self.hide(ctx);
    }

    pub(super) fn poll(
        &mut self,
        ctx: &Context,
        session: Option<&mut Session>,
        durable: &mut DurableText,
        model: &Model,
    ) {
        if self.form.as_ref().is_some_and(|form| {
            ctx.input(|input| {
                input.viewport().close_requested()
                    || (form.surface == Surface::Dialog || self.pending.is_some())
                        && input.key_pressed(Key::Escape)
            }) || !session
                .as_deref()
                .is_some_and(|worker| form.visit.session(worker))
                || !form.visit.current(ctx, model, durable)
                || (form.surface == Surface::InlineClose
                    && !form.visit.inline_current(ctx, model, durable))
                || !model
                    .active_chat()
                    .is_some_and(|c| c.name == form.recipient_label)
        }) {
            self.hide(ctx);
        }
        if let Some(form) = &mut self.form {
            if form.poll_draft(ctx, durable) {
                let visit = form.visit;
                self.finish(ctx, visit, "Draft saved locally. Nothing was sent.");
            } else if let Some(Quote::Loading(ticket)) = &form.quote {
                if let Some(quote) = ticket.poll() {
                    form.quote = Some(quote.map_or(Quote::Missing, Quote::Ready));
                    form.armed = false;
                    ctx.request_repaint();
                } else {
                    ctx.request_repaint_after(Duration::from_millis(40));
                }
            }
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        self.pending = match pending {
            Pending::Prepare(visit, attempt, ticket) => {
                match ticket.poll() {
                    None => Some(Pending::Prepare(visit, attempt, ticket)),
                    Some(Err(_)) => {
                        self.finish(
                            ctx,
                            visit,
                            "Couldn’t prepare a send. No message was handed to the connection.",
                        );
                        None
                    }
                    Some(Ok(plan))
                        if plan.attempt == attempt
                            && plan.peer == visit.peer
                            && plan.group == visit.group =>
                    {
                        durable.refresh_whatsapp_history(visit.chat);
                        durable.outbound_review_changed(visit.chat);
                        let current = self.current(ctx, model, durable, visit);
                        if current
                            && session
                                .is_some_and(|worker| visit.session(worker) && worker.send(plan))
                        {
                            Some(Pending::Worker(visit, attempt))
                        } else {
                            self.settle(ctx, durable, visit, attempt, SendOutcome::NotStarted)
                        }
                    }
                    Some(Ok(_)) => {
                        self.finish(ctx, visit, "Couldn’t verify the prepared send. Nothing was handed to the connection.");
                        None
                    }
                }
            }
            Pending::Worker(visit, attempt) => match session.filter(|worker| visit.session(worker))
            {
                Some(worker) => match worker.results.try_recv() {
                    Ok(TransmitReply::Prepared {
                        attempt: got,
                        peer,
                        key,
                        capsule,
                    }) if got == attempt => {
                        if self.current(ctx, model, durable, visit) {
                            match durable.bind_whatsapp_receipt(
                                visit.chat,
                                visit.account,
                                attempt,
                                peer,
                                key,
                                capsule,
                            ) {
                                Ok(ticket) => Some(Pending::Bind(visit, attempt, key, ticket)),
                                Err(_) => {
                                    discard(worker, attempt);
                                    self.settle(
                                        ctx,
                                        durable,
                                        visit,
                                        attempt,
                                        SendOutcome::NotStarted,
                                    )
                                }
                            }
                        } else {
                            discard(worker, attempt);
                            self.settle(ctx, durable, visit, attempt, SendOutcome::NotStarted)
                        }
                    }
                    Ok(TransmitReply::Done(got, SendOutcome::NotStarted)) if got == attempt => {
                        self.settle(ctx, durable, visit, attempt, SendOutcome::NotStarted)
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        Some(Pending::Worker(visit, attempt))
                    }
                    _ => {
                        worker.stop();
                        self.settle(ctx, durable, visit, attempt, SendOutcome::NotStarted)
                    }
                },
                None => self.settle(ctx, durable, visit, attempt, SendOutcome::NotStarted),
            },
            Pending::Bind(visit, attempt, key, ticket) => match ticket.poll() {
                None => Some(Pending::Bind(visit, attempt, key, ticket)),
                Some(result) => {
                    let mut session = session;
                    let dispatch = result.is_ok()
                        && self.current(ctx, model, durable, visit)
                        && session.as_deref_mut().is_some_and(|worker| {
                            visit.session(worker)
                                && worker.reply(Control::Dispatch { attempt, key })
                        });
                    if dispatch {
                        Some(Pending::Submitted(visit, attempt))
                    } else {
                        if let Some(worker) = session.filter(|worker| visit.session(worker)) {
                            discard(worker, attempt);
                        }
                        self.settle(ctx, durable, visit, attempt, SendOutcome::NotStarted)
                    }
                }
            },
            Pending::Submitted(visit, attempt) => {
                match session.filter(|worker| worker.epoch == visit.epoch) {
                    Some(worker) => match worker.results.try_recv() {
                        Ok(TransmitReply::Done(got, outcome)) if got == attempt => {
                            self.settle(ctx, durable, visit, attempt, outcome)
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) if visit.session(worker) => {
                            Some(Pending::Submitted(visit, attempt))
                        }
                        _ => {
                            worker.stop();
                            self.settle(ctx, durable, visit, attempt, SendOutcome::Unknown)
                        }
                    },
                    None => self.settle(ctx, durable, visit, attempt, SendOutcome::Unknown),
                }
            }
            Pending::Settle(visit, ticket) => match ticket.poll() {
                None => Some(Pending::Settle(visit, ticket)),
                Some(result) => {
                    if result.is_ok() {
                        durable.refresh_whatsapp_history(visit.chat);
                        durable.outbound_review_changed(visit.chat);
                    } else {
                        self.notice = Some((
                            visit.chat,
                            "Couldn’t confirm the local send record. Nothing will be retried.",
                        ));
                    }
                    ctx.request_repaint();
                    None
                }
            },
        };
        if self.pending.is_some() {
            ctx.request_repaint_after(Duration::from_millis(40));
        }
    }

    fn current(&self, ctx: &Context, model: &Model, durable: &DurableText, visit: Visit) -> bool {
        self.form.as_ref().is_some_and(|form| {
            form.visit == visit
                && form.surface != Surface::Inline
                && (!form.inline_review() || form.inline_send_current(ctx, model, durable))
                && matches!(&form.quote, None | Some(Quote::Ready(_)))
                && (!visit.group || form.group_review)
                && model
                    .active_chat()
                    .is_some_and(|chat| chat.name == form.recipient_label)
        }) && visit.current(ctx, model, durable)
            && !durable.archived_locally(visit.chat)
            && !closing(ctx)
    }

    fn settle(
        &mut self,
        ctx: &Context,
        durable: &mut DurableText,
        visit: Visit,
        attempt: Attempt,
        outcome: SendOutcome,
    ) -> Option<Pending> {
        let (stored, note) = match outcome {
            SendOutcome::Unknown => {
                self.finish(ctx, visit, "Local handoff unconfirmed. Use Chat preferences → Saved send status to review it. Wasabi won’t resend it.");
                return None;
            }
            SendOutcome::HandedToConnection => (
                Submission::HandedToConnection,
                "Handed to the WhatsApp connection. Delivery isn’t confirmed.",
            ),
            SendOutcome::NotStarted => (
                Submission::NotStarted,
                if visit.group {
                    "No group message was submitted. The connection or current group membership/settings could not be verified."
                } else {
                    "The message wasn’t handed to the WhatsApp connection."
                },
            ),
        };
        self.finish(ctx, visit, note);
        match durable.settle_whatsapp_text(visit.chat, visit.account, attempt, stored) {
            Ok(ticket) => Some(Pending::Settle(visit, ticket)),
            Err(_) => {
                self.notice = Some((
                    visit.chat,
                    "Couldn’t confirm the local send record. Nothing will be retried.",
                ));
                None
            }
        }
    }

    pub(super) fn show_inline(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
        ordinary: bool,
    ) {
        let ctx = ui.ctx().clone();
        let Some(form) = &mut self.form else { return };
        if form.surface != Surface::Inline || form.emoji.is_some() {
            return;
        }
        if !session.is_some_and(|worker| form.visit.session(worker))
            || !form.visit.current(&ctx, model, durable)
            || !model
                .active_chat()
                .is_some_and(|chat| chat.name == form.recipient_label)
            || ctx.input(|input| input.viewport().close_requested())
        {
            self.hide(&ctx);
            return;
        }
        let field = form.visit.inline_editor();
        if !ordinary || !form.visit.inline_current(&ctx, model, durable) {
            form.armed = false;
            form.focus_text = false;
            form.format_ime = false;
            ctx.memory_mut(|memory| memory.surrender_focus(field));
            ui.weak("Return to the latest messages in this chat to continue writing.");
            return;
        }

        enum Action {
            None,
            Close,
            Emoji,
            RemoveReply,
            Review,
            Save,
            Discard,
            Poll,
        }
        if form.focus_text && editor_focus_interrupted(&ctx) {
            form.focus_text = false;
        }
        let idle = neutral(&ctx);
        let action = egui::ScrollArea::vertical()
            .id_salt(field.with("dock-controls"))
            .max_height(ui.available_height())
            .show(ui, |ui| {
                let ready = form.draft.ready().filter(|(draft, _)| {
                    draft.route() == form.visit.route() && self.pending.is_none()
                });
                let quote_ready = form.inline_quote_ready();
                if let Some(target) = form.quote_target {
                    match &form.quote {
                        Some(Quote::Ready(quote)) if quote_ready => {
                            let snippet = quote.body.chars().take(180).collect::<String>();
                            let caption = if form.visit.group {
                                format!("Reply to {} · {snippet}", inline_group_quote_author(quote))
                            } else {
                                format!("Reply to #{target} · {snippet}")
                            };
                            ui.add(egui::Label::new(caption).truncate());
                        }
                        Some(Quote::Loading(_)) => {
                            ui.weak("Checking the saved message…");
                        }
                        _ if ready.is_some() => {
                            ui.weak("Reply unavailable. Remove the reply to write plain text.");
                        }
                        _ => {}
                    }
                } else {
                    ui.strong(if form.visit.group {
                        "Write WhatsApp group text"
                    } else {
                        "Write WhatsApp text"
                    });
                }
                match &form.draft {
                    Draft::Loading(_) => {
                        ui.weak("Checking this chat’s saved draft…");
                    }
                    Draft::Writing { .. } => {
                        ui.weak("Saving this draft locally…");
                    }
                    Draft::Unavailable | Draft::Different(_) => {
                        ui.weak("Couldn’t verify this draft. Close and reopen to check it.");
                    }
                    Draft::Ready { .. } => {}
                }
                let mut changed = false;
                if ready.is_some() || !form.body.is_empty() {
                    let before = form.body.len();
                    crate::linked_format::composer_shortcut(
                        ui,
                        field,
                        &mut form.body,
                        form.armed && ready.is_some(),
                        &mut form.format_ime,
                        wire::MAX_TEXT,
                    );
                    let edit = ui.add_enabled(
                        ready.is_some(),
                        egui::TextEdit::multiline(&mut form.body)
                            .id(field)
                            .desired_width(ui.available_width())
                            .desired_rows(2)
                            .hint_text("Write a message")
                            .char_limit(wire::MAX_TEXT),
                    );
                    if form.focus_text && edit.enabled() && idle {
                        edit.request_focus();
                        form.focus_text = false;
                    }
                    // The only shortcut mutation inserts/removes marker pairs.
                    changed = edit.changed() || form.body.len() != before;
                    if changed {
                        form.inline_dirty = true;
                        form.note = None;
                    }
                }
                let can_format = form.armed
                    && ready.is_some()
                    && quote_ready
                    && !changed
                    && !form.format_ime
                    && ctx.input(|input| {
                        input.focused
                            && !input
                                .raw
                                .events
                                .iter()
                                .any(|event| matches!(event, egui::Event::Ime(_)))
                    })
                    && crate::linked_format::composer_has_selection(&ctx, field, &form.body);
                let requested_format = inline_format_controls(ui, can_format);
                if let Some(kind) = requested_format {
                    if crate::linked_format::format_composer_selection(
                        &ctx,
                        field,
                        &mut form.body,
                        kind,
                        wire::MAX_TEXT,
                    ) {
                        form.inline_dirty = true;
                        form.note = None;
                    } else {
                        form.note = Some("That style can’t be applied to this selection.");
                    }
                    // Restore the selection’s editor after an explicit
                    // toolbar activation, never another chat’s editor.
                    ctx.memory_mut(|memory| memory.request_focus(field));
                }
                let over_limit = inline_byte_budget(ui, form.body.len(), true);
                if let Some(note) = form.note {
                    ui.weak(note);
                } else if !over_limit {
                    if form.inline_dirty {
                        ui.weak(
                            "Unsaved changes. Save the draft to keep them when you leave this chat.",
                        );
                    } else if ready.is_some_and(|(_, stored)| stored) {
                        ui.weak("Saved locally. Nothing was sent.");
                    } else if ready.is_some() {
                        ui.weak("Enter adds a line. Review your text before sending.");
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    let armed =
                        form.armed && !changed && requested_format.is_none() && !form.format_ime;
                    let writable = armed && ready.is_some() && quote_ready;
                    let emoji = ui
                        .add_enabled(writable, egui::Button::new("Emoji…"))
                        .on_hover_text("Insert emoji  ·  Ctrl+.");
                    if super::star_action::fresh_activation(&ctx, &emoji)
                        || (writable
                            && ui.memory(|memory| {
                                memory.has_focus(field) && memory.had_focus_last_frame(field)
                            })
                            && ui.input_mut(|input| {
                                input.consume_key(egui::Modifiers::CTRL, Key::Period)
                            }))
                    {
                        return Action::Emoji;
                    }
                    let review = ui.add_enabled(
                        writable && wire::valid_text(&form.body),
                        egui::Button::new(if form.visit.group && form.quote_target.is_some() {
                            "Review group reply…"
                        } else if form.visit.group {
                            "Review group send…"
                        } else if form.quote_target.is_some() {
                            "Review reply…"
                        } else {
                            "Review send…"
                        })
                        .shortcut_text(ctx.format_shortcut(&INLINE_REVIEW_SEND)),
                    );
                    if super::star_action::fresh_activation(&ctx, &review)
                        || (review.enabled()
                            && consume_inline_shortcut(ui, field, &INLINE_REVIEW_SEND))
                    {
                        // This is the same review transition as clicking
                        // the button, never the final confirmation.
                        return Action::Review;
                    }
                    let save = ui.add_enabled(
                        writable
                            && form.inline_dirty
                            && (!form.body.is_empty() || form.quote_target.is_some())
                            && form.body.len() <= wire::MAX_TEXT
                            && !form.body.contains('\0'),
                        egui::Button::new("Save draft locally")
                            .shortcut_text(ctx.format_shortcut(&INLINE_SAVE_DRAFT)),
                    );
                    if super::star_action::fresh_activation(&ctx, &save)
                        || (save.enabled()
                            && consume_inline_shortcut(ui, field, &INLINE_SAVE_DRAFT))
                    {
                        return Action::Save;
                    }
                    if form.quote_target.is_some() {
                        let remove = ui.add_enabled(
                            armed && ready.is_some(),
                            egui::Button::new("Remove reply"),
                        );
                        if super::star_action::fresh_activation(&ctx, &remove) {
                            return Action::RemoveReply;
                        }
                    }
                    if ready.is_some_and(|(_, stored)| stored) {
                        let discard =
                            ui.add_enabled(armed, egui::Button::new("Discard saved draft…"));
                        if super::star_action::fresh_activation(&ctx, &discard) {
                            return Action::Discard;
                        }
                    }
                    if !form.visit.group
                        && form.quote_target.is_none()
                        && !durable.history_pending(form.visit.chat)
                    {
                        let poll = ui.add_enabled(writable, egui::Button::new("Create poll…"));
                        if super::star_action::fresh_activation(&ctx, &poll) {
                            return Action::Poll;
                        }
                    }
                    let close = ui.add_enabled(
                        armed && !matches!(form.draft, Draft::Writing { .. }),
                        egui::Button::new(if form.inline_dirty {
                            "Close composer…"
                        } else {
                            "Close composer"
                        }),
                    );
                    if super::star_action::fresh_activation(&ctx, &close) {
                        return Action::Close;
                    }
                    Action::None
                })
                .inner
            })
            .inner;
        match action {
            Action::None if !form.armed && idle => {
                form.armed = true;
                ctx.request_repaint();
            }
            Action::None => {}
            Action::RemoveReply => {
                // Only this explicit gesture detaches a reply from the text.
                // The saved draft is untouched until a separate save/discard.
                form.quote = None;
                form.quote_target = None;
                form.inline_dirty =
                    !form.body.is_empty() || form.draft.ready().is_some_and(|(_, stored)| stored);
                form.note = None;
                form.back_to_inline(&ctx);
            }
            Action::Emoji => {
                form.emoji = Some(crate::composer::LinkedEmoji::open(&ctx, field, &form.body));
                form.armed = false;
                form.focus_text = false;
                ctx.memory_mut(|memory| memory.surrender_focus(field));
                ctx.request_repaint();
            }
            Action::Save => form.write_draft(&ctx, durable, true),
            Action::Review | Action::Discard => {
                // Require a neutral pass and a new confirmation in the
                // modal. No provider call or attempt reservation happens here.
                form.surface = Surface::InlineReview;
                form.discard_review = matches!(action, Action::Discard);
                // Plain group text and group replies share the same
                // separate final group confirmation.
                form.group_review = form.visit.group && !form.discard_review;
                form.armed = false;
                form.focus_text = false;
                form.format_ime = false;
                ctx.memory_mut(|memory| memory.surrender_focus(field));
                ctx.request_repaint();
            }
            Action::Poll => {
                // Open the existing separate poll composer. Keep this
                // exact draft in the dock; the poll path never consumes it.
                form.armed = false;
                form.focus_text = false;
                form.format_ime = false;
                self.poll_requested = true;
                ctx.memory_mut(|memory| memory.surrender_focus(field));
                ctx.request_repaint();
            }
            Action::Close if form.inline_dirty => {
                // No text is saved or abandoned by the gesture that opens
                // this review. Retain the same Visit and in-memory draft.
                form.surface = Surface::InlineClose;
                form.armed = false;
                form.focus_text = false;
                form.format_ime = false;
                ctx.memory_mut(|memory| memory.surrender_focus(field));
                ctx.request_repaint();
            }
            Action::Close => self.hide(&ctx),
        }
    }

    fn show_inline_close(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
    ) {
        let Some(form) = &mut self.form else {
            return;
        };
        if !session.is_some_and(|worker| form.visit.session(worker))
            || !form.visit.inline_current(ctx, model, durable)
            || !model
                .active_chat()
                .is_some_and(|chat| chat.name == form.recipient_label)
            || self.pending.is_some()
            || ctx.input(|input| input.viewport().close_requested())
        {
            self.hide(ctx);
            return;
        }
        let saving = matches!(form.draft, Draft::Writing { .. });
        let bytes = form.body.len();
        let otherwise_saveable = form.inline_dirty
            && form
                .draft
                .ready()
                .is_some_and(|(version, _)| version.route() == form.visit.route())
            && form.inline_quote_ready()
            && (!form.body.is_empty() || form.quote_target.is_some())
            && !form.body.contains('\0');
        let can_save = otherwise_saveable && bytes <= wire::MAX_TEXT;

        enum Action {
            None,
            KeepWriting,
            SaveAndClose,
            CloseWithoutSaving,
        }
        let modal =
            egui::Modal::new(form.visit.inline_editor().with("close-review")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.heading("Unsaved changes");
                ui.label(&form.recipient_label);
                if saving {
                    ui.weak("Saving this draft locally…");
                    return Action::None;
                }
                ui.label(
                    "Save a local draft, or close and leave any previously saved draft unchanged.",
                );
                if let Some(note) = form.note {
                    ui.weak(note);
                }
                if !can_save {
                    let size_explained = otherwise_saveable && inline_byte_budget(ui, bytes, false);
                    if !size_explained {
                        ui.weak(
                            "These edits can’t be saved as they are. Keep writing to review them.",
                        );
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    let keep = ui.add_enabled(form.armed, egui::Button::new("Keep writing"));
                    let save = ui.add_enabled(
                        form.armed && can_save,
                        egui::Button::new("Save draft and close"),
                    );
                    let close =
                        ui.add_enabled(form.armed, egui::Button::new("Close without saving"));
                    for (response, action) in [
                        (keep, Action::KeepWriting),
                        (save, Action::SaveAndClose),
                        (close, Action::CloseWithoutSaving),
                    ] {
                        if super::star_action::fresh_activation(ctx, &response) {
                            return action;
                        }
                    }
                    Action::None
                })
                .inner
            });
        if saving {
            // Do not imply that Cancel can undo an explicitly submitted
            // local save. Wait for acknowledgement of the versioned write.
            return;
        }
        if !form.armed {
            if neutral(ctx) {
                form.armed = true;
            }
            ctx.request_repaint();
            return;
        }
        if modal.should_close() {
            form.back_to_inline(ctx);
            return;
        }
        match modal.inner {
            Action::None => {}
            Action::KeepWriting => form.back_to_inline(ctx),
            Action::SaveAndClose if can_save => form.write_draft(ctx, durable, true),
            Action::SaveAndClose => {}
            Action::CloseWithoutSaving => self.hide(ctx),
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
    ) {
        let Some(form) = &mut self.form else {
            return;
        };
        if form.surface == Surface::Inline && form.emoji.is_none() {
            return;
        }
        if form.surface == Surface::InlineClose {
            self.show_inline_close(ctx, model, durable, session);
            return;
        }
        if closing(ctx) {
            if (form.inline_review() || form.emoji.is_some())
                && self.pending.is_none()
                && !ctx.input(|input| input.viewport().close_requested())
            {
                form.back_to_inline(ctx);
            } else {
                self.hide(ctx);
            }
            return;
        }
        if !session.is_some_and(|worker| form.visit.session(worker))
            || !form.visit.current(ctx, model, durable)
            || !model
                .active_chat()
                .is_some_and(|chat| chat.name == form.recipient_label)
        {
            self.hide(ctx);
            return;
        }
        let busy = self.pending.is_some();
        if !busy
            && (form.emoji.is_some() || (form.inline_review() && !form.discard_review))
            && !form.inline_quote_ready()
            && form.visit.inline_current(ctx, model, durable)
        {
            // The original changed while the picker or confirmation was
            // visible. Keep the unsent text, but invalidate that review.
            form.back_to_inline(ctx);
            return;
        }
        if form.emoji.is_some() {
            if form.surface != Surface::Inline
                || busy
                || !form.inline_quote_ready()
                || form
                    .draft
                    .ready()
                    .is_none_or(|(version, _)| version.route() != form.visit.route())
                || !form.visit.inline_current(ctx, model, durable)
            {
                self.hide(ctx);
            } else {
                form.show_emoji(ctx, model.dark);
            }
            return;
        }
        let inline_review = form.inline_review();
        if inline_review {
            let current = if form.discard_review {
                form.visit.inline_current(ctx, model, durable)
            } else {
                form.inline_send_current(ctx, model, durable)
            };
            if !current {
                self.hide(ctx);
                return;
            }
        }
        if form.focus_text && editor_focus_interrupted(ctx) {
            form.focus_text = false;
        }
        let neutral = neutral(ctx);
        enum Action {
            None,
            Close,
            ResumeSaved,
            SaveDraft,
            ReviewDiscard,
            KeepDraft,
            DiscardDraft,
            RemoveReply,
            Revise,
            Send,
            Poll,
        }
        let modal = egui::Modal::new(Id::new("whatsapp-outbound")).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.heading(if form.discard_review {
                "Discard this saved draft?"
            } else if inline_review && form.visit.group && form.quote_target.is_some() {
                "Review WhatsApp group reply"
            } else if inline_review && form.visit.group {
                "Review WhatsApp group text"
            } else if inline_review && form.quote_target.is_some() {
                "Review WhatsApp reply"
            } else if inline_review {
                "Review WhatsApp text"
            } else if form.visit.group && form.quote_target.is_some() {
                if form.group_review { "Confirm group reply" } else { "Reply in WhatsApp group" }
            } else if form.visit.group {
                if form.group_review { "Confirm group text" } else { "Write WhatsApp group text" }
            } else if form.visit.is_self_chat() { "Write to yourself on WhatsApp" }
            else if form.quote_target.is_some() { "Reply on WhatsApp" } else { "Write WhatsApp text" });
            ui.label(&form.recipient_label);
            if form.visit.is_self_chat() {
                ui.weak("Only addresses your own linked WhatsApp account. This isn’t a local note.");
            } else if inline_review && form.visit.group && form.quote_target.is_some() {
                ui.weak("Saved WhatsApp group");
            } else {
                ui.weak(format!("{} #{}", if form.visit.group { "Saved WhatsApp group" } else { "Conversation" }, form.visit.chat));
            }
            let ready = form.draft.ready();
            let button_ready = form.armed && !busy;
            if form.discard_review {
                ui.label("Remove this text and reply from the local draft. No message will be sent.");
                return ui.horizontal_wrapped(|ui| {
                    if ui.button("Keep draft").clicked() { return Action::KeepDraft; }
                    let discard=ui.add_enabled(button_ready && ready.is_some(), egui::Button::new("Discard saved draft"));
                    if super::star_action::fresh_activation(ctx,&discard) { return Action::DiscardDraft; }
                    Action::None
                }).inner;
            }
            match &form.draft {
                Draft::Loading(_) => { ui.weak("Checking this chat’s saved draft…"); }
                Draft::Writing { .. } => { ui.weak("Saving changes to this workspace…"); }
                Draft::Different(_) => { ui.label("This chat already has a saved draft for a different reply or for a plain message. Open that draft without changing its target, or close this form."); }
                Draft::Unavailable => { ui.weak("Couldn’t verify this chat’s draft. Nothing will be sent. Close and reopen the composer to check."); }
                Draft::Ready { stored: true, .. } if !form.group_review => { ui.weak("This chat has a local saved draft. Saving an edit doesn’t send it."); }
                Draft::Ready { stored: false, .. } if !form.group_review => { ui.weak("Save draft locally to keep unsent text when closing."); }
                Draft::Ready { .. } => {}
            }
            if inline_review && !form.visit.group {
                ui.weak(if form.quote_target.is_some() {
                    "This sends your reply with the quoted message to this saved direct chat."
                } else {
                    "This sends the text below to this saved direct chat. Wasabi won’t automatically resend it."
                });
            }
            if form.visit.group && form.group_review {
                if form.quote.is_some() {
                    ui.weak("This sends your reply and the saved quote to this group, not just to the author. Wasabi rechecks group membership and the quoted author.");
                } else {
                    ui.weak("Sending checks your current group membership and the group’s posting settings. This sends plain text to this group, not a direct message.");
                }
            }
            match &form.quote {
                Some(Quote::Ready(quote)) => {
                    if inline_review && form.visit.group {
                        ui.strong("Quoted group message");
                        ui.weak(inline_group_quote_author(quote));
                    } else {
                        ui.label(format!("Reply to saved message #{}", quote.message));
                        if let Some(author)=&quote.group_caption {ui.weak(author);}
                    }
                    if (form.visit.group && form.group_review) || (inline_review && !busy) {
                        egui::ScrollArea::vertical().id_salt(if form.visit.group { "linked-group-quote-review" } else { "linked-direct-quote-review" })
                            .max_height(105.0).show(ui,|ui|{ui.label(&quote.body);});
                    } else {
                        ui.add(egui::Label::new(quote.body.chars().take(180).collect::<String>()).truncate());
                    }
                }
                Some(Quote::Loading(_)) => { ui.weak("Checking the exact saved quote…"); }
                Some(Quote::Missing) => { ui.weak("Wasabi couldn’t verify this reply target. Remove it explicitly to write a plain message."); }
                None => {}
            }
            let quote_confirmable = form.quote_target.is_none() || matches!(&form.quote, Some(Quote::Ready(_)));
            if inline_review || (form.visit.group && form.group_review && !busy) {
                if !busy {
                    if inline_review && form.quote_target.is_some() { ui.strong("Your reply"); }
                    egui::ScrollArea::vertical().max_height(185.0).show(ui, |ui| { ui.label(&form.body); });
                }
            } else if ready.is_some() || !form.body.is_empty() {
                let editable = !busy && ready.is_some();
                crate::linked_format::composer_shortcut(
                    ui, editor(), &mut form.body,
                    editable && form.armed && !form.group_review, &mut form.format_ime, wire::MAX_TEXT,
                );
                let editor = ui.add_enabled(
                    editable,
                    egui::TextEdit::multiline(&mut form.body)
                        .id(editor())
                        .desired_width(415.0)
                        .desired_rows(4)
                        .char_limit(wire::MAX_TEXT),
                );
                if form.focus_text && editor.enabled() && neutral {
                    editor.request_focus();
                    form.focus_text = false;
                }
                if editable && !form.group_review {
                    ui.weak("Select text: Ctrl+B bold · Ctrl+I italic · Ctrl+Shift+X strike · Ctrl+Shift+M monospace");
                }
            }
            if let Some(note) = form.note { ui.weak(note); }
            if !busy && form.body.len() > wire::MAX_TEXT { ui.weak("The text is too long to save or send."); }
            if busy { ui.weak("Waiting for the result. Closing this panel won’t resend anything."); }
            ui.horizontal_wrapped(|ui| {
                if inline_review && !busy {
                    let edit = ui.add_enabled(button_ready, egui::Button::new("Back to edit"));
                    if super::star_action::fresh_activation(ctx, &edit) { return Action::Revise; }
                } else if ui.button("Close").clicked() {
                    return Action::Close;
                }
                if matches!(&form.draft, Draft::Different(_)) {
                    let resume=ui.add_enabled(button_ready,egui::Button::new("Open saved draft"));
                    if super::star_action::fresh_activation(ctx,&resume) { return Action::ResumeSaved; }
                    return Action::None;
                }
                let Some((_, stored)) = ready else { return Action::None; };
                if form.group_review && !inline_review && !busy && ui.button("Edit text").clicked_by(PointerButton::Primary) { return Action::Revise; }
                let send = ui.add_enabled(button_ready && quote_confirmable && wire::valid_text(&form.body),
                    egui::Button::new(if form.visit.group {
                        if inline_review && form.quote_target.is_some() { "Confirm group reply" }
                        else if form.group_review { "Confirm group send" } else { "Review group send" }
                    } else if inline_review && form.quote_target.is_some() { "Confirm reply on WhatsApp" }
                    else if inline_review { "Confirm send on WhatsApp" }
                    else if form.visit.is_self_chat() { "Send to yourself" } else { "Send on WhatsApp" }));
                if super::star_action::fresh_activation(ctx,&send) { return Action::Send; }
                if !form.group_review && !inline_review {
                    let save=ui.add_enabled(button_ready && quote_confirmable && form.body.len()<=wire::MAX_TEXT
                        && !form.body.contains('\0') && (!form.body.is_empty() || form.quote_target.is_some()),
                        egui::Button::new("Save draft locally"));
                    if super::star_action::fresh_activation(ctx,&save) { return Action::SaveDraft; }
                    if form.quote_target.is_some() {
                        let remove=ui.add_enabled(button_ready,egui::Button::new("Remove reply"));
                        if super::star_action::fresh_activation(ctx,&remove) { return Action::RemoveReply; }
                    }
                    if stored {
                        let discard=ui.add_enabled(button_ready,egui::Button::new("Discard saved draft…"));
                        if super::star_action::fresh_activation(ctx,&discard) { return Action::ReviewDiscard; }
                    }
                    if !form.visit.group && !form.visit.is_self_chat() && form.quote_target.is_none()
                        && crate::inbox::ordinary_linked_route(ctx, durable, form.visit.chat) && durable.context_chat(form.visit.chat).is_none()
                        && !durable.history_pending(form.visit.chat) && !durable.archived_locally(form.visit.chat)
                        && super::star_action::fresh_activation(ctx,&ui.add_enabled(button_ready,egui::Button::new("Create poll…"))) {
                        return Action::Poll;
                    }
                }
                Action::None
            }).inner
        });
        if closing(ctx) || modal.should_close() || matches!(modal.inner, Action::Close) {
            if inline_review && !busy && !ctx.input(|input| input.viewport().close_requested()) {
                form.back_to_inline(ctx);
            } else {
                self.hide(ctx);
            }
            return;
        }
        if !session.is_some_and(|worker| form.visit.session(worker)) {
            self.hide(ctx);
            return;
        }
        match modal.inner {
            Action::Close | Action::None => {
                if neutral && !form.armed {
                    form.armed = true;
                    ctx.request_repaint();
                }
            }
            Action::ResumeSaved => {
                if let Draft::Different(saved) =
                    std::mem::replace(&mut form.draft, Draft::Unavailable)
                {
                    form.load_draft(durable, saved, None);
                    form.focus_text = true;
                }
                form.armed = false;
                ctx.request_repaint();
            }
            Action::SaveDraft => form.write_draft(ctx, durable, true),
            Action::DiscardDraft => {
                if inline_review {
                    form.back_to_inline(ctx);
                }
                form.write_draft(ctx, durable, false);
            }
            Action::ReviewDiscard | Action::KeepDraft => {
                if inline_review {
                    form.back_to_inline(ctx);
                } else {
                    form.discard_review = matches!(modal.inner, Action::ReviewDiscard);
                    form.armed = false;
                }
                ctx.memory_mut(|memory| memory.surrender_focus(editor()));
                ctx.request_repaint();
            }
            Action::RemoveReply => {
                form.quote = None;
                form.quote_target = None;
                form.armed = false;
                ctx.request_repaint();
            }
            Action::Poll => {
                form.armed = false;
                self.poll_requested = true;
                ctx.memory_mut(|memory| memory.surrender_focus(editor()));
                ctx.request_repaint();
            }
            Action::Revise => {
                if inline_review {
                    form.back_to_inline(ctx);
                } else {
                    form.group_review = false;
                    form.armed = false;
                    ctx.request_repaint();
                }
            }
            Action::Send => {
                if inline_review && !form.inline_send_current(ctx, model, durable) {
                    self.hide(ctx);
                    return;
                }
                if form.visit.group && !form.group_review {
                    form.group_review = true;
                    form.armed = false;
                    ctx.memory_mut(|memory| memory.surrender_focus(editor()));
                    ctx.request_repaint();
                    return;
                }
                let Some((draft, _)) = form.draft.ready() else {
                    return;
                };
                let quote = match &form.quote {
                    None if form.quote_target.is_none() => None,
                    Some(Quote::Ready(quote)) => Some(quote.choice),
                    _ => return,
                };
                form.armed = false;
                let mut attempt = [0; 16];
                if getrandom::fill(&mut attempt).is_err() || attempt == [0; 16] {
                    form.note = Some(
                        "Couldn’t prepare a unique send. Nothing was handed to the connection.",
                    );
                    return;
                }
                match durable.authorize_whatsapp_text(
                    draft,
                    attempt,
                    form.body.clone(),
                    quote,
                    SendTarget {
                        peer: form.visit.peer,
                        group: form.visit.group,
                        label: form.recipient_label.clone(),
                    },
                ) {
                    Ok(ticket) => {
                        form.note = None;
                        form.body.clear();
                        egui::text_edit::TextEditState::default().store(ctx, editor());
                        forget_inline_editor(ctx, form.visit);
                        self.pending = Some(Pending::Prepare(form.visit, attempt, ticket));
                    }
                    Err(Error::QueueFull) => {
                        form.note = Some("Local storage is busy. Nothing was sent.")
                    }
                    Err(_) => {
                        form.note =
                            Some("This chat isn’t available for sending on this connection.")
                    }
                }
                ctx.request_repaint();
            }
        }
    }
}

// The editor counts characters for its input guard, while the existing
// draft and wire checks count UTF-8 bytes. This is feedback only.
fn inline_byte_budget(ui: &mut egui::Ui, bytes: usize, show_near_limit: bool) -> bool {
    let limit = wire::MAX_TEXT;
    let response = if bytes > limit {
        let excess = bytes - limit;
        let unit = if excess == 1 { "byte" } else { "bytes" };
        ui.colored_label(
            ui.visuals().error_fg_color,
            format!("{bytes} / {limit} bytes. Remove {excess} {unit} to save or send."),
        )
    } else if show_near_limit && bytes >= limit.saturating_sub(1024) {
        ui.weak(format!("{bytes} / {limit} bytes"))
    } else {
        return false;
    };
    response.on_hover_text("Some characters, including many emoji, use more than one byte.");
    bytes > limit
}

// QuoteReview's store projection is exactly "display name · EIGHTHEX".
// Remove that opaque suffix from new inline surfaces. Unknown or ambiguous
// projections use a neutral label, never the raw caption or a guessed alias.
fn inline_group_quote_author(quote: &QuoteReview) -> &str {
    quote
        .group_caption
        .as_deref()
        .and_then(|caption| caption.split_once(" · "))
        .filter(|(name, suffix)| {
            !name.is_empty()
                && suffix.len() == 8
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
        })
        .map_or("Group member", |(name, _)| name)
}

fn inline_format_controls(ui: &mut egui::Ui, enabled: bool) -> Option<crate::linked_format::Mark> {
    use crate::linked_format::Mark;
    use egui::RichText;

    ui.horizontal_wrapped(|ui| {
        ui.weak("Format selection");
        let mut requested = None;
        for (kind, label, shortcut) in [
            (Mark::Bold, RichText::new("Bold").strong(), "Ctrl+B"),
            (Mark::Italic, RichText::new("Italic").italics(), "Ctrl+I"),
            (
                Mark::Strike,
                RichText::new("Strike").strikethrough(),
                "Ctrl+Shift+X",
            ),
            (
                Mark::Mono,
                RichText::new("Monospace").monospace(),
                "Ctrl+Shift+M",
            ),
        ] {
            let response = ui
                .add_enabled(enabled, egui::Button::new(label).small())
                .on_hover_text(shortcut);
            if requested.is_none() && super::star_action::fresh_activation(ui.ctx(), &response) {
                requested = Some(kind);
            }
        }
        requested
    })
    .inner
}

fn forget_emoji_search(ctx: &Context, visit: Visit) {
    let search = visit.inline_editor().with("emoji-query");
    ctx.memory_mut(|memory| memory.surrender_focus(search));
    ctx.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(search));
}

fn forget_inline_editor(ctx: &Context, visit: Visit) {
    forget_emoji_search(ctx, visit);
    let id = visit.inline_editor();
    ctx.memory_mut(|memory| memory.surrender_focus(id));
    ctx.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id));
}

fn consume_inline_shortcut(ui: &egui::Ui, field: Id, shortcut: &egui::KeyboardShortcut) -> bool {
    ui.memory(|memory| memory.has_focus(field) && memory.had_focus_last_frame(field))
        && ui.input_mut(|input| {
            input.focused
                && !input.pointer.any_down()
                // Use the raw frame to reject competing input even if an
                // earlier widget consumed it. The final consume proves this
                // exact fresh key is still available to this editor.
                && matches!(input.raw.events.as_slice(), [egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                }] if *key == shortcut.logical_key && modifiers.matches_exact(shortcut.modifiers))
                && input.consume_shortcut(shortcut)
        })
}

fn editor_focus_interrupted(ctx: &Context) -> bool {
    ctx.input(|input| {
        input.raw.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Key {
                    key: Key::Tab | Key::ArrowUp | Key::ArrowDown,
                    pressed: true,
                    ..
                } | egui::Event::PointerButton { pressed: true, .. }
            )
        })
    })
}

fn neutral(ctx: &Context) -> bool {
    ctx.input(|input| {
        input.raw.events.is_empty()
            && !input.key_down(Key::Enter)
            && !input.key_down(Key::Space)
            && !input.pointer.any_down()
    })
}

fn discard(worker: &mut Session, attempt: Attempt) {
    if !worker.reply(Control::Discard { attempt }) {
        worker.stop();
    }
}

fn editor() -> Id {
    Id::new("whatsapp-outbound-editor")
}

fn closing(ctx: &Context) -> bool {
    ctx.input(|input| input.viewport().close_requested() || input.key_pressed(Key::Escape))
}
