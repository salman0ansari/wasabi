//! Bounded typed Workspace message-pin commands for the local Store actor.

use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, MessageId, Store,
    workspace_message_pins::{
        SetWorkspacePinOutcome, WorkspacePinReveal, WorkspacePinSnapshot, WorkspacePinVersion,
    },
};

pub(super) enum Request {
    Read(ConversationId, Reply<WorkspacePinSnapshot>),
    Set(
        WorkspacePinVersion,
        Option<MessageId>,
        Reply<SetWorkspacePinOutcome>,
    ),
    Reveal(WorkspacePinVersion, Reply<WorkspacePinReveal>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Read(chat, reply) => {
                let _ = reply.send(store.workspace_pin(chat));
            }
            Self::Set(expected, desired, reply) => {
                let _ = reply.send(store.set_workspace_pin(expected, desired));
            }
            Self::Reveal(expected, reply) => {
                let _ = reply.send(store.reveal_workspace_pin(expected));
            }
        }
    }
}

impl LocalApplication {
    pub fn workspace_pin(&self, chat: ConversationId) -> Result<Ticket<WorkspacePinSnapshot>> {
        if chat <= 0 {
            return Err(crate::Error::Invalid("workspace message-pin scope").into());
        }
        self.submit(|reply| Command::WorkspaceMessagePins(Request::Read(chat, reply)))
    }

    pub fn set_workspace_pin(
        &self,
        expected: WorkspacePinVersion,
        desired: Option<MessageId>,
    ) -> Result<Ticket<SetWorkspacePinOutcome>> {
        expected.validate_shape()?;
        if desired.is_some_and(|id| id <= 0) {
            return Err(crate::Error::Invalid("workspace message-pin target").into());
        }
        self.submit(|reply| Command::WorkspaceMessagePins(Request::Set(expected, desired, reply)))
    }

    pub fn reveal_workspace_pin(
        &self,
        expected: WorkspacePinVersion,
    ) -> Result<Ticket<WorkspacePinReveal>> {
        expected.validate_shape()?;
        self.submit(|reply| Command::WorkspaceMessagePins(Request::Reveal(expected, reply)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SendText, local_chats::CreateLocalChat, workspace_message_pins::PinTarget,
    };

    #[test]
    fn accepted_mutation_without_a_reply_is_read_back_and_revealed_after_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("pin-actor");
        let app = LocalApplication::start(path.clone()).unwrap();
        let chat = app
            .create_local_chat(CreateLocalChat {
                request_key: [3; 16],
                label: "Fixture actor",
            })
            .unwrap()
            .wait()
            .unwrap()
            .id;
        let message = app
            .stage_text(SendText {
                conversation: chat,
                request_key: "actor-pin",
                text: "Persisted synthetic message",
                reply_to: None,
                now_ms: 7,
            })
            .unwrap()
            .wait()
            .unwrap();
        let old = app.workspace_pin(chat).unwrap().wait().unwrap().state;
        drop(app.set_workspace_pin(old.version, Some(message)).unwrap());
        let state = app.workspace_pin(chat).unwrap().wait().unwrap().state;
        assert_eq!(state.target, PinTarget::Saved(message));
        assert_eq!(
            old.version.compare(state.version),
            Some(std::cmp::Ordering::Less)
        );
        app.close().unwrap();
        let reopened = LocalApplication::start(path).unwrap();
        assert_eq!(
            reopened.workspace_pin(chat).unwrap().wait().unwrap().state,
            state
        );
        let WorkspacePinReveal::Exact { state: exact, context } =
            reopened
                .reveal_workspace_pin(state.version)
                .unwrap()
                .wait()
                .unwrap()
        else {
            panic!("owner's saved pin did not reveal");
        };
        assert_eq!(exact, state);
        assert_eq!(context.anchor, message);
        assert_eq!(context.rows.len(), 1);
        reopened.close().unwrap();
    }
}
