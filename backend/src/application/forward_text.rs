//! Bounded local forward requests. Dropping a result ticket does not undo
//! an accepted command; cancellation before submit does not send a command.

use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::forward_text::{
    ForwardDestination, ForwardOutcome, ForwardReceipt, ForwardSource, ForwardText,
    validate_destination, validate_source,
};
use crate::{ConversationId, MessageId, Store};

pub(super) struct Owned {
    source: ForwardSource,
    destination: ForwardDestination,
    request_key: String,
    now_ms: i64,
}

impl Owned {
    fn from_checked(cmd: ForwardText<'_>) -> Result<Self> {
        // Validate borrowed caller data before allocating the key.
        cmd.validate()?;
        Ok(Self {
            source: cmd.source,
            destination: cmd.destination,
            request_key: cmd.request_key.into(),
            now_ms: cmd.now_ms,
        })
    }

    fn borrowed(&self) -> ForwardText<'_> {
        ForwardText {
            source: self.source,
            destination: self.destination,
            request_key: &self.request_key,
            now_ms: self.now_ms,
        }
    }
}

pub(super) enum Request {
    Source(ConversationId, MessageId, Reply<ForwardSource>),
    Destination(ConversationId, Reply<ForwardDestination>),
    Enqueue(Owned, Reply<ForwardOutcome>),
    Receipt(Owned, Reply<ForwardReceipt>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Source(chat, id, reply) => {
                let _ = reply.send(store.forward_source(chat, id));
            }
            Self::Destination(chat, reply) => {
                let _ = reply.send(store.forward_destination(chat));
            }
            Self::Enqueue(request, reply) => {
                let _ = reply.send(store.enqueue_forward_text(request.borrowed()));
            }
            Self::Receipt(request, reply) => {
                let _ = reply.send(store.forward_receipt(request.borrowed()));
            }
        }
    }
}

impl LocalApplication {
    pub fn forward_source(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<Ticket<ForwardSource>> {
        validate_source(chat, message)?;
        self.submit(|reply| Command::ForwardText(Request::Source(chat, message, reply)))
    }

    pub fn forward_destination(&self, chat: ConversationId) -> Result<Ticket<ForwardDestination>> {
        validate_destination(chat)?;
        self.submit(|reply| Command::ForwardText(Request::Destination(chat, reply)))
    }

    pub fn enqueue_forward_text(&self, cmd: ForwardText<'_>) -> Result<Ticket<ForwardOutcome>> {
        let owned = Owned::from_checked(cmd)?;
        self.submit(|reply| Command::ForwardText(Request::Enqueue(owned, reply)))
    }

    /// An ordered read on the same Store actor. Only an exact stored receipt
    /// establishes success after a lost acknowledgement.
    pub fn forward_receipt(&self, cmd: ForwardText<'_>) -> Result<Ticket<ForwardReceipt>> {
        let owned = Owned::from_checked(cmd)?;
        self.submit(|reply| Command::ForwardText(Request::Receipt(owned, reply)))
    }
}
