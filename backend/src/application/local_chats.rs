//! Bounded, typed actor requests for explicitly created local chats.
use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, Error as StoreError, Store,
    local_chats::{CreateLocalChat, LocalChat, LocalChatCursor, LocalChats, validate_limit},
};

pub(super) enum Request {
    Create {
        key: [u8; 16],
        label: String,
        reply: Reply<LocalChat>,
    },
    ById(ConversationId, Reply<Option<LocalChat>>),
    Page(Option<LocalChatCursor>, usize, Reply<LocalChats>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Create { key, label, reply } => {
                let _ = reply.send(store.create_local_chat(CreateLocalChat {
                    request_key: key,
                    label: &label,
                }));
            }
            Self::ById(chat, reply) => {
                let _ = reply.send(store.local_chat(chat));
            }
            Self::Page(cursor, limit, reply) => {
                let _ = reply.send(store.local_chat_page(cursor, limit));
            }
        }
    }
}

impl LocalApplication {
    /// Only this explicit intent creates a chat. For an ambiguous result,
    /// retry the same key and original label, never allocate a new intent.
    pub fn create_local_chat(&self, request: CreateLocalChat<'_>) -> Result<Ticket<LocalChat>> {
        let label = request.validated_label()?;
        self.submit(|reply| {
            Command::LocalChats(Request::Create {
                key: request.request_key,
                label: label.into(),
                reply,
            })
        })
    }

    pub fn local_chat(&self, chat: ConversationId) -> Result<Ticket<Option<LocalChat>>> {
        if chat <= 0 {
            return Err(StoreError::Invalid("local chat identity").into());
        }
        self.submit(|reply| Command::LocalChats(Request::ById(chat, reply)))
    }

    pub fn local_chat_page(
        &self,
        cursor: Option<LocalChatCursor>,
        limit: usize,
    ) -> Result<Ticket<LocalChats>> {
        validate_limit(limit)?;
        self.submit(|reply| Command::LocalChats(Request::Page(cursor, limit, reply)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{CAPACITY, Error, channel, sync_channel};
    use std::time::Duration;

    #[test]
    fn pending_direct_chat_tickets_are_bounded_and_a_lost_ack_reopens_once() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("profile");
        let app = LocalApplication::start(path.clone()).unwrap();
        let intent = CreateLocalChat {
            request_key: [1; 16],
            label: "  Local fixture  ",
        };
        let (resume, pause) = channel();
        let (alive, ready) = sync_channel(1);
        app.commands
            .as_ref()
            .unwrap()
            .send(Command::Hold(pause, alive))
            .unwrap();
        ready.recv_timeout(Duration::from_secs(1)).unwrap();

        let accepted = app.create_local_chat(intent).unwrap();
        assert!(accepted.poll().is_none());
        drop(accepted);
        for _ in 1..CAPACITY {
            drop(app.local_chat_page(None, 2).unwrap());
        }
        assert!(matches!(
            app.create_local_chat(CreateLocalChat {
                request_key: [2; 16],
                label: "Never accepted",
            }),
            Err(Error::QueueFull)
        ));
        let too_long = "é".repeat(81);
        assert!(matches!(
            app.create_local_chat(CreateLocalChat {
                request_key: [2; 16],
                label: &too_long,
            }),
            Err(Error::Local(StoreError::Invalid("local chat label")))
        ));
        assert!(matches!(
            app.local_chat_page(None, 101),
            Err(Error::Local(StoreError::Invalid("local chat page limit")))
        ));
        assert!(matches!(
            app.local_chat(-1),
            Err(Error::Local(StoreError::Invalid("local chat identity")))
        ));
        resume.send(()).unwrap();
        app.close().unwrap();

        let reopened = LocalApplication::start(path).unwrap();
        let page = reopened.local_chat_page(None, 10).unwrap().wait().unwrap();
        assert_eq!(page.rows.len(), 1);
        let persisted = &page.rows[0];
        assert_eq!(persisted.label, "Local fixture");
        assert_eq!(
            reopened.local_chat(persisted.id).unwrap().wait().unwrap(),
            Some(persisted.clone())
        );
        assert_eq!(
            reopened
                .create_local_chat(CreateLocalChat {
                    request_key: [1; 16],
                    label: "Local fixture",
                })
                .unwrap()
                .wait()
                .unwrap(),
            *persisted
        );
        assert!(matches!(
            reopened
                .create_local_chat(CreateLocalChat {
                    request_key: [1; 16],
                    label: "Different intent",
                })
                .unwrap()
                .wait(),
            Err(Error::Local(StoreError::Conflict))
        ));
        assert_eq!(
            reopened.local_chat_page(None, 10).unwrap().wait().unwrap(),
            page
        );
        reopened.close().unwrap();
    }
}
