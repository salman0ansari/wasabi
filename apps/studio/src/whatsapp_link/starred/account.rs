//! Account-wide linked stars, separate from the local Starred rail.
//! The only jump is inside a covered read-only context.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Align, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::stars::account::{Choice, Cursor, Page, View as MessageView},
};

use crate::{durable_text::DurableText, shell};

use super::super::{Session, Status, star_action::fresh_activation, wire::Scope};

#[derive(Clone, Copy)]
struct Owner {
    window: u64,
    actor: u128,
    selection: u64,
    epoch: u64,
    account: Scope,
}

impl Owner {
    fn current(self, ctx: &Context, durable: &DurableText, worker: &Session) -> bool {
        self.window == shell::view_session_id(ctx)
            && self.actor == durable.reading_scope_nonce()
            && self.selection == shell::selection_generation(ctx)
            && self.epoch == worker.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(), Status::Linked(scope) if scope == self.account)
            && durable.is_workspace()
            && !ctx
                .input(|input| input.viewport().close_requested() || input.key_pressed(Key::Escape))
    }
}

enum Screen {
    Dirty,
    Loading(Ticket<Page>),
    List(Page),
    Opening(Ticket<MessageView>),
    Message { view: MessageView, jump: bool },
    Unavailable,
    Incomplete,
}

struct View {
    owner: Owner,
    before: Option<Cursor>,
    screen: Screen,
    armed: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    view: Option<View>,
}

#[derive(Clone, Copy, Default)]
enum Action {
    #[default]
    None,
    First,
    Back,
    Next(Cursor),
    Open(Choice),
}

const REDRAW: Duration = Duration::from_millis(45);

impl Panel {
    pub(super) fn open(&mut self, ctx: &Context, durable: &DurableText, worker: &Session) {
        let Status::Linked(account) = worker.status() else {
            return;
        };
        let owner = Owner {
            window: shell::view_session_id(ctx),
            actor: durable.reading_scope_nonce(),
            selection: shell::selection_generation(ctx),
            epoch: worker.epoch,
            account,
        };
        if self.view.is_none() && owner.current(ctx, durable, worker) {
            self.view = Some(View {
                owner,
                before: None,
                screen: Screen::Dirty,
                armed: false,
            });
            ctx.request_repaint();
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub(super) fn close(&mut self) {
        self.view = None;
    }

    pub(super) fn invalidate(&mut self) {
        if let Some(view) = &mut self.view
            && !matches!(view.screen, Screen::Incomplete)
        {
            view.screen = Screen::Dirty;
            view.before = None;
            view.armed = false;
        }
    }

    pub(super) fn suppress(&mut self) {
        if let Some(view) = &mut self.view {
            view.screen = Screen::Incomplete;
            view.armed = false;
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        session: Option<&Session>,
        gap: bool,
    ) {
        let Some(mut view) = self.view.take() else {
            return;
        };
        let Some(worker) = session.filter(|worker| view.owner.current(ctx, durable, worker)) else {
            ctx.request_repaint();
            return;
        };
        let owner = view.owner;
        let load = |before| match durable.whatsapp_account_stars(owner.account, before) {
            Ok(ticket) => Screen::Loading(ticket),
            Err(_) => Screen::Unavailable,
        };
        if gap
            || worker.stars_incomplete.load(Ordering::Acquire)
            || worker.private_removals_incomplete.load(Ordering::Acquire)
        {
            view.screen = Screen::Incomplete;
        } else {
            view.screen = match view.screen {
                Screen::Dirty => load(view.before),
                Screen::Loading(ticket) => match ticket.poll() {
                    None => Screen::Loading(ticket),
                    Some(Ok(page)) if page.incomplete => Screen::Incomplete,
                    Some(Ok(page)) => {
                        view.armed = false;
                        Screen::List(page)
                    }
                    Some(Err(_)) => Screen::Unavailable,
                },
                Screen::Opening(ticket) => match ticket.poll() {
                    None => Screen::Opening(ticket),
                    Some(Ok(context)) => {
                        view.armed = false;
                        Screen::Message {
                            view: context,
                            jump: true,
                        }
                    }
                    Some(Err(_)) => Screen::Unavailable,
                },
                otherwise => otherwise,
            };
        }
        let modal = egui::Modal::new(Id::new(("whatsapp-account-stars", owner.window, owner.epoch))).show(ctx, |ui| {
            ui.set_width(465.0);
            ui.heading("Starred on WhatsApp");
            ui.weak("Saved marks observed for the connected account. This view does not fetch history or mark messages as read.");
            let mut action = Action::None;
            match &mut view.screen {
                Screen::Dirty | Screen::Loading(_) | Screen::Opening(_) => {
                    ui.spinner();
                    ctx.request_repaint_after(REDRAW);
                }
                Screen::Incomplete => {
                    ui.label("Some star or message removal updates were missed. Wasabi is hiding these saved marks.");
                }
                Screen::Unavailable => {
                    ui.label("The saved message or its star is no longer available.");
                    if fresh_activation(ctx, &ui.add_enabled(view.armed,egui::Button::new("Back to saved stars"))) {
                        action = Action::Back;
                    }
                }
                Screen::List(page) => {
                    if page.rows.is_empty() {
                        ui.label("No saved WhatsApp messages match the marks on this page.");
                    }
                    egui::ScrollArea::vertical().id_salt("account-stars-list").max_height(340.).show(ui, |ui| {
                        for entry in &page.rows {
                            ui.push_id((entry.chat.chat, entry.message), |ui| {
                                ui.add(egui::Label::new(entry.chat.title.as_str()).selectable(false));
                                if entry.chat.archived {
                                    ui.weak("Archived chat");
                                }
                                let label = format!("View saved message #{}", entry.message);
                                if fresh_activation(ctx, &ui.add_enabled(view.armed,egui::Button::new(label))) {
                                    action = Action::Open(entry.choice);
                                }
                                if !entry.preview.is_empty() {
                                    ui.add(egui::Label::new(entry.preview.as_str()).selectable(false));
                                }
                                ui.separator();
                            });
                        }
                    });
                    if let Some(next) = page.next
                        && fresh_activation(ctx, &ui.add_enabled(view.armed,egui::Button::new("More saved marks")))
                    {
                        action = Action::Next(next);
                    }
                    if view.before.is_some() && fresh_activation(ctx,&ui.add_enabled(view.armed,egui::Button::new("Back to newest marks"))) {
                        action = Action::First;
                    }
                }
                Screen::Message { view: context, jump } => {
                    ui.add(egui::Label::new(context.chat.title.as_str()).selectable(false));
                    ui.weak(match (context.chat.group, context.chat.archived) {
                        (true, true) => "Archived group · Saved context",
                        (true, false) => "Saved group context",
                        (false, true) => "Archived chat · Saved context",
                        (false, false) => "Saved chat context",
                    });
                    egui::ScrollArea::vertical().id_salt(("account-stars-context", context.chat.chat, context.anchor))
                        .max_height(350.).show(ui, |ui| {
                        for line in &context.lines {
                            if line.message == context.anchor {
                                let response = ui.strong(format!("Starred message #{}", context.anchor));
                                if *jump {
                                    response.scroll_to_me(Some(Align::Center));
                                }
                            }
                            ui.add(egui::Label::new(line.text.as_str()).selectable(false));
                            ui.separator();
                        }
                    });
                    *jump = false;
                    if fresh_activation(ctx,&ui.add_enabled(view.armed,egui::Button::new("Back to saved stars"))) {
                        action = Action::Back;
                    }
                }
            }
            (action, ui.button("Close").clicked())
        });
        if modal.should_close() || modal.inner.1 || !owner.current(ctx, durable, worker) {
            ctx.request_repaint();
            return;
        }
        if !matches!(modal.inner.0, Action::None) {
            view.armed = false;
            ctx.request_repaint();
        }
        view.screen = match modal.inner.0 {
            Action::None => view.screen,
            Action::First => {
                view.before = None;
                load(None)
            }
            Action::Back => load(view.before),
            Action::Next(cursor) => {
                view.before = Some(cursor);
                load(view.before)
            }
            Action::Open(choice) => match durable.view_whatsapp_account_star(owner.account, choice)
            {
                Ok(ticket) => Screen::Opening(ticket),
                Err(_) => Screen::Unavailable,
            },
        };
        if !view.armed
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
