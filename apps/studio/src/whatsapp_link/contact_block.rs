//! One saved exact contact at a time. This action doesn't query the blocklist,
//! infer current status from a request, or touch local chats and drafts.
use eframe::egui::{self, Context, Id, Key};
use std::{sync::atomic::Ordering, time::Duration};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::contacts::{BlockContactChoice, BlockContactTarget},
};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{ContactBlockAction, ContactBlockOutcome, Scope},
};
use crate::{durable_text::DurableText, shell};

#[derive(Clone, Copy)]
struct Owner {
    account: Scope,
    epoch: u64,
    actor: u128,
    window: u64,
    selection: u64,
}

impl Owner {
    fn current(self, ctx: &Context, store: &DurableText, worker: &Session) -> bool {
        worker.epoch == self.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(),Status::Linked(account) if account==self.account)
            && !worker.contacts_incomplete.load(Ordering::Acquire)
            && store.reading_scope_nonce() == self.actor
            && shell::view_session_id(ctx) == self.window
            && shell::selection_generation(ctx) == self.selection
            && !ctx.input(|input| input.viewport().close_requested())
    }
}

struct Contact {
    peer: Scope,
    label: String,
    ending: String,
}

impl Contact {
    fn same(&self, other: &BlockContactTarget) -> bool {
        self.peer == other.peer && self.label == other.label && self.ending == other.ending
    }
}

enum Phase {
    Loading(Ticket<BlockContactTarget>),
    Choose(Contact),
    Confirm(Contact, ContactBlockAction),
    Recheck(Contact, ContactBlockAction, Ticket<BlockContactTarget>),
    Waiting(Contact, ContactBlockAction),
    Note(Option<Contact>, &'static str),
}

struct View {
    owner: Owner,
    choice: BlockContactChoice,
    phase: Phase,
    armed: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    pending: Option<(u64, Scope, ContactBlockAction)>,
    view: Option<View>,
}

enum Click {
    None,
    Close,
    Choose(ContactBlockAction),
    Confirm,
}

impl Panel {
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }
    pub(super) fn close(&mut self) {
        self.view = None;
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        store: &DurableText,
        worker: &Session,
        scope: Scope,
        choice: BlockContactChoice,
    ) {
        let owner = Owner {
            account: scope,
            epoch: worker.epoch,
            actor: store.reading_scope_nonce(),
            window: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
        };
        if self.pending() || self.is_open() || !owner.current(ctx, store, worker) {
            return;
        }
        let phase = match store.whatsapp_block_contact(scope, choice) {
            Ok(ticket) => Phase::Loading(ticket),
            Err(_) => Phase::Note(None, "Couldn’t verify this exact saved contact."),
        };
        self.view = Some(View {
            owner,
            choice,
            phase,
            armed: false,
        });
        ctx.request_repaint();
    }

    pub(super) fn poll(&mut self, ctx: &Context, worker: Option<&Session>) {
        let epoch = worker.map(|session| session.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.pending = None;
            self.close();
            return;
        }
        let Some(worker) = worker else {
            return;
        };
        if let Ok((sequence, peer, action, outcome)) = worker.contact_block_results.try_recv()
            && self.pending == Some((sequence, peer, action))
        {
            self.pending = None;
            if let Some(view) = &mut self.view
                && matches!(&view.phase,Phase::Waiting(contact,kind) if contact.peer==peer && *kind==action)
            {
                let old =
                    std::mem::replace(&mut view.phase, Phase::Note(None, "No request result."));
                if let Phase::Waiting(contact, _) = old {
                    view.phase = Phase::Note(
                        Some(contact),
                        match outcome {
                            ContactBlockOutcome::Acknowledged => {
                                "WhatsApp acknowledged the request. Wasabi doesn’t track the current block status."
                            }
                            ContactBlockOutcome::NotStarted => {
                                "No request was started. The saved identity or connection couldn’t be verified."
                            }
                            ContactBlockOutcome::Unknown => {
                                "There’s no confirmed result. Wasabi won’t repeat this request. Check the contact in WhatsApp on your phone."
                            }
                        },
                    );
                }
            }
            ctx.request_repaint();
        }
    }

    pub(super) fn show(&mut self, ctx: &Context, store: &DurableText, worker: Option<&Session>) {
        let (Some(mut view), Some(worker)) = (self.view.take(), worker) else {
            return;
        };
        if !view.owner.current(ctx, store, worker) || ctx.input(|i| i.key_pressed(Key::Escape)) {
            return;
        }
        if let Phase::Loading(ticket) = &view.phase
            && let Some(read) = ticket.poll()
        {
            view.phase = match read {
                Ok(target) => Phase::Choose(Contact {
                    peer: target.peer,
                    label: target.label,
                    ending: target.ending,
                }),
                Err(_) => Phase::Note(
                    None,
                    "This saved contact changed or is no longer available.",
                ),
            };
        }
        let modal = egui::Modal::new(Id::new(("whatsapp-contact-block", view.owner.window))).show(
            ctx,
            |ui| {
                ui.set_width(404.);
                ui.heading("WhatsApp contact privacy");
                let mut click = Click::None;
                match &view.phase {
                    Phase::Loading(_) => {
                        ui.spinner();
                        ctx.request_repaint_after(Duration::from_millis(45));
                    }
                    Phase::Choose(contact) => {
                        show_contact(ui, contact);
                        ui.weak("This action doesn’t check the current status. The read-only blocklist is separate.");
                        for (action, label) in [
                            (ContactBlockAction::Block, "Review Block…"),
                            (ContactBlockAction::Unblock, "Review Unblock…"),
                        ] {
                            if fresh_activation(ctx, &ui.button(label)) {
                                click = Click::Choose(action);
                            }
                        }
                    }
                    Phase::Confirm(contact, action) => {
                        show_contact(ui, contact);
                        ui.label(match action {
                            ContactBlockAction::Block => {
                                "This asks WhatsApp to block this contact for your account."
                            }
                            ContactBlockAction::Unblock => {
                                "This asks WhatsApp to unblock this contact for your account."
                            }
                        });
                        ui.weak(
                            "This doesn’t delete the saved chat, messages or drafts in Wasabi.",
                        );
                        let label = match action {
                            ContactBlockAction::Block => "Confirm Block on WhatsApp",
                            ContactBlockAction::Unblock => "Confirm Unblock on WhatsApp",
                        };
                        if fresh_activation(
                            ctx,
                            &ui.add_enabled(
                                view.armed && self.pending.is_none(),
                                egui::Button::new(label),
                            ),
                        ) {
                            click = Click::Confirm;
                        }
                    }
                    Phase::Recheck(contact, ..) => {
                        show_contact(ui, contact);
                        ui.spinner();
                        ctx.request_repaint_after(Duration::from_millis(45));
                    }
                    Phase::Waiting(contact, _) => {
                        show_contact(ui, contact);
                        ui.label("Waiting for WhatsApp’s request result.");
                    }
                    Phase::Note(contact, note) => {
                        if let Some(contact) = contact {
                            show_contact(ui, contact);
                        }
                        ui.label(*note);
                    }
                }
                if ui.button("Back").clicked() {
                    Click::Close
                } else {
                    click
                }
            },
        );
        if modal.should_close() || matches!(modal.inner, Click::Close) {
            return;
        }
        view.phase = match (modal.inner, view.phase) {
            (Click::Choose(action), Phase::Choose(contact)) => {
                view.armed = false;
                ctx.request_repaint();
                Phase::Confirm(contact, action)
            }
            (Click::Confirm, Phase::Confirm(contact, action)) => {
                match store.whatsapp_block_contact(view.owner.account, view.choice) {
                    Ok(ticket) => {
                        ctx.request_repaint_after(Duration::from_millis(45));
                        Phase::Recheck(contact, action, ticket)
                    }
                    Err(_) => Phase::Note(
                        Some(contact),
                        "The exact saved contact couldn’t be rechecked. No request was sent.",
                    ),
                }
            }
            (_, Phase::Recheck(contact, action, ticket)) => match ticket.poll() {
                None => Phase::Recheck(contact, action, ticket),
                Some(Ok(target))
                    if contact.same(&target)
                        && view.owner.current(ctx, store, worker)
                        && self.pending.is_none() =>
                {
                    if let Some(sequence) =
                        worker.change_contact_block(view.owner.account, target, action)
                    {
                        self.pending = Some((sequence, contact.peer, action));
                        Phase::Waiting(contact, action)
                    } else {
                        Phase::Note(
                            Some(contact),
                            "Couldn’t hand off this request. Wasabi won’t retry it.",
                        )
                    }
                }
                _ => Phase::Note(
                    Some(contact),
                    "This saved contact changed. No request was sent.",
                ),
            },
            (_, phase) => phase,
        };
        if !view.armed
            && matches!(&view.phase, Phase::Confirm(..))
            && ctx.input(|input| {
                input.raw.events.is_empty()
                    && !input.pointer.any_down()
                    && !input.key_down(Key::Enter)
                    && !input.key_down(Key::Space)
            })
        {
            view.armed = true;
            ctx.request_repaint();
        }
        self.view = Some(view);
    }
}

fn show_contact(ui: &mut egui::Ui, contact: &Contact) {
    ui.strong(&contact.label);
    ui.weak(format!("Saved number ending in {}", contact.ending));
}
