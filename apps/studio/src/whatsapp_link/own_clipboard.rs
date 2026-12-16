//! One local clipboard action for an exact original native direct text.
//! Painted text is never the clipboard source, and nothing crosses the
//! companion pipe. The existing Store-only own-text proof is reused.
use std::time::{Duration, Instant};

use eframe::egui::{Context, Event};
use wasabi_backend::{application::Ticket, whatsapp_text::own_forward::Review};

use super::{
    Session,
    star_action::Visit,
    wire::{Mutation, Scope},
};
use crate::{durable_text::DurableText, model::Model};

struct Read {
    visit: Visit,
    ticket: Ticket<Review>,
    last_visible_pass: u64,
    deadline: Instant,
}

impl Read {
    fn current(
        &self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: &Session,
    ) -> bool {
        self.visit.current(ctx, model, durable, session)
            && !durable.linked_date_open(self.visit.chat)
            && self.deadline > Instant::now()
            && self.last_visible_pass.checked_add(1) == Some(ctx.cumulative_pass_nr())
            && ctx.input(|input| {
                input.focused
                    && input.raw.events.iter().all(|event| {
                        matches!(
                            event,
                            Event::PointerMoved(_) | Event::Key { pressed: false, .. }
                        )
                    })
            })
    }
}

#[derive(Default)]
pub(super) struct Clipboard {
    read: Option<Read>,
}

impl Clipboard {
    pub(super) fn target(&self) -> Option<u64> {
        self.read.as_ref().map(|read| read.visit.message)
    }

    pub(super) fn close(&mut self) {
        self.read = None;
    }

    pub(super) fn prune(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
    ) {
        if self.read.as_ref().is_some_and(|read| {
            session.is_none_or(|session| !read.current(ctx, durable, model, session))
        }) {
            self.close();
        }
    }

    pub(super) fn cancel_changed(&mut self, account: Scope, events: &[Mutation]) {
        // Before the Store read returns its exact target key, conservatively
        // drop on any observed own lifecycle change on this same direct route.
        if self.read.as_ref().is_some_and(|read| {
            read.visit.account == account
                && events
                    .iter()
                    .any(|event| event.own && !event.group && event.peer == read.visit.peer)
        }) {
            self.close();
        }
    }

    pub(super) fn start(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: &Session,
        id: u64,
    ) {
        if self.read.is_some() || ctx.will_discard() {
            return;
        }
        let Some(visit) = Visit::capture_own(ctx, model, durable, session, id) else {
            return;
        };
        if visit.group()
            || visit.account == visit.peer
            || durable.linked_date_open(visit.chat)
            || !model.active_chat().is_some_and(|chat| {
                chat.messages
                    .iter()
                    .find(|row| row.id == id)
                    .is_some_and(|row| durable.linked_own_copy_candidate(visit.chat, row))
            })
        {
            return;
        }
        // This is a read-only actor ticket: no recipient lookup, outgoing
        // request, action reservation, or reply/forward payload.
        let Ok(ticket) = durable.review_own_forward(visit.chat, id, visit.account) else {
            return;
        };
        self.read = Some(Read {
            visit,
            ticket,
            last_visible_pass: ctx.cumulative_pass_nr(),
            deadline: Instant::now() + Duration::from_secs(2),
        });
        ctx.request_repaint();
    }

    pub(super) fn finish(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
        visible: u64,
    ) {
        let Some(mut read) = self.read.take() else {
            return;
        };
        let visit = read.visit;
        if visible != visit.message
            || ctx.will_discard()
            || !session.is_some_and(|session| read.current(ctx, durable, model, session))
        {
            return;
        }
        let Some(result) = read.ticket.poll() else {
            read.last_visible_pass = ctx.cumulative_pass_nr();
            self.read = Some(read);
            ctx.request_repaint_after(Duration::from_millis(35));
            return;
        };
        if let Ok(review) = result
            && u64::try_from(review.source.message()).ok() == Some(visit.message)
            && durable.whatsapp_compose_route(visit.chat) == Some(review.source.route())
            && model.active_chat().is_some_and(|chat| {
                chat.messages
                    .iter()
                    .find(|row| row.id == visit.message)
                    .is_some_and(|row| {
                        durable.linked_own_copy_candidate(visit.chat, row)
                            && row.text == review.body
                    })
            })
        {
            // The literal, freshly verified Store text. No formatting paint,
            // quote, metadata, keyboard fallback or later automatic replay.
            ctx.copy_text(review.body);
        }
    }
}
