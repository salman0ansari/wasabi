//! Future bounded Store-actor API. A dropped edit response never triggers a
//! replay. Ask for a fresh authorized snapshot and review it explicitly.

use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::queued_text_edit::{
    EditQueuedText, EditQueuedTextOutcome, EditableQueuedText, QueuedTextVersion, validate_scope,
};
use crate::{ConversationId, MessageId, Store};

pub(super) struct Owned {
    expected: QueuedTextVersion,
    text: String,
    now_ms: i64,
}

impl Owned {
    fn borrowed(&self) -> EditQueuedText<'_> {
        EditQueuedText {
            expected: self.expected,
            text: &self.text,
            now_ms: self.now_ms,
        }
    }
}

pub(super) enum Request {
    Read(ConversationId, MessageId, Reply<Option<EditableQueuedText>>),
    Edit(Owned, Reply<EditQueuedTextOutcome>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Read(chat, id, reply) => {
                let _ = reply.send(store.editable_queued_text(chat, id));
            }
            Self::Edit(command, reply) => {
                let _ = reply.send(store.edit_queued_text(command.borrowed()));
            }
        }
    }
}

impl LocalApplication {
    pub fn editable_queued_text(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<Ticket<Option<EditableQueuedText>>> {
        validate_scope(chat, message)?;
        self.submit(|reply| Command::QueuedTextEdit(Request::Read(chat, message, reply)))
    }

    pub fn edit_queued_text(
        &self,
        command: EditQueuedText<'_>,
    ) -> Result<Ticket<EditQueuedTextOutcome>> {
        command.validate()?;
        let owned = Owned {
            expected: command.expected,
            text: command.text.into(),
            now_ms: command.now_ms,
        };
        self.submit(|reply| Command::QueuedTextEdit(Request::Edit(owned, reply)))
    }
}
