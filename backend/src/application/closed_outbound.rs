//! Typed bounded FIFO for the explicit local fixture diagnostic only.

use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, MessageId, Store,
    closed_outbound::{
        ClosedOutboundApply, ClosedOutboundIntent, ClosedOutboundRoute, ClosedOutboundSlot,
        ClosedOutboundSnapshot, validate_chat, validate_message,
    },
};

pub(super) enum Request {
    Route(ConversationId, Reply<ClosedOutboundRoute>),
    Row(
        ClosedOutboundRoute,
        ClosedOutboundSlot,
        MessageId,
        Reply<ClosedOutboundIntent>,
    ),
    Apply(Box<ClosedOutboundIntent>, Reply<ClosedOutboundApply>),
    Status(Box<ClosedOutboundIntent>, Reply<ClosedOutboundSnapshot>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Route(chat, reply) => {
                let _ = reply.send(store.closed_outbound_route(chat));
            }
            Self::Row(route, slot, message, reply) => {
                let _ = reply.send(store.closed_outbound_row(route, slot, message));
            }
            Self::Apply(intent, reply) => {
                let _ = reply.send(store.apply_closed_outbound(*intent));
            }
            Self::Status(intent, reply) => {
                let _ = reply.send(store.closed_outbound_status(*intent));
            }
        }
    }
}

impl LocalApplication {
    pub fn closed_outbound_route(
        &self,
        chat: ConversationId,
    ) -> Result<Ticket<ClosedOutboundRoute>> {
        validate_chat(chat)?;
        self.submit(|reply| Command::ClosedOutbound(Request::Route(chat, reply)))
    }

    pub fn closed_outbound_row(
        &self,
        route: ClosedOutboundRoute,
        slot: ClosedOutboundSlot,
        message: MessageId,
    ) -> Result<Ticket<ClosedOutboundIntent>> {
        validate_message(message)?;
        self.submit(|reply| Command::ClosedOutbound(Request::Row(route, slot, message, reply)))
    }

    /// Dropping an admitted response does not cancel an application. Only
    /// a separately ordered status read can inspect its persisted result.
    pub fn apply_closed_outbound(
        &self,
        intent: ClosedOutboundIntent,
    ) -> Result<Ticket<ClosedOutboundApply>> {
        self.submit(|reply| Command::ClosedOutbound(Request::Apply(Box::new(intent), reply)))
    }

    pub fn closed_outbound_status(
        &self,
        intent: ClosedOutboundIntent,
    ) -> Result<Ticket<ClosedOutboundSnapshot>> {
        self.submit(|reply| Command::ClosedOutbound(Request::Status(Box::new(intent), reply)))
    }
}

#[cfg(test)]
mod tests;
