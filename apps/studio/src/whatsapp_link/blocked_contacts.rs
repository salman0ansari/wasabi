//! A private one-shot read for the live linked owner. No privacy command,
//! search index, persistence, navigation or identifier is exposed here.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{application::Ticket, whatsapp_text::contacts::MAX_BLOCKED_NAME_LOOKUPS};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{
        BlockedContactsOutcome, BlockedContactsQuery, BlockedContactsReply, BlockedContactsView,
        MAX_BLOCKED_CONTACTS, Scope, blocked_contacts_remaining,
    },
};
use crate::{durable_text::DurableText, shell};

const _: () = assert!(MAX_BLOCKED_CONTACTS == MAX_BLOCKED_NAME_LOOKUPS);
const POLL: Duration = Duration::from_millis(65);

#[derive(Clone, Copy)]
struct Owner {
    account: Scope,
    window: u64,
    actor: u128,
    epoch: u64,
    directory: u64,
}

impl Owner {
    fn current(
        self,
        ctx: &Context,
        store: &DurableText,
        session: &Session,
        directory: u64,
    ) -> bool {
        store.is_workspace()
            && store.reading_scope_nonce() == self.actor
            && session.epoch == self.epoch
            && shell::view_session_id(ctx) == self.window
            && directory == self.directory
            && session.live.load(Ordering::Acquire)
            && !session.contacts_incomplete.load(Ordering::Acquire)
            && matches!(session.status(), Status::Linked(account) if account == self.account)
            && !ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
    }
}

enum Stage {
    Review,
    Checking,
    Matching {
        ticket: Ticket<Vec<String>>,
        expected: usize,
        unnamed: bool,
        until_ns: u64,
    },
    Display {
        names: Vec<String>,
        unnamed: bool,
        until_ns: u64,
    },
    Unknown,
    TooLarge,
    Expired,
}

impl Stage {
    fn from_reply(store: &DurableText, reply: BlockedContactsReply) -> Self {
        let BlockedContactsView {
            peers,
            unnamed,
            until_ns,
        } = match reply.outcome {
            BlockedContactsOutcome::Observed(view) => view,
            BlockedContactsOutcome::Unavailable => return Self::Unknown,
            BlockedContactsOutcome::TooLarge => return Self::TooLarge,
        };
        if blocked_contacts_remaining(until_ns).is_none() {
            return Self::Expired;
        }
        let expected = peers.len();
        if expected == 0 {
            return Self::Display {
                names: Vec::new(),
                unnamed,
                until_ns,
            };
        }
        match store.whatsapp_blocked_contact_names(reply.query.scope, peers) {
            Ok(ticket) => Self::Matching {
                ticket,
                expected,
                unnamed,
                until_ns,
            },
            Err(_) => Self::Unknown,
        }
    }

    fn local_progress(&self) -> Option<Self> {
        match self {
            Self::Matching {
                ticket,
                expected,
                unnamed,
                until_ns,
            } => {
                if blocked_contacts_remaining(*until_ns).is_none() {
                    return Some(Self::Expired);
                }
                ticket.poll().map(|result| match result {
                    Ok(names) if names.len() <= *expected => Self::Display {
                        unnamed: *unnamed || names.len() != *expected,
                        names,
                        until_ns: *until_ns,
                    },
                    _ => Self::Unknown,
                })
            }
            Self::Display { until_ns, .. } if blocked_contacts_remaining(*until_ns).is_none() => {
                Some(Self::Expired)
            }
            _ => None,
        }
    }
}

struct View {
    owner: Owner,
    stage: Stage,
    armed: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    pending: Option<(u64, BlockedContactsQuery)>,
    view: Option<View>,
}

impl Panel {
    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn close(&mut self) {
        self.view = None;
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        store: &DurableText,
        session: &Session,
        directory: u64,
    ) {
        let Status::Linked(account) = session.status() else {
            return;
        };
        let owner = Owner {
            account,
            window: shell::view_session_id(ctx),
            actor: store.reading_scope_nonce(),
            epoch: session.epoch,
            directory,
        };
        if !self.pending() && owner.current(ctx, store, session, directory) {
            self.view = Some(View {
                owner,
                stage: Stage::Review,
                armed: false,
            });
            ctx.request_repaint();
        }
    }

    pub(super) fn poll(
        &mut self,
        ctx: &Context,
        store: &DurableText,
        session: Option<&Session>,
        directory: u64,
    ) {
        if self
            .pending
            .is_some_and(|(epoch, _)| session.is_none_or(|s| s.epoch != epoch))
        {
            self.pending = None;
        }
        if self.view.as_ref().is_some_and(|view| {
            session.is_none_or(|s| !view.owner.current(ctx, store, s, directory))
        }) {
            self.close();
            ctx.request_repaint();
        }
        let Some(session) = session else {
            return;
        };
        if let Some((epoch, query)) = self.pending {
            use std::sync::mpsc::TryRecvError;
            let reply = match session.blocked_contacts_results.try_recv() {
                Ok(reply) if reply.query == query => Some(reply),
                Err(TryRecvError::Empty) if session.live.load(Ordering::Acquire) => {
                    ctx.request_repaint_after(POLL);
                    return;
                }
                _ => None,
            };
            self.pending = None;
            if let Some(view) = &mut self.view
                && view.owner.epoch == epoch
                && view.owner.account == query.scope
                && matches!(view.stage, Stage::Checking)
            {
                view.stage = reply.map_or(Stage::Unknown, |reply| Stage::from_reply(store, reply));
                view.armed = false;
            }
            ctx.request_repaint();
        }
        if let Some(view) = &mut self.view {
            if let Some(next) = view.stage.local_progress() {
                view.stage = next;
                view.armed = false;
                ctx.request_repaint();
            } else if matches!(view.stage, Stage::Matching { .. }) {
                ctx.request_repaint_after(POLL);
            }
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        store: &DurableText,
        session: Option<&Session>,
        directory: u64,
    ) {
        let Some(mut view) = self.view.take() else {
            return;
        };
        let Some(session) = session.filter(|s| view.owner.current(ctx, store, s, directory)) else {
            return;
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
        let dialog = egui::Modal::new(Id::new(("own-blocked-contacts", view.owner.window))).show(
            ctx,
            |ui| {
                ui.set_width(420.0);
                ui.heading("Blocked contacts");
                match &view.stage {
                    Stage::Review => {
                        ui.label("Check the connected WhatsApp account’s blocklist. Only saved names from this workspace can appear here.");
                        ui.weak("This is a private read. It won’t block or unblock anyone or save the result.");
                    }
                    Stage::Checking | Stage::Matching { .. } => {
                        ui.spinner();
                        ui.label("Checking blocked contacts…");
                    }
                    Stage::Display { names, unnamed, until_ns } => {
                        if let Some(left) = blocked_contacts_remaining(*until_ns) {
                            ui.weak("From the last check on WhatsApp. Not a live list.");
                            if names.is_empty() && !*unnamed {
                                ui.label("WhatsApp returned no blocked contacts.");
                            }
                            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                                for name in names {
                                    ui.add(egui::Label::new(name.as_str()).selectable(false));
                                }
                            });
                            if *unnamed {
                                ui.weak("Some entries couldn’t be matched to saved names and aren’t shown.");
                            }
                            ctx.request_repaint_after(left);
                        } else {
                            ui.label("This check expired. Check again for a fresh list.");
                            ctx.request_repaint();
                        }
                    }
                    Stage::Unknown => { ui.label("Couldn’t verify the blocked contacts. No list is shown."); }
                    Stage::TooLarge => { ui.label("This list is too large to show here. Check Blocked contacts in WhatsApp on your phone."); }
                    Stage::Expired => { ui.label("This check expired. Check again for a fresh list."); }
                }
                ui.horizontal(|ui| {
                    let close = ui.button("Back to connection").clicked();
                    let ready = view.armed
                        && !self.pending()
                        && !matches!(view.stage, Stage::Checking | Stage::Matching { .. } | Stage::TooLarge);
                    let check = ui.add_enabled(ready, egui::Button::new("Check on WhatsApp"));
                    (close, fresh_activation(ctx, &check))
                }).inner
            },
        );
        if dialog.should_close() || dialog.inner.0 {
            ctx.request_repaint();
            return;
        }
        if dialog.inner.1 && view.owner.current(ctx, store, session, directory) {
            view.stage = if let Some(query) = session.read_blocked_contacts(view.owner.account) {
                self.pending = Some((session.epoch, query));
                Stage::Checking
            } else {
                Stage::Unknown
            };
            view.armed = false;
            ctx.request_repaint();
        }
        self.view = Some(view);
    }
}
