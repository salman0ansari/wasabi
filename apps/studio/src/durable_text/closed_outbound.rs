//! Closed outbound diagnostic only. No ordinary Studio mode can mint the
//! private scratch permit; the real composer and outbox admission are unchanged.
use wasabi_backend::{
    ConversationId, Error as StoreError, MessageId,
    application::{Error, Ticket},
    closed_outbound::{
        ClosedOutboundApply, ClosedOutboundIntent, ClosedOutboundRoute, ClosedOutboundSlot,
        ClosedOutboundSnapshot,
    },
};

use super::{DurableText, closed_inbound::ClosedWorkspaceSlot};
use crate::shell::closed_inbound_check::ClosedInboundFixture;

#[derive(Clone, Copy)]
pub(crate) struct BoundClosedOutboundRoute {
    actor: u128,
    route: ClosedOutboundRoute,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct BoundClosedOutboundIntent {
    actor: u128,
    intent: ClosedOutboundIntent,
}

pub(crate) struct ClosedOutboundRouteTicket {
    actor: u128,
    chat: ConversationId,
    read: Ticket<ClosedOutboundRoute>,
}

impl ClosedOutboundRouteTicket {
    /// The headless driver may wait off render. An ordinary frame never does.
    pub(crate) fn wait(self) -> Result<BoundClosedOutboundRoute, Error> {
        let route = self.read.wait()?;
        if route.conversation() != self.chat {
            return Err(StoreError::Conflict.into());
        }
        Ok(BoundClosedOutboundRoute {
            actor: self.actor,
            route,
        })
    }
}

pub(crate) struct ClosedOutboundRowTicket {
    actor: u128,
    chat: ConversationId,
    slot: ClosedOutboundSlot,
    message: MessageId,
    read: Ticket<ClosedOutboundIntent>,
}

impl ClosedOutboundRowTicket {
    pub(crate) fn wait(self) -> Result<BoundClosedOutboundIntent, Error> {
        let intent = self.read.wait()?;
        if intent.conversation() != self.chat
            || intent.message() != self.message
            || intent.slot() != self.slot
        {
            return Err(StoreError::Conflict.into());
        }
        Ok(BoundClosedOutboundIntent {
            actor: self.actor,
            intent,
        })
    }
}

#[derive(Debug)]
pub(crate) enum ClosedOutboundNotice {
    Applied(ClosedOutboundApply),
    Checked(ClosedOutboundSnapshot),
    Failed(Error),
    Unknown,
}

enum Pending {
    Apply(BoundClosedOutboundIntent, Ticket<ClosedOutboundApply>),
    Check(BoundClosedOutboundIntent, Ticket<ClosedOutboundSnapshot>),
}

#[derive(Default)]
pub(super) struct ClosedOutbound {
    pending: Option<Pending>,
    completed: Option<ClosedOutboundNotice>,
    // Losing the actor acknowledgement is not the same as receiving a
    // trustworthy stored Uncertain outcome. A lost/invalid reply seals
    // all writes on this diagnostic actor, even after a successful Check.
    lost_reply: Option<BoundClosedOutboundIntent>,
}

impl ClosedOutbound {
    fn available(&self) -> Result<(), Error> {
        if self.pending.is_some() || self.completed.is_some() {
            return Err(Error::QueueFull);
        }
        Ok(())
    }

    fn note_lost_reply(&mut self, intent: BoundClosedOutboundIntent) {
        self.lost_reply = Some(intent);
        self.completed = Some(ClosedOutboundNotice::Unknown);
    }

    fn poll(&mut self) -> Option<ConversationId> {
        match self.pending.take()? {
            Pending::Apply(intent, ticket) => match ticket.poll() {
                None => {
                    self.pending = Some(Pending::Apply(intent, ticket));
                    None
                }
                Some(Ok(outcome)) if exact_outcome(&outcome, intent.intent.message()) => {
                    self.completed = Some(ClosedOutboundNotice::Applied(outcome));
                    Some(intent.intent.conversation())
                }
                // Do not classify an error after actor admission as known
                // no-effect; the fixture may already have acquired a lease.
                Some(_) => {
                    self.note_lost_reply(intent);
                    None
                }
            },
            Pending::Check(intent, ticket) => match ticket.poll() {
                None => {
                    self.pending = Some(Pending::Check(intent, ticket));
                    None
                }
                Some(Ok(snapshot)) if exact_message(snapshot.message, intent.intent.message()) => {
                    self.completed = Some(ClosedOutboundNotice::Checked(snapshot));
                    Some(intent.intent.conversation())
                }
                Some(Ok(_)) => {
                    self.completed =
                        Some(ClosedOutboundNotice::Failed(StoreError::Conflict.into()));
                    None
                }
                Some(Err(error)) => {
                    self.completed = Some(ClosedOutboundNotice::Failed(error));
                    None
                }
            },
        }
    }
}

fn exact_outcome(outcome: &ClosedOutboundApply, message: MessageId) -> bool {
    match outcome {
        ClosedOutboundApply::Blocked => true,
        ClosedOutboundApply::Applied(row) | ClosedOutboundApply::AlreadyRecorded(row) => {
            exact_message(row.message, message)
        }
    }
}

fn exact_message(actual: MessageId, expected: MessageId) -> bool {
    actual > 0 && actual == expected
}

impl DurableText {
    pub(crate) fn closed_outbound_route(
        &self,
        fixture: &ClosedInboundFixture,
        leaf: ClosedWorkspaceSlot,
        chat: ConversationId,
    ) -> Result<ClosedOutboundRouteTicket, Error> {
        self.verify_closed_inbound_fixture(fixture, leaf)?;
        Ok(ClosedOutboundRouteTicket {
            actor: self.reading_scope_nonce(),
            chat,
            read: self.app.closed_outbound_route(chat)?,
        })
    }

    pub(crate) fn closed_outbound_row(
        &self,
        fixture: &ClosedInboundFixture,
        leaf: ClosedWorkspaceSlot,
        route: BoundClosedOutboundRoute,
        slot: ClosedOutboundSlot,
        message: MessageId,
    ) -> Result<ClosedOutboundRowTicket, Error> {
        self.verify_closed_inbound_fixture(fixture, leaf)?;
        if route.actor != self.reading_scope_nonce() {
            return Err(StoreError::MissingReference.into());
        }
        Ok(ClosedOutboundRowTicket {
            actor: route.actor,
            chat: route.route.conversation(),
            slot,
            message,
            read: self.app.closed_outbound_row(route.route, slot, message)?,
        })
    }

    fn verify_closed_outbound_intent(
        &self,
        fixture: &ClosedInboundFixture,
        leaf: ClosedWorkspaceSlot,
        intent: BoundClosedOutboundIntent,
    ) -> Result<u64, Error> {
        self.verify_closed_inbound_fixture(fixture, leaf)?;
        let chat = u64::try_from(intent.intent.conversation())
            .map_err(|_| StoreError::MissingReference)?;
        if intent.actor != self.reading_scope_nonce() || chat == 0 {
            return Err(StoreError::MissingReference.into());
        }
        Ok(chat)
    }

    pub(crate) fn begin_closed_outbound(
        &mut self,
        fixture: &ClosedInboundFixture,
        leaf: ClosedWorkspaceSlot,
        intent: BoundClosedOutboundIntent,
        observe_reply: bool,
    ) -> Result<(), Error> {
        let chat = self.verify_closed_outbound_intent(fixture, leaf, intent)?;
        self.closed_outbound.available()?;
        if self.closed_outbound.lost_reply.is_some() {
            return Err(StoreError::Invalid("closed outbound reply unobserved").into());
        }
        // Do not consume or replace independent earlier/context/reveal
        // work. Only this chat is fenced; another active chat is allowed.
        if self.history_pending(chat)
            || self.context_chat(chat).is_some()
            || self
                .chats
                .get(&chat)
                .is_some_and(|view| view.reveal.is_some())
        {
            return Err(StoreError::Conflict.into());
        }
        let ticket = self.app.apply_closed_outbound(intent.intent)?;

        // An admitted command still runs after receiver drop. Never adopt
        // an older latest-page reply, and do not repaint settlement until
        // a matching typed reply (or later intentional Check) is read.
        if let Some(view) = self.chats.get_mut(&chat) {
            view.read = None;
            view.refresh = false;
        }
        if observe_reply {
            self.closed_outbound.pending = Some(Pending::Apply(intent, ticket));
        } else {
            drop(ticket);
            self.closed_outbound.note_lost_reply(intent);
        }
        Ok(())
    }

    pub(crate) fn check_closed_outbound(
        &mut self,
        fixture: &ClosedInboundFixture,
        leaf: ClosedWorkspaceSlot,
        intent: BoundClosedOutboundIntent,
    ) -> Result<(), Error> {
        self.verify_closed_outbound_intent(fixture, leaf, intent)?;
        self.closed_outbound.available()?;
        if self
            .closed_outbound
            .lost_reply
            .is_some_and(|lost| lost != intent)
        {
            return Err(StoreError::Conflict.into());
        }
        let status = self.app.closed_outbound_status(intent.intent)?;
        self.closed_outbound.pending = Some(Pending::Check(intent, status));
        Ok(())
    }

    pub(crate) fn take_closed_outbound_result(&mut self) -> Option<ClosedOutboundNotice> {
        self.closed_outbound.completed.take()
    }

    pub(super) fn poll_closed_outbound(&mut self) -> bool {
        if let Some(chat) = self.closed_outbound.poll()
            && let Ok(chat) = u64::try_from(chat)
            && !self.history_pending(chat)
            && self.context_chat(chat).is_none()
            && let Some(view) = self.chats.get_mut(&chat)
        {
            // Delivery-only changes affect latest timeline status, not
            // FTS hits, Inbox summary/order, unread/draft or reading IDs.
            // New latest read follows the exact typed reply on this FIFO.
            view.read = None;
            view.read_failed = false;
            view.refresh = true;
        }
        self.closed_outbound.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::{ClosedOutbound, ClosedOutboundNotice, exact_message, exact_outcome};
    use wasabi_backend::application::Error;
    use wasabi_backend::closed_outbound::{
        ClosedOutboundApply, ClosedOutboundSnapshot, ClosedOutboundState,
    };

    #[test]
    fn only_exact_positive_row_can_supply_an_observed_status() {
        let row = ClosedOutboundSnapshot {
            message: 23,
            state: ClosedOutboundState::Uncertain,
        };
        assert!(exact_outcome(&ClosedOutboundApply::Blocked, 23));
        assert!(exact_outcome(&ClosedOutboundApply::Applied(row), 23));
        assert!(!exact_outcome(
            &ClosedOutboundApply::AlreadyRecorded(row),
            24
        ));
        assert!(!exact_message(0, 0));
    }

    #[test]
    fn no_new_operation_while_a_notice_waits_for_the_driver() {
        let mut bridge = ClosedOutbound::default();
        assert!(bridge.available().is_ok());
        bridge.completed = Some(ClosedOutboundNotice::Unknown);
        assert!(matches!(bridge.available(), Err(Error::QueueFull)));
        assert!(matches!(
            bridge.completed.take(),
            Some(ClosedOutboundNotice::Unknown)
        ));
        assert!(bridge.available().is_ok());
    }
}
