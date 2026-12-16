//! Explicit regular poll review for one exact linked direct chat or group.
//! No fixture ballot, provisional outgoing row, count or receipt is made.
use std::{sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{SendTarget, group_details::ReviewedGroupDestination},
};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{
        MEMBER_REVIEW_NS, POLL_OPTION, POLL_OPTIONS, POLL_QUESTION, Poll, Scope, SendOutcome,
        boot_ns, member_review_live,
    },
};
use crate::{durable_text::DurableText, inbox, model::Model, shell, timeline};

struct Owner {
    account: Scope,
    peer: Scope,
    chat: u64,
    group: bool,
    epoch: u64,
    actor: u128,
    window: u64,
    selection: u64,
    title: String,
}
impl Owner {
    fn current(
        &self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
    ) -> bool {
        durable.is_workspace()
            && self.epoch == worker.epoch
            && self.actor == durable.reading_scope_nonce()
            && self.window == shell::view_session_id(ctx)
            && self.selection == shell::selection_generation(ctx)
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(),Status::Linked(account) if self.account==account)
            && model
                .active_chat()
                .is_some_and(|chat| chat.id == self.chat && chat.name == self.title)
            && durable.whatsapp_chat_route(self.chat).is_some_and(|route| {
                route.group == self.group
                    && route.peer == self.peer
                    && route.account == self.account
            })
            && inbox::ordinary_linked_route(ctx, durable, self.chat)
            && model.query.trim().is_empty()
            && !durable.archived_locally(self.chat)
            && !durable.history_pending(self.chat)
            && durable.context_chat(self.chat).is_none()
            && !timeline::find_open(ctx, self.chat)
            && !ctx.input(|input| input.viewport().close_requested())
    }
}

struct Draft {
    question: String,
    options: Vec<String>,
    multiple: bool,
}
impl Draft {
    fn new() -> Self {
        Self {
            question: String::new(),
            options: vec![String::new(), String::new()],
            multiple: false,
        }
    }
    fn poll(&self) -> Poll {
        Poll {
            question: self.question.trim().to_owned(),
            options: self.options.iter().map(|s| s.trim().to_owned()).collect(),
            selectable: if self.multiple {
                self.options.len() as u8
            } else {
                1
            },
        }
    }
    fn edit(poll: Poll) -> Self {
        Self {
            question: poll.question,
            options: poll.options,
            multiple: poll.selectable != 1,
        }
    }
}

enum Phase {
    Draft(Draft),
    Review(Poll, Option<u64>),
    DirectAuthority(Poll, Ticket<Vec<u8>>),
    GroupAuthority(Poll, u64, Ticket<ReviewedGroupDestination>),
    Waiting,
    Note(&'static str),
}
enum Click {
    None,
    Close,
    Review(Poll),
    Edit,
    Confirm,
}

struct View {
    owner: Owner,
    ctx: Context,
    editor: Id,
    armed: bool,
    phase: Phase,
}
impl Drop for View {
    fn drop(&mut self) {
        for id in std::iter::once(self.editor).chain((0..POLL_OPTIONS).map(|i| self.editor.with(i)))
        {
            self.ctx
                .data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id));
            self.ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
    }
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    pending: Option<(u64, Scope)>,
    view: Option<View>,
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
        model: &Model,
        durable: &DurableText,
        worker: Option<&Session>,
    ) {
        if self.pending() || self.is_open() {
            return;
        }
        let Some(worker) = worker else {
            return;
        };
        let Status::Linked(account) = worker.status() else {
            return;
        };
        let Some(chat) = model.active_chat() else {
            return;
        };
        let Some(route) = durable.whatsapp_chat_route(chat.id) else {
            return;
        };
        let owner = Owner {
            account,
            peer: route.peer,
            chat: chat.id,
            group: route.group,
            epoch: worker.epoch,
            actor: durable.reading_scope_nonce(),
            window: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            title: chat.name.clone(),
        };
        if !owner.current(ctx, model, durable, worker) {
            return;
        }
        self.view = Some(View {
            ctx: ctx.clone(),
            editor: Id::new((
                "linked-workspace-poll",
                owner.window,
                owner.chat,
                owner.epoch,
            )),
            owner,
            armed: false,
            phase: Phase::Draft(Draft::new()),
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
        if let Ok((sequence, peer, outcome)) = worker.poll_publish_results.try_recv()
            && self.pending == Some((sequence, peer))
        {
            self.pending = None;
            if let Some(view) = self.view.as_mut()
                && view.owner.peer == peer
                && matches!(view.phase, Phase::Waiting)
            {
                view.phase = Phase::Note(match outcome {
                    SendOutcome::NotStarted if view.owner.group => {
                        "Wasabi couldn’t verify posting to this group or start the poll send."
                    }
                    SendOutcome::NotStarted => "Wasabi didn’t start this poll send.",
                    SendOutcome::HandedToConnection => {
                        "Handed to the WhatsApp connection. Delivery isn’t confirmed."
                    }
                    SendOutcome::Unknown => {
                        "The result is unknown or this exact poll was already submitted. Wasabi won’t repeat it. Check the chat on your phone."
                    }
                });
            }
            ctx.request_repaint();
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: Option<&Session>,
    ) {
        let (Some(mut view), Some(worker)) = (self.view.take(), worker) else {
            return;
        };
        if !view.owner.current(ctx, model, durable, worker)
            || ctx.input(|input| input.key_pressed(Key::Escape))
        {
            return;
        }
        let group = view.owner.group;
        let modal=egui::Modal::new(Id::new(("linked-poll-publish",view.owner.window,view.owner.chat))).show(ctx,|ui|{
            ui.set_width(438.);
            ui.heading(if group { "Create a WhatsApp group poll" } else { "Create a WhatsApp poll" });
            ui.label(&view.owner.title);
            ui.weak(if group { format!("Saved group #{}",view.owner.chat) } else { format!("Saved direct chat #{}",view.owner.chat) });
            let mut click=Click::None;
            match &mut view.phase {
                Phase::Draft(draft)=>{
                    ui.add(egui::TextEdit::singleline(&mut draft.question).id(view.editor).desired_width(415.)
                        .hint_text("Question").char_limit(POLL_QUESTION));
                    egui::ScrollArea::vertical().max_height(250.).show(ui,|ui|{
                        for (i,label) in draft.options.iter_mut().enumerate(){
                            ui.add(egui::TextEdit::singleline(label).id(view.editor.with(i)).desired_width(408.)
                                .hint_text(format!("Option {}",i+1)).char_limit(POLL_OPTION));
                        }
                    });
                    ui.horizontal(|ui|{
                        let add=ui.add_enabled(draft.options.len()<POLL_OPTIONS,egui::Button::new("Add option"));
                        if fresh_activation(ctx,&add){draft.options.push(String::new());}
                        let remove=ui.add_enabled(draft.options.len()>2,egui::Button::new("Remove last option"));
                        if fresh_activation(ctx,&remove){let _=draft.options.pop();}
                    });
                    ui.checkbox(&mut draft.multiple,"Allow multiple answers");
                    let poll=draft.poll();
                    let review=ui.add_enabled(poll.valid(),egui::Button::new("Review poll"));
                    if fresh_activation(ctx,&review){click=Click::Review(poll);}
                }
                Phase::Review(poll,until)=>{
                    if let Some(remaining) = until.and_then(|deadline| deadline.checked_sub(boot_ns()?)) {
                        ctx.request_repaint_after(Duration::from_nanos(remaining));
                    }
                    egui::ScrollArea::vertical().max_height(260.).show(ui,|ui|{
                        ui.strong(&poll.question);
                        for (i,label) in poll.options.iter().enumerate(){ui.label(format!("{}. {label}",i+1));}
                        ui.weak(if poll.selectable==1{"One answer allowed"}else{"Multiple answers allowed"});
                    });
                    ui.weak(if group {
                        "This sends a new poll to this WhatsApp group, not a local poll. Wasabi checks current membership and posting settings after confirmation."
                    } else {
                        "This sends a new poll to this person on WhatsApp. It isn’t a local Workspace poll."
                    });
                    ui.horizontal(|ui|{
                        if fresh_activation(ctx,&ui.button("Edit poll")){click=Click::Edit;}
                        let confirm=ui.add_enabled(
                            view.armed && !self.pending() && until.is_none_or(member_review_live),
                            egui::Button::new(if group { "Confirm group poll send" } else { "Confirm send on WhatsApp" }),
                        );
                        if fresh_activation(ctx,&confirm){click=Click::Confirm;}
                    });
                }
                Phase::DirectAuthority(..) | Phase::GroupAuthority(..)=>{
                    ui.spinner();
                    ctx.request_repaint_after(Duration::from_millis(45));
                }
                Phase::Waiting=>{ui.label("Waiting for the send result.");}
                Phase::Note(note)=>{ui.label(*note);}
            }
            if ui.button(if group { "Back to chat" } else { "Back to text" }).clicked(){Click::Close}else{click}
        });
        if modal.should_close() || matches!(modal.inner, Click::Close) {
            return;
        }
        let phase = std::mem::replace(&mut view.phase, Phase::Note("No poll was submitted."));
        view.phase = match (modal.inner, phase) {
            (Click::Review(poll), Phase::Draft(_)) => {
                view.armed = false;
                ctx.request_repaint();
                let until = group
                    .then(|| boot_ns()?.checked_add(MEMBER_REVIEW_NS))
                    .flatten();
                if group && until.is_none() {
                    Phase::Note("Couldn’t start a group poll review. Nothing was sent.")
                } else {
                    Phase::Review(poll, until)
                }
            }
            (Click::Edit, Phase::Review(poll, _)) => {
                view.armed = false;
                Phase::Draft(Draft::edit(poll))
            }
            (_, Phase::Review(poll, Some(until))) if !member_review_live(until) => {
                view.armed = false;
                ctx.request_repaint();
                Phase::Draft(Draft::edit(poll))
            }
            (Click::Confirm, Phase::Review(poll, until)) => {
                let target = SendTarget {
                    peer: view.owner.peer,
                    group,
                    label: view.owner.title.clone(),
                };
                ctx.request_repaint_after(Duration::from_millis(45));
                if let Some(until) = until {
                    match durable.review_group_destination(
                        view.owner.chat,
                        view.owner.account,
                        target,
                    ) {
                        Ok(ticket) => Phase::GroupAuthority(poll, until, ticket),
                        Err(_) => {
                            Phase::Note("Couldn’t verify this exact saved group. Nothing was sent.")
                        }
                    }
                } else {
                    match durable.whatsapp_reviewed_direct_destination(
                        view.owner.chat,
                        view.owner.account,
                        target,
                    ) {
                        Ok(ticket) => Phase::DirectAuthority(poll, ticket),
                        Err(_) => Phase::Note(
                            "Couldn’t verify this exact saved direct chat. Nothing was sent.",
                        ),
                    }
                }
            }
            (_, Phase::DirectAuthority(poll, ticket)) => match ticket.poll() {
                None => Phase::DirectAuthority(poll, ticket),
                Some(Ok(route))
                    if view.owner.current(ctx, model, durable, worker) && !self.pending() =>
                {
                    let sequence =
                        worker.send_direct_poll(view.owner.account, view.owner.peer, route, poll);
                    self.submission(sequence, view.owner.peer)
                }
                _ => Phase::Note(
                    "The saved direct chat changed or is unavailable. Nothing was sent.",
                ),
            },
            (_, Phase::GroupAuthority(poll, until, ticket)) => {
                if !member_review_live(until) {
                    Phase::Note("The group poll review expired. Nothing was sent.")
                } else {
                    match ticket.poll() {
                        None => Phase::GroupAuthority(poll, until, ticket),
                        Some(Ok(route))
                            if view.owner.current(ctx, model, durable, worker)
                                && !self.pending() =>
                        {
                            let sequence = worker.send_group_poll(
                                view.owner.account,
                                view.owner.peer,
                                route,
                                until,
                                poll,
                            );
                            self.submission(sequence, view.owner.peer)
                        }
                        _ => Phase::Note(
                            "The saved group changed or is unavailable for this poll. Nothing was sent.",
                        ),
                    }
                }
            }
            (_, phase) => phase,
        };
        if !view.armed
            && matches!(&view.phase, Phase::Review(..))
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

    fn submission(&mut self, sequence: Option<u64>, peer: Scope) -> Phase {
        if let Some(sequence) = sequence {
            self.pending = Some((sequence, peer));
            Phase::Waiting
        } else {
            Phase::Note("Couldn’t hand off the poll. Wasabi won’t retry it.")
        }
    }
}
