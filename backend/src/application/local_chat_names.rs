//! Typed local rename ticket; only initial Add has request-key replay.
use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::local_chat_names::{
    LocalChatName, LocalChatNameVersion, LocalChatRenameOutcome, RenameLocalChat,
    validate_name_scope,
};
use crate::{ConversationId, Store};

pub(super) enum Request {
    Read(ConversationId, Reply<Option<LocalChatName>>),
    Rename(LocalChatNameVersion, String, Reply<LocalChatRenameOutcome>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Read(id, reply) => {
                let _ = reply.send(store.local_chat_name(id));
            }
            Self::Rename(expected, label, reply) => {
                let _ = reply.send(store.rename_local_chat(RenameLocalChat {
                    expected,
                    label: &label,
                }));
            }
        }
    }
}

impl LocalApplication {
    pub fn local_chat_name(&self, chat: ConversationId) -> Result<Ticket<Option<LocalChatName>>> {
        validate_name_scope(chat)?;
        self.submit(|reply| Command::LocalChatNames(Request::Read(chat, reply)))
    }

    pub fn rename_local_chat(
        &self,
        request: RenameLocalChat<'_>,
    ) -> Result<Ticket<LocalChatRenameOutcome>> {
        // Check before allocating an owned label or entering the queue.
        let label = request.validated_label()?.to_owned();
        self.submit(|reply| {
            Command::LocalChatNames(Request::Rename(request.expected, label, reply))
        })
    }
}
