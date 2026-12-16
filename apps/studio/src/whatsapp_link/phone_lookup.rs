//! Deliberately find one international number and review the exact result
//! before opening a local chat. No contact export, import, or message send.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{LinkedChat, contacts::LookedUpDirect},
};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{PhoneOutcome, PhoneRoute, Scope, phone_digits},
};
use crate::{durable_text::DurableText, shell};

const POLL: Duration = Duration::from_millis(65);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    actor: u128,
    window: u64,
    selection: u64,
    epoch: u64,
    account: Scope,
}

impl Owner {
    fn live(self, ctx: &Context, durable: &DurableText, session: &Session) -> bool {
        durable.is_workspace()
            && self.actor == durable.reading_scope_nonce()
            && self.window == shell::view_session_id(ctx)
            && self.selection == shell::selection_generation(ctx)
            && self.epoch == session.epoch
            && session.live.load(Ordering::Acquire)
            && matches!(session.status(),Status::Linked(scope) if scope==self.account)
            && !ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
    }

    fn editor(self) -> Id {
        Id::new((
            "whatsapp-one-phone",
            self.window,
            self.selection,
            self.epoch,
        ))
    }
}

enum Phase {
    Input(String),
    Waiting(String),
    Matched(String, PhoneRoute),
    Opening(Ticket<LinkedChat>, Scope, Option<Scope>),
    Note(&'static str),
}

struct View {
    owner: Owner,
    phase: Phase,
    armed: bool,
}

#[derive(Clone, Copy, Default)]
enum Action {
    #[default]
    None,
    Find,
    Open,
    Another,
    Close,
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    view: Option<View>,
    pending: Option<(Owner, u64)>,
    editor: Option<(Context, Id)>,
}

impl Panel {
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    fn clear_editor(&mut self) {
        if let Some((ctx, id)) = self.editor.take() {
            egui::text_edit::TextEditState::default().store(&ctx, id);
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
    }

    pub(super) fn close(&mut self) {
        self.view = None;
        self.clear_editor();
    }

    fn input(&mut self, ctx: &Context, owner: Owner) -> Phase {
        self.clear_editor();
        self.editor = Some((ctx.clone(), owner.editor()));
        Phase::Input(String::new())
    }

    pub(super) fn open(&mut self, ctx: &Context, durable: &DurableText, worker: &Session) {
        let Status::Linked(account) = worker.status() else {
            return;
        };
        let owner = Owner {
            actor: durable.reading_scope_nonce(),
            window: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            epoch: worker.epoch,
            account,
        };
        if !owner.live(ctx, durable, worker) || self.pending.is_some() {
            return;
        }
        let phase = self.input(ctx, owner);
        self.view = Some(View {
            owner,
            phase,
            armed: false,
        });
        ctx.request_repaint();
    }

    pub(super) fn poll(&mut self, ctx: &Context, durable: &DurableText, session: Option<&Session>) {
        let epoch = session.map(|s| s.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.close();
            self.pending = None;
        }
        let Some(worker) = session else {
            return;
        };
        if self
            .view
            .as_ref()
            .is_some_and(|view| !view.owner.live(ctx, durable, worker))
        {
            self.close();
        }
        let Some((owner, expected)) = self.pending else {
            return;
        };
        let outcome = match worker.phone_results.try_recv() {
            Ok((sequence, scope, outcome)) if sequence == expected && scope == owner.account => {
                outcome
            }
            Err(std::sync::mpsc::TryRecvError::Empty) if worker.live.load(Ordering::Acquire) => {
                ctx.request_repaint_after(POLL);
                return;
            }
            _ => PhoneOutcome::Unavailable,
        };
        self.pending = None;
        if let Some(view) = self.view.as_mut().filter(|view| view.owner == owner) {
            let previous = std::mem::replace(
                &mut view.phase,
                Phase::Note("The lookup response could not be used."),
            );
            view.phase = match (previous, outcome) {
                (Phase::Waiting(number), PhoneOutcome::Verified(route)) => {
                    Phase::Matched(number, route)
                }
                (Phase::Waiting(_), PhoneOutcome::NoExact) => Phase::Note(
                    "WhatsApp did not return an exact registered account for this number.",
                ),
                (Phase::Waiting(_), PhoneOutcome::Unavailable) => {
                    Phase::Note("Couldn’t verify this number. Nothing was opened or sent.")
                }
                (phase, _) => phase,
            };
            view.armed = false;
        }
        ctx.request_repaint();
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        session: Option<&Session>,
    ) -> Option<LinkedChat> {
        let mut view = self.view.take()?;
        let owner = view.owner;
        let Some(worker) = session.filter(|worker| owner.live(ctx, durable, worker)) else {
            self.clear_editor();
            return None;
        };
        let dialog=egui::Modal::new(Id::new(("linked-phone-lookup",owner.window))).show(ctx,|ui|{
            ui.set_width(432.0);
            ui.heading("Find a WhatsApp number");
            let mut action=Action::None;
            match &mut view.phase{
                Phase::Input(number)=>{
                    ui.label("Enter one international number, starting with + and the country code. Use digits only after +.");
                    ui.add(egui::TextEdit::singleline(number).id(owner.editor()).char_limit(16)
                        .desired_width(408.0).hint_text("+ country code and number"));
                    ui.weak("Find sends this one number to WhatsApp to check for an exact account. It won’t send a message.");
                    let button=ui.add_enabled(view.armed&&phone_digits(number).is_some()&&self.pending.is_none(),
                        egui::Button::new("Find on WhatsApp"));
                    if fresh_activation(ctx,&button){action=Action::Find;}
                }
                Phase::Waiting(_)=>{
                    ui.spinner();
                    ui.label("Checking this one number…");
                    ctx.request_repaint_after(POLL);
                }
                Phase::Opening(..)=>{
                    ui.spinner();
                    ui.label("Opening the verified chat locally…");
                    ctx.request_repaint_after(POLL);
                }
                Phase::Matched(number,_)=>{
                    ui.label("WhatsApp returned a registered account for this exact number.");
                    ui.strong(number.as_str());
                    ui.weak("Open chat only opens the conversation and composer. Sending is a separate choice.");
                    let button=ui.add_enabled(view.armed,egui::Button::new("Open chat"));
                    if fresh_activation(ctx,&button){action=Action::Open;}
                    if ui.button("Enter another number").clicked(){action=Action::Another;}
                }
                Phase::Note(note)=>{
                    ui.label(*note);
                    if ui.button("Enter another number").clicked(){action=Action::Another;}
                }
            }
            if ui.button("Back to saved chats").clicked(){Action::Close}else{action}
        });
        if dialog.should_close() || matches!(dialog.inner, Action::Close) {
            self.clear_editor();
            ctx.request_repaint();
            return None;
        }
        if !matches!(dialog.inner, Action::None) {
            view.armed = false;
            ctx.request_repaint();
        }
        view.phase = match (dialog.inner, view.phase) {
            (Action::Find, Phase::Input(number)) => {
                self.clear_editor();
                if let Some(seq) = worker.lookup_phone(owner.account, number.clone()) {
                    self.pending = Some((owner, seq));
                    Phase::Waiting(number)
                } else {
                    Phase::Note("The lookup was not submitted.");
                }
            }
            (Action::Another, Phase::Matched(..) | Phase::Note(_)) => self.input(ctx, owner),
            (Action::Open, Phase::Matched(number, route)) => {
                if let Some(ending) = phone_digits(&number).and_then(|digits| {
                    <[u8; 4]>::try_from(&digits.as_bytes()[digits.len() - 4..]).ok()
                }) {
                    let (peer, alias) = (route.peer, route.proven_alias);
                    let verified = LookedUpDirect {
                        peer,
                        proven_alias: alias,
                        route: route.route,
                        ending,
                    };
                    match durable.open_looked_up_direct(owner.account, verified) {
                        Ok(ticket) => Phase::Opening(ticket, peer, alias),
                        Err(_) => Phase::Note("Couldn’t open the exact chat. Nothing was sent."),
                    }
                } else {
                    Phase::Note("The lookup could not be used. Nothing was sent.");
                }
            }
            (_, Phase::Opening(ticket, peer, alias)) => match ticket.poll() {
                None => Phase::Opening(ticket, peer, alias),
                Some(Ok(chat))
                    if chat.scope == owner.account
                        && chat.group.is_none()
                        && (chat.peer == peer || alias == Some(chat.peer))
                        && owner.live(ctx, durable, worker) =>
                {
                    return Some(chat);
                }
                _ => Phase::Note(
                    "The exact chat could not be opened. A saved match may already be archived or ambiguous. Nothing was sent.",
                ),
            },
            (_, phase) => phase,
        };
        if !view.armed
            && ctx.input(|i| {
                i.raw.events.is_empty()
                    && !i.pointer.any_down()
                    && !i.key_down(Key::Enter)
                    && !i.key_down(Key::Space)
            })
        {
            view.armed = true;
            ctx.request_repaint();
        }
        self.view = Some(view);
        None
    }
}
