use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, Store,
    inbox_state::{Change, ChatSummary, Cursor, Filter, Page, Preferences, UpdateError},
};

/// A competing edit returns the current revision rather than replaying a
/// mutation against state the caller has not yet seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreferenceResult {
    Applied(Preferences),
    Refresh(Preferences),
}

pub(super) enum Request {
    Read(ConversationId, Reply<Preferences>),
    Summary(ConversationId, Reply<ChatSummary>),
    Change(ConversationId, i64, Change, Reply<PreferenceResult>),
    Page(Filter, Option<Cursor>, usize, Reply<Page>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Read(chat, reply) => {
                let _ = reply.send(store.conversation_preferences(chat));
            }
            Self::Summary(chat, reply) => {
                let _ = reply.send(store.conversation_summary(chat));
            }
            Self::Change(chat, expected, change, reply) => {
                let result = match store.update_conversation(chat, expected, change) {
                    Ok(current) => Ok(PreferenceResult::Applied(current)),
                    Err(UpdateError::Stale { current }) => Ok(PreferenceResult::Refresh(current)),
                    Err(UpdateError::Store(error)) => Err(error),
                };
                let _ = reply.send(result);
            }
            Self::Page(filter, cursor, limit, reply) => {
                let _ = reply.send(store.list_conversations(filter, cursor, limit));
            }
        }
    }
}

impl LocalApplication {
    pub fn conversation_preferences(&self, chat: ConversationId) -> Result<Ticket<Preferences>> {
        self.submit(|reply| Command::Inbox(Request::Read(chat, reply)))
    }

    pub fn conversation_summary(&self, chat: ConversationId) -> Result<Ticket<ChatSummary>> {
        self.submit(|reply| Command::Inbox(Request::Summary(chat, reply)))
    }

    pub fn update_conversation(
        &self,
        chat: ConversationId,
        expected_revision: i64,
        change: Change,
    ) -> Result<Ticket<PreferenceResult>> {
        self.submit(|reply| Command::Inbox(Request::Change(chat, expected_revision, change, reply)))
    }

    pub fn inbox_page(
        &self,
        filter: Filter,
        cursor: Option<Cursor>,
        limit: usize,
    ) -> Result<Ticket<Page>> {
        self.submit(|reply| Command::Inbox(Request::Page(filter, cursor, limit, reply)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_returns_revision_conflicts_without_writing_stale_state() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("inbox");
        let app = LocalApplication::start(path.clone()).unwrap();
        app.track_conversation(1, "Example direct")
            .unwrap()
            .wait()
            .unwrap();
        app.track_conversation(2, "Example other")
            .unwrap()
            .wait()
            .unwrap();
        let original = app.conversation_preferences(1).unwrap().wait().unwrap();
        let pin = app
            .update_conversation(1, original.revision, Change::Pin(true))
            .unwrap();
        let stale = app
            .update_conversation(1, original.revision, Change::Mute(true))
            .unwrap();
        let inbox = app.inbox_page(Filter::Inbox, None, 20).unwrap();
        let PreferenceResult::Applied(saved) = pin.wait().unwrap() else {
            panic!("pin should commit")
        };
        assert_eq!(stale.wait().unwrap(), PreferenceResult::Refresh(saved));
        let rows = inbox.wait().unwrap().rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, 1);
        assert!(rows[0].preferences.pinned);
        assert!(!rows[0].preferences.muted);
        app.close().unwrap();

        let returned = LocalApplication::start(path).unwrap();
        assert_eq!(
            returned
                .conversation_preferences(1)
                .unwrap()
                .wait()
                .unwrap(),
            saved
        );
        let archived = returned
            .update_conversation(1, saved.revision, Change::Archive(true))
            .unwrap();
        let PreferenceResult::Applied(now) = archived.wait().unwrap() else {
            panic!("archive should commit")
        };
        assert!(now.archived);
        assert_eq!(
            returned
                .inbox_page(Filter::Archived, None, 20)
                .unwrap()
                .wait()
                .unwrap()
                .rows[0]
                .id,
            1
        );
        assert_eq!(
            returned
                .inbox_page(Filter::Inbox, None, 20)
                .unwrap()
                .wait()
                .unwrap()
                .rows[0]
                .id,
            2
        );
    }
}
