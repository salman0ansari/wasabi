//! One explicit modal for plain WhatsApp sends, separate from local drafts
//! and the outbox. No background scan, replay, generic target or keyboard
//! action outside this currently scoped confirmation.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key, Modifiers, PointerButton};
use wasabi_backend::{
    application::{Error, Ticket},
    whatsapp_text::{AuthorizedText, SendTarget, Submission, relations::QuoteReview},
};

use crate::{durable_text::DurableText, model::Model, shell};

use super::{
    Session, Status, TransmitReply,
    wire::{self, Attempt, Control, Scope, SendOutcome},
};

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

    fn session(self, worker: &Session) -> bool {
        worker.epoch == self.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(),Status::Linked(account) if account==self.account)
    }

    fn current(self, ctx: &Context, model: &Model, durable: &DurableText) -> bool {
        Self::at(ctx, model, durable, self.account, self.epoch) == Some(self)
            && (!self.group
                || (crate::inbox::ordinary_all_route(ctx)
                    && durable.context_chat(self.chat).is_none()
                    && !durable.history_pending(self.chat)))
    }
}

enum Quote {
    Loading(Ticket<QuoteReview>),
    Ready(QuoteReview),
    Missing,
}

struct Form {
    visit: Visit,
    recipient_label: String,
    group_review: bool,
    quote: Option<Quote>,
    quote_target: Option<u64>,
    body: String,
    armed: bool,
    note: Option<&'static str>,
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
        self.pending.is_none() && !durable.archived_locally(chat) && session.is_some_and(|worker| {
            worker.live.load(Ordering::Acquire)
                && matches!(
                    worker.status(),
                    Status::Linked(account) if durable.whatsapp_chat_scope(chat) == Some(account)
                )
        })
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
    ) {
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
                group_review: false,
                body: String::new(),
                quote: None,
                quote_target: None,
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
        if !replyable || !self.can_open(session, durable, chat) {
            return;
        }
        self.open(ctx, model, durable, session);
        if let Some(form) = self
            .form
            .as_mut()
            .filter(|form| form.visit.chat == chat && form.visit.current(ctx, model, durable))
        {
            form.quote_target = Some(message);
            form.quote = Some(
                match durable.review_whatsapp_quote(form.visit.account, chat, message) {
                    Ok(ticket) => Quote::Loading(ticket),
                    Err(_) => Quote::Missing,
                },
            );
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

    pub(super) fn hide(&mut self, ctx: &Context) {
        self.form = None;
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
            !form.visit.current(ctx, model, durable)
                || !model
                    .active_chat()
                    .is_some_and(|c| c.name == form.recipient_label)
        }) {
            self.hide(ctx);
        }
        if let Some(form) = &mut self.form
            && let Some(Quote::Loading(ticket)) = &form.quote
        {
            if let Some(quote) = ticket.poll() {
                form.quote = Some(quote.map_or(Quote::Missing, Quote::Ready));
                form.armed = false;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(40));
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
                self.finish(ctx, visit, "Local handoff unconfirmed. Check this chat’s receipt status; Wasabi won’t resend it.");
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

    pub(super) fn show(&mut self, ctx: &Context, model: &Model, durable: &DurableText) {
        if closing(ctx) {
            self.hide(ctx);
            return;
        }
        let Some(form) = &mut self.form else {
            return;
        };
        if !form.visit.current(ctx, model, durable)
            || !model
                .active_chat()
                .is_some_and(|chat| chat.name == form.recipient_label)
        {
            self.hide(ctx);
            return;
        }
        let busy = self.pending.is_some();
        let neutral = ctx.input(|input| {
            input.raw.events.is_empty()
                && !input.key_down(Key::Enter)
                && !input.key_down(Key::Space)
                && !input.pointer.any_down()
        });
        let modal = egui::Modal::new(Id::new("whatsapp-outbound")).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.heading(if form.visit.group && form.quote.is_some() {
                if form.group_review { "Confirm group reply" } else { "Reply in WhatsApp group" }
            } else if form.visit.group {
                if form.group_review { "Confirm group text" } else { "Write WhatsApp group text" }
            } else if form.quote.is_some() {
                "Reply on WhatsApp"
            } else { "Send WhatsApp text" });
            ui.label(&form.recipient_label);
            ui.weak(format!("{} #{}", if form.visit.group { "Saved WhatsApp group" } else { "Conversation" }, form.visit.chat));
            if form.visit.group && form.group_review {
                if form.quote.is_some() {
                    ui.weak("This sends your reply and the saved quote to this group, not just to the author. Wasabi rechecks group membership and the quoted author.");
                } else {
                    ui.weak("Sending checks your current group membership and the group’s posting settings. This sends plain text to this group, not a direct message.");
                }
            }
            match &form.quote {
                Some(Quote::Ready(quote)) => {
                    ui.label(format!("Reply to saved message #{}", quote.message));
                    if let Some(author)=&quote.group_caption {ui.weak(author);}
                    if form.visit.group && form.group_review {
                        egui::ScrollArea::vertical().id_salt("linked-group-quote-review")
                            .max_height(105.0).show(ui,|ui|{ui.label(&quote.body);});
                    } else {
                        ui.add(egui::Label::new(quote.body.chars().take(180).collect::<String>())
                            .truncate());
                    }
                }
                Some(Quote::Loading(_)) => {
                    ui.weak("Checking the exact saved quote…");
                }
                Some(Quote::Missing) => {
                    ui.weak("Wasabi couldn’t verify this reply target. Nothing will be sent.");
                }
                None => {}
            }
            let quote_confirmable = matches!(&form.quote, None | Some(Quote::Ready(_)));
            if form.visit.group && form.group_review && !busy {
                egui::ScrollArea::vertical().max_height(185.0).show(ui, |ui| { ui.label(&form.body); });
            } else if !form.group_review {
                ui.add_enabled(
                    !busy && quote_confirmable,
                    egui::TextEdit::multiline(&mut form.body)
                        .id(editor())
                        .desired_width(415.0)
                        .desired_rows(4)
                        .char_limit(wire::MAX_TEXT),
                );
            }
            if let Some(note) = form.note {
                ui.weak(note);
            }
            if !busy && form.body.len() > wire::MAX_TEXT {
                ui.weak("The text is too long to send.");
            }
            if busy {
                ui.weak("Waiting for the result. Closing this panel won’t resend anything.");
            }
            ui.horizontal(|ui| {
                let close = ui
                    .button(if busy { "Close" } else { "Cancel" })
                    .clicked_by(PointerButton::Primary);
                let revise = form.group_review && !busy && ui.button("Edit text").clicked_by(PointerButton::Primary);
                let enabled =
                    form.armed && !busy && quote_confirmable && wire::valid_text(&form.body);
                let button = ui.add_enabled(enabled, egui::Button::new(if form.visit.group {
                    if form.group_review { "Confirm group send" } else { "Review group send" }
                } else { "Send on WhatsApp" }));
                let send = enabled
                    && (button.clicked_by(PointerButton::Primary)
                        || (button.has_focus()
                            && !button.gained_focus()
                            && ui.input(|input| {
                                input.events.iter().any(|event| {
                                    matches!(
                                        event,
                                        egui::Event::Key {
                                            key: Key::Enter | Key::Space,
                                            pressed: true,
                                            repeat: false,
                                            modifiers: Modifiers::NONE,
                                            ..
                                        }
                                    )
                                })
                            })));
                let create_poll=!form.visit.group && form.quote.is_none() && !busy
                    && crate::inbox::ordinary_all_route(ctx) && durable.context_chat(form.visit.chat).is_none()
                    && !durable.history_pending(form.visit.chat) && !durable.archived_locally(form.visit.chat)
                    && super::star_action::fresh_activation(ctx,
                        &ui.add_enabled(form.armed,egui::Button::new("Create poll…")));
                (close, send, revise,create_poll)
            })
            .inner
        });
        let (close, send, revise, create_poll) = modal.inner;
        if close || modal.should_close() {
            self.hide(ctx);
            return;
        }
        if create_poll {
            form.armed = false;
            self.poll_requested = true;
            ctx.memory_mut(|memory| memory.surrender_focus(editor()));
            ctx.request_repaint();
            return;
        }
        if revise {
            form.group_review = false;
            form.armed = false;
            ctx.request_repaint();
            return;
        }
        if send {
            if form.visit.group && !form.group_review {
                form.group_review = true;
                form.armed = false;
                ctx.memory_mut(|memory| memory.surrender_focus(editor()));
                ctx.request_repaint();
                return;
            }
            let quote = match &form.quote {
                None => None,
                Some(Quote::Ready(quote)) => Some(quote.choice),
                _ => return,
            };
            form.armed = false;
            let mut attempt = [0; 16];
            if getrandom::fill(&mut attempt).is_err() || attempt == [0; 16] {
                form.note =
                    Some("Couldn’t prepare a unique send. Nothing was handed to the connection.");
                return;
            }
            match durable.authorize_whatsapp_text(
                form.visit.chat,
                form.visit.account,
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
                    form.body.clear();
                    egui::text_edit::TextEditState::default().store(ctx, editor());
                    self.pending = Some(Pending::Prepare(form.visit, attempt, ticket));
                }
                Err(Error::QueueFull) => {
                    form.note = Some("Local storage is busy. Nothing was sent.");
                }
                Err(_) => {
                    form.note = Some("This chat isn’t available for sending on this connection.");
                }
            }
            ctx.request_repaint();
        } else if neutral && !form.armed {
            form.armed = true;
            ctx.request_repaint();
        }
    }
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
