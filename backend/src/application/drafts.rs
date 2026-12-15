//! Bounded nonblocking draft requests. Dropping a ticket cannot cancel an
//! accepted transaction, and no retry happens automatically.
use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::drafts::{Draft, DraftError, DraftVersion, EnqueueDraft, validate_draft_text};
use crate::{ConversationId, Error as StoreError, MessageId, Store};

#[derive(Debug, PartialEq, Eq)]
pub enum DraftOutcome<T> {
    Applied(T),
    Refresh(Draft),
}

pub(super) struct OwnedSave {
    expected: DraftVersion,
    text: String,
    reply_to: Option<MessageId>,
}
pub(super) struct OwnedEnqueue {
    version: DraftVersion,
    request_key: String,
    now_ms: i64,
}
pub(super) enum Request {
    Read(ConversationId, Reply<Draft>),
    Save(OwnedSave, Reply<DraftOutcome<Draft>>),
    Consume(OwnedEnqueue, Reply<DraftOutcome<MessageId>>),
}

fn outcome<T>(result: std::result::Result<T, DraftError>) -> crate::Result<DraftOutcome<T>> {
    match result {
        Ok(value) => Ok(DraftOutcome::Applied(value)),
        Err(DraftError::Stale { current }) => Ok(DraftOutcome::Refresh(current)),
        Err(DraftError::Store(error)) => Err(error),
    }
}
impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Read(chat, reply) => {
                let _ = reply.send(store.draft(chat));
            }
            Self::Save(edit, reply) => {
                let _ = reply.send(outcome(store.save_draft(
                    edit.expected,
                    &edit.text,
                    edit.reply_to,
                )));
            }
            Self::Consume(send, reply) => {
                let _ = reply.send(outcome(store.enqueue_draft(EnqueueDraft {
                    version: send.version,
                    request_key: &send.request_key,
                    now_ms: send.now_ms,
                })));
            }
        }
    }
}
impl LocalApplication {
    pub fn draft(&self, conversation: ConversationId) -> Result<Ticket<Draft>> {
        if conversation <= 0 {
            return Err(StoreError::Invalid("conversation").into());
        }
        self.submit(|reply| Command::Drafts(Request::Read(conversation, reply)))
    }
    pub fn save_draft(
        &self,
        expected: DraftVersion,
        text: &str,
        reply_to: Option<MessageId>,
    ) -> Result<Ticket<DraftOutcome<Draft>>> {
        validate_draft_text(text, reply_to)?;
        let save = OwnedSave {
            expected,
            text: text.into(),
            reply_to,
        };
        self.submit(|reply| Command::Drafts(Request::Save(save, reply)))
    }
    pub fn enqueue_draft(
        &self,
        request: EnqueueDraft<'_>,
    ) -> Result<Ticket<DraftOutcome<MessageId>>> {
        request.validate()?;
        let send = OwnedEnqueue {
            version: request.version,
            request_key: request.request_key.into(),
            now_ms: request.now_ms,
        };
        self.submit(|reply| Command::Drafts(Request::Consume(send, reply)))
    }
}

#[cfg(test)]
#[path = "drafts_tests.rs"]
mod tests;
