//! Bounded, fixed-size commands on the existing local actor. A
//! dropped reply does not undo accepted work or authorize automatic replay.

use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::message_reactions::{
    LocalReaction, ReactionOutcome, ReactionRevision, ReactionState, validate_target,
};
use crate::{ConversationId, MessageId, Store};

pub(super) enum Request {
    Read(ConversationId, MessageId, Reply<ReactionState>),
    Set(
        ReactionRevision,
        Option<LocalReaction>,
        Reply<ReactionOutcome>,
    ),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Read(chat, id, reply) => {
                let _ = reply.send(store.local_message_reaction(chat, id));
            }
            Self::Set(version, reaction, reply) => {
                let _ = reply.send(store.set_local_message_reaction(version, reaction));
            }
        }
    }
}

impl LocalApplication {
    pub fn local_message_reaction(
        &self,
        chat: ConversationId,
        id: MessageId,
    ) -> Result<Ticket<ReactionState>> {
        validate_target(chat, id)?;
        self.submit(|reply| Command::MessageReactions(Request::Read(chat, id, reply)))
    }

    pub fn set_local_message_reaction(
        &self,
        expected: ReactionRevision,
        reaction: Option<LocalReaction>,
    ) -> Result<Ticket<ReactionOutcome>> {
        expected.validate()?;
        self.submit(|reply| Command::MessageReactions(Request::Set(expected, reaction, reply)))
    }
}
