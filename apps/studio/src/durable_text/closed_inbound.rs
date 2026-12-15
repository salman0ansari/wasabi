//! Explicit hidden diagnostic only. The ordinary Workspace cannot create the
//! fixture permit and never asks this adapter to acquire a route or write.
use std::time::Instant;

use wasabi_backend::{
    ConversationId, Error as StoreError, InboundReceipt, MessageId,
    application::{Error, Ticket},
    closed_inbound::{ClosedFixtureStep, ClosedInboundReceipt, ClosedInboundRoute},
};

use super::{DurableText, OpenError};
use crate::{
    activity_time::SystemZone, model::Model, shell::closed_inbound_check::ClosedInboundFixture,
};

#[derive(Clone, Copy)]
pub(crate) enum ClosedWorkspaceSlot {
    Primary,
    Other,
}

/// A successful route read bound to the full live Studio actor nonce. The
/// Store separately verifies its own private profile and Direct identity.
/// No numeric chat ID can substitute for either of these checks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct BoundClosedInboundRoute {
    actor: u128,
    route: ClosedInboundRoute,
}

impl BoundClosedInboundRoute {
    pub(crate) fn conversation(self) -> ConversationId {
        self.route.conversation()
    }
}

pub(crate) struct ClosedRouteTicket {
    actor: u128,
    read: Ticket<ClosedInboundRoute>,
}

impl ClosedRouteTicket {
    /// Only the headless diagnostic calls this outside a Studio frame.
    pub(crate) fn wait(self) -> Result<BoundClosedInboundRoute, Error> {
        self.read.wait().map(|route| BoundClosedInboundRoute {
            actor: self.actor,
            route,
        })
    }
}

#[derive(Debug)]
pub(crate) enum ClosedInboundNotice {
    Applied(MessageId),
    Replayed(MessageId),
    Checked(ClosedInboundReceipt),
    Failed(Error),
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Intent {
    route: BoundClosedInboundRoute,
    step: ClosedFixtureStep,
}

enum Pending {
    Apply(Intent, Ticket<InboundReceipt>),
    Check(Ticket<ClosedInboundReceipt>),
}

#[derive(Default)]
pub(super) struct ClosedInbound {
    enabled: bool,
    pending: Option<Pending>,
    completed: Option<ClosedInboundNotice>,
    // An accepted write with no trustworthy acknowledgement permanently
    // stops new writes on this diagnostic actor. Only this exact frozen
    // request may be checked. Neither Missing nor Stored re-arms a write.
    uncertain: Option<Intent>,
}

impl ClosedInbound {
    pub(super) fn poll(&mut self) -> bool {
        match self.pending.take() {
            Some(Pending::Apply(intent, ticket)) => match ticket.poll() {
                None => self.pending = Some(Pending::Apply(intent, ticket)),
                Some(result) => self.complete_apply(intent, result),
            },
            Some(Pending::Check(ticket)) => match ticket.poll() {
                None => self.pending = Some(Pending::Check(ticket)),
                Some(Ok(ClosedInboundReceipt::Stored(id))) if id <= 0 => {
                    self.completed = Some(ClosedInboundNotice::Failed(
                        StoreError::InboundLedger.into(),
                    ));
                }
                Some(Ok(receipt)) => self.completed = Some(ClosedInboundNotice::Checked(receipt)),
                Some(Err(error)) => self.completed = Some(ClosedInboundNotice::Failed(error)),
            },
            None => {}
        }
        self.pending.is_some()
    }

    fn complete_apply(&mut self, intent: Intent, result: Result<InboundReceipt, Error>) {
        self.completed = Some(match result {
            Ok(InboundReceipt::Applied(id)) if id > 0 => ClosedInboundNotice::Applied(id),
            Ok(InboundReceipt::Replayed(id)) if id > 0 => ClosedInboundNotice::Replayed(id),
            Err(error) if definite_denial(&error) => ClosedInboundNotice::Failed(error),
            _ => {
                self.uncertain = Some(intent);
                ClosedInboundNotice::Unknown
            }
        });
    }

    fn available(&self) -> Result<(), Error> {
        if self.pending.is_some() || self.completed.is_some() {
            return Err(Error::QueueFull);
        }
        Ok(())
    }
}

fn definite_denial(error: &Error) -> bool {
    matches!(
        error,
        Error::Local(
            StoreError::MissingReference
                | StoreError::Conflict
                | StoreError::InboundLedger
                | StoreError::InboundGap { .. }
                | StoreError::Invalid(_)
        )
    )
}

impl DurableText {
    pub(crate) fn open_closed_inbound_workspace(
        fixture: &ClosedInboundFixture,
        slot: ClosedWorkspaceSlot,
    ) -> Result<(Self, Model), OpenError> {
        let path = fixture.path(slot);
        let (mut durable, model) = Self::open_workspace_with_zone(&path, SystemZone::fixed_utc)?;
        durable.closed_inbound.enabled = true;
        Ok((durable, model))
    }

    pub(super) fn verify_closed_inbound_fixture(
        &self,
        fixture: &ClosedInboundFixture,
        slot: ClosedWorkspaceSlot,
    ) -> Result<(), Error> {
        // The permit can be minted only by the hidden headless Suite and
        // derives one of two fixed private leaves. Do not inspect paths at
        // all on the ordinary frame's tick.
        if !self.closed_inbound.enabled
            || !self.is_workspace()
            || self.profile.verify(&fixture.path(slot)).is_err()
        {
            return Err(StoreError::MissingReference.into());
        }
        Ok(())
    }

    fn verify_closed_inbound_route(
        &self,
        fixture: &ClosedInboundFixture,
        slot: ClosedWorkspaceSlot,
        route: BoundClosedInboundRoute,
    ) -> Result<u64, Error> {
        self.verify_closed_inbound_fixture(fixture, slot)?;
        let chat = u64::try_from(route.conversation()).map_err(|_| StoreError::MissingReference)?;
        if route.actor != self.reading_scope_nonce() || chat == 0 {
            return Err(StoreError::MissingReference.into());
        }
        Ok(chat)
    }

    pub(crate) fn closed_inbound_route(
        &self,
        fixture: &ClosedInboundFixture,
        slot: ClosedWorkspaceSlot,
        chat: ConversationId,
    ) -> Result<ClosedRouteTicket, Error> {
        self.verify_closed_inbound_fixture(fixture, slot)?;
        Ok(ClosedRouteTicket {
            actor: self.reading_scope_nonce(),
            read: self.app.closed_inbound_route(chat)?,
        })
    }

    pub(crate) fn begin_closed_inbound(
        &mut self,
        fixture: &ClosedInboundFixture,
        slot: ClosedWorkspaceSlot,
        route: BoundClosedInboundRoute,
        step: ClosedFixtureStep,
    ) -> Result<(), Error> {
        let chat = self.verify_closed_inbound_route(fixture, slot, route)?;
        self.closed_inbound.available()?;
        // The Suite updates the ordinary latest view only. An independent
        // history request/context must neither adopt a pre-inbound latest
        // result nor be canceled to make the diagnostic look up to date.
        if !self.local_chat_is_loaded(chat)
            || self.history_pending(chat)
            || self.context_chat(chat).is_some()
        {
            return Err(StoreError::MissingReference.into());
        }
        if self.closed_inbound.uncertain.is_some() {
            return Err(StoreError::Invalid("closed inbound save is unverified").into());
        }

        let ticket = self.app.apply_closed_inbound(route.route, step)?;
        self.closed_inbound.pending = Some(Pending::Apply(Intent { route, step }, ticket));

        // Clear earlier read results before a subsequent frame may adopt
        // them, even if the mutation's acknowledgement is later lost. New
        // reads follow the accepted command on the same FIFO. No optimistic
        // row, unread increment, status, assumed success or scroll jump.
        if let Some(state) = self.chats.get_mut(&chat) {
            state.read = None;
            state.read_failed = false;
            state.refresh = true;
        }
        self.controls.invalidate_closed_inbound_summary(chat);
        self.search.invalidate_after_text_write(Instant::now());
        Ok(())
    }

    pub(crate) fn check_closed_inbound(
        &mut self,
        fixture: &ClosedInboundFixture,
        slot: ClosedWorkspaceSlot,
        route: BoundClosedInboundRoute,
        step: ClosedFixtureStep,
    ) -> Result<(), Error> {
        self.verify_closed_inbound_route(fixture, slot, route)?;
        self.closed_inbound.available()?;
        let intent = Intent { route, step };
        if self
            .closed_inbound
            .uncertain
            .is_some_and(|pending| pending != intent)
        {
            return Err(StoreError::Conflict.into());
        }
        let check = self.app.closed_inbound_receipt(route.route, step)?;
        self.closed_inbound.pending = Some(Pending::Check(check));
        Ok(())
    }

    pub(crate) fn closed_inbound_barrier(
        &self,
        fixture: &ClosedInboundFixture,
        slot: ClosedWorkspaceSlot,
        route: BoundClosedInboundRoute,
    ) -> Result<Ticket<i64>, Error> {
        self.verify_closed_inbound_route(fixture, slot, route)?;
        if self.closed_inbound.uncertain.is_some() {
            return Err(StoreError::Invalid("closed inbound needs an exact receipt").into());
        }
        self.app.closed_inbound_cursor(route.route)
    }

    pub(crate) fn take_closed_inbound_result(&mut self) -> Option<ClosedInboundNotice> {
        self.closed_inbound.completed.take()
    }
}

#[cfg(test)]
mod tests {
    use super::definite_denial;
    use wasabi_backend::{Error as StoreError, application::Error};

    #[test]
    fn rejected_inbound_scope_is_definite_but_storage_or_ack_errors_never_are() {
        for error in [
            StoreError::MissingReference,
            StoreError::Conflict,
            StoreError::InboundLedger,
            StoreError::InboundGap {
                expected: 1,
                found: 2,
            },
        ] {
            assert!(definite_denial(&error.into()));
        }
        assert!(!definite_denial(&Error::WorkerClosed));
        assert!(!definite_denial(
            &StoreError::Sql(rusqlite::Error::InvalidQuery).into()
        ));
    }
}
