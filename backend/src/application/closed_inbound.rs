//! The bounded SQLite actor accepts only the two built-in fixture steps, not
//! raw inbound event payloads or arbitrary chat routing data.

use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, InboundReceipt, Store,
    closed_inbound::{ClosedFixtureStep, ClosedInboundReceipt, ClosedInboundRoute, validate_chat},
};

pub(super) enum Request {
    Route(ConversationId, Reply<ClosedInboundRoute>),
    Apply(ClosedInboundRoute, ClosedFixtureStep, Reply<InboundReceipt>),
    Receipt(
        ClosedInboundRoute,
        ClosedFixtureStep,
        Reply<ClosedInboundReceipt>,
    ),
    Cursor(ClosedInboundRoute, Reply<i64>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Route(chat, reply) => {
                let _ = reply.send(store.closed_inbound_route(chat));
            }
            Self::Apply(route, step, reply) => {
                let _ = reply.send(store.apply_closed_inbound(route, step));
            }
            Self::Receipt(route, step, reply) => {
                let _ = reply.send(store.closed_inbound_receipt(route, step));
            }
            Self::Cursor(route, reply) => {
                let _ = reply.send(store.closed_inbound_cursor(route));
            }
        }
    }
}

impl LocalApplication {
    pub fn closed_inbound_route(&self, chat: ConversationId) -> Result<Ticket<ClosedInboundRoute>> {
        validate_chat(chat)?;
        self.submit(|reply| Command::ClosedInbound(Request::Route(chat, reply)))
    }

    /// Dropping an accepted response does not cancel it; ask for the exact
    /// ordered receipt instead of automatically applying again.
    pub fn apply_closed_inbound(
        &self,
        route: ClosedInboundRoute,
        step: ClosedFixtureStep,
    ) -> Result<Ticket<InboundReceipt>> {
        self.submit(|reply| Command::ClosedInbound(Request::Apply(route, step, reply)))
    }

    pub fn closed_inbound_receipt(
        &self,
        route: ClosedInboundRoute,
        step: ClosedFixtureStep,
    ) -> Result<Ticket<ClosedInboundReceipt>> {
        self.submit(|reply| Command::ClosedInbound(Request::Receipt(route, step, reply)))
    }

    pub fn closed_inbound_cursor(&self, route: ClosedInboundRoute) -> Result<Ticket<i64>> {
        self.submit(|reply| Command::ClosedInbound(Request::Cursor(route, reply)))
    }
}

#[cfg(test)]
mod tests;
