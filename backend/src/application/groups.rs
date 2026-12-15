//! Nonblocking tickets for local group fixtures. Only the Store enforces
//! fixture membership and roles; caller-supplied slots are not authentication.

use super::{Command, Error, LocalApplication, Reply, Ticket};
use crate::{
    ConversationId, Store,
    groups::{
        FixtureActorId, FixtureGroup, FixtureGroupChange, FixtureGroupError, FixtureGroupRevision,
        FixtureGroupUpdate,
    },
};
use std::{cell::Cell, fmt};

const MAX_LABEL_COPY_BYTES: usize = 160;
type FixtureResult<T> = std::result::Result<T, FixtureGroupError>;
type Result<T> = std::result::Result<T, FixtureGroupApplicationError>;

#[derive(Debug)]
pub enum FixtureGroupApplicationError {
    ResponseConsumed,
    Worker(Error),
    Fixture(FixtureGroupError),
}
impl fmt::Display for FixtureGroupApplicationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ResponseConsumed => {
                f.write_str("The fixture group response was already consumed")
            }
            Self::Worker(e) => fmt::Display::fmt(e, f),
            Self::Fixture(e) => fmt::Display::fmt(e, f),
        }
    }
}
impl std::error::Error for FixtureGroupApplicationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ResponseConsumed => None,
            Self::Worker(e) => Some(e),
            Self::Fixture(e) => Some(e),
        }
    }
}

/// A ready result is consumed once. Dropping an accepted request's ticket
/// does not cancel it. Check the durable roster if the reply was lost.
pub struct FixtureGroupTicket<T> {
    ticket: Ticket<FixtureResult<T>>,
    consumed: Cell<bool>,
}
impl<T> FixtureGroupTicket<T> {
    /// Return immediately with None when still pending or already consumed.
    pub fn poll(&self) -> Option<Result<T>> {
        if self.consumed.get() {
            return None;
        }
        let response = self.ticket.poll()?;
        self.consumed.set(true);
        Some(flatten(response))
    }
    /// Blocking convenience for CLI and tests, not a render frame.
    pub fn wait(self) -> Result<T> {
        if self.consumed.get() {
            return Err(FixtureGroupApplicationError::ResponseConsumed);
        }
        flatten(self.ticket.wait())
    }
}
fn flatten<T>(response: super::Result<FixtureResult<T>>) -> Result<T> {
    response
        .map_err(FixtureGroupApplicationError::Worker)?
        .map_err(FixtureGroupApplicationError::Fixture)
}

pub(super) enum Request {
    Create(
        ConversationId,
        String,
        FixtureActorId,
        Reply<FixtureResult<FixtureGroupRevision>>,
    ),
    Allocate(
        String,
        FixtureActorId,
        Reply<FixtureResult<FixtureGroupRevision>>,
    ),
    View(
        ConversationId,
        FixtureActorId,
        Reply<FixtureResult<FixtureGroup>>,
    ),
    Change(
        FixtureActorId,
        FixtureGroupRevision,
        FixtureGroupChange,
        Reply<FixtureResult<FixtureGroupUpdate>>,
    ),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Create(chat, label, owner, reply) => {
                let _ = reply.send(Ok(store.create_fixture_group(chat, &label, owner)));
            }
            Self::Allocate(label, owner, reply) => {
                let _ = reply.send(Ok(store.create_allocated_fixture_group(&label, owner)));
            }
            Self::View(chat, viewer, reply) => {
                let _ = reply.send(Ok(store.fixture_group(chat, viewer)));
            }
            Self::Change(actor, revision, change, reply) => {
                let _ = reply.send(Ok(store.change_fixture_group(actor, revision, change)));
            }
        }
    }
}

impl LocalApplication {
    pub fn create_fixture_group(
        &self,
        conversation: ConversationId,
        label: &str,
        owner: FixtureActorId,
    ) -> Result<FixtureGroupTicket<FixtureGroupRevision>> {
        if label.len() > MAX_LABEL_COPY_BYTES {
            return Err(FixtureGroupApplicationError::Fixture(
                FixtureGroupError::InvalidLabel,
            ));
        }
        self.submit_group(|reply| Request::Create(conversation, label.into(), owner, reply))
    }
    pub fn create_allocated_fixture_group(
        &self,
        label: &str,
        owner: FixtureActorId,
    ) -> Result<FixtureGroupTicket<FixtureGroupRevision>> {
        if label.len() > MAX_LABEL_COPY_BYTES {
            return Err(FixtureGroupApplicationError::Fixture(
                FixtureGroupError::InvalidLabel,
            ));
        }
        self.submit_group(|reply| Request::Allocate(label.into(), owner, reply))
    }

    /// An explicit authorized re-read to refresh after StaleRevision; no
    /// stale change is replayed, and an old token grants no read permission.
    pub fn fixture_group(
        &self,
        conversation: ConversationId,
        viewer: FixtureActorId,
    ) -> Result<FixtureGroupTicket<FixtureGroup>> {
        self.submit_group(|reply| Request::View(conversation, viewer, reply))
    }
    pub fn change_fixture_group(
        &self,
        actor: FixtureActorId,
        expected: FixtureGroupRevision,
        change: FixtureGroupChange,
    ) -> Result<FixtureGroupTicket<FixtureGroupUpdate>> {
        self.submit_group(|reply| Request::Change(actor, expected, change, reply))
    }
    fn submit_group<T>(
        &self,
        make: impl FnOnce(Reply<FixtureResult<T>>) -> Request,
    ) -> Result<FixtureGroupTicket<T>> {
        self.submit(|reply| Command::Groups(make(reply)))
            .map(|ticket| FixtureGroupTicket {
                ticket,
                consumed: Cell::new(false),
            })
            .map_err(FixtureGroupApplicationError::Worker)
    }
}

#[cfg(test)]
mod tests;
