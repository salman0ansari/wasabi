//! Typed metadata commands go through the existing bounded store worker.
use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, MessageId, Store,
    message_stars::{
        StarCursor, StarOutcome, StarPage, StarRevision, StarScope, StarState, validate_page,
        validate_target,
    },
};

pub(super) enum Request {
    Read(ConversationId, MessageId, Reply<StarState>),
    Set(StarRevision, bool, Reply<StarOutcome>),
    Page(StarScope, Option<StarCursor>, usize, Reply<StarPage>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Read(chat, message, reply) => {
                let _ = reply.send(store.message_star(chat, message));
            }
            Self::Set(expected, desired, reply) => {
                let _ = reply.send(store.set_message_star(expected, desired));
            }
            Self::Page(scope, after, limit, reply) => {
                let _ = reply.send(store.starred_messages(scope, after, limit));
            }
        }
    }
}

impl LocalApplication {
    pub fn message_star(
        &self,
        conversation: ConversationId,
        message: MessageId,
    ) -> Result<Ticket<StarState>> {
        validate_target(conversation, message)?;
        self.submit(|reply| Command::MessageStars(Request::Read(conversation, message, reply)))
    }

    /// Accepted intent keeps running if the ticket is dropped. If an
    /// acknowledgement is lost, read the authoritative state, not a toggle.
    pub fn set_message_star(
        &self,
        expected: StarRevision,
        desired: bool,
    ) -> Result<Ticket<StarOutcome>> {
        self.submit(|reply| Command::MessageStars(Request::Set(expected, desired, reply)))
    }

    pub fn starred_messages(
        &self,
        scope: StarScope,
        after: Option<StarCursor>,
        limit: usize,
    ) -> Result<Ticket<StarPage>> {
        validate_page(scope, after, limit)?;
        self.submit(|reply| Command::MessageStars(Request::Page(scope, after, limit, reply)))
    }
}

#[cfg(test)]
#[path = "message_stars_tests.rs"]
mod tests;
