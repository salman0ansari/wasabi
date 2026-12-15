//! Scoped search tickets are small, typed requests to the existing worker.
use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, SearchVisibility, Store, VisibleSearchCursor, VisibleSearchPage,
    VisibleSearchText,
};

pub(super) struct Request {
    query: String,
    conversation: Option<ConversationId>,
    visibility: SearchVisibility,
    before: Option<VisibleSearchCursor>,
    limit: usize,
    reply: Reply<VisibleSearchPage>,
}

impl Request {
    pub(super) fn run(self, store: &Store) {
        let _ = self
            .reply
            .send(store.search_visible_messages(VisibleSearchText {
                query: &self.query,
                conversation: self.conversation,
                visibility: self.visibility,
                before: self.before,
                limit: self.limit,
            }));
    }
}

impl LocalApplication {
    /// Exactly one read in the requested archive partition. Validate the
    /// bounded borrowed query before making the at-most-512-byte copy.
    pub fn search_visible_messages(
        &self,
        request: VisibleSearchText<'_>,
    ) -> Result<Ticket<VisibleSearchPage>> {
        request.validate()?;
        self.submit(|reply| {
            Command::VisibleSearch(Request {
                query: request.query.into(),
                conversation: request.conversation,
                visibility: request.visibility,
                before: request.before,
                limit: request.limit,
                reply,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Error as StoreError, SearchText, SendText,
        application::{CAPACITY, Error, channel, sync_channel},
        inbox_state::Change,
    };
    use std::time::Duration;

    #[test]
    fn visible_search_ticket_is_bounded_ordered_and_preserves_unscoped_search() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("archive-worker");
        let app = LocalApplication::start(path.clone()).unwrap();
        app.track_conversation(1, "Read fixture")
            .unwrap()
            .wait()
            .unwrap();
        let id = app
            .stage_text(SendText {
                conversation: 1,
                request_key: "visible-actor",
                text: "Benchmark beacon",
                reply_to: None,
                now_ms: 1,
            })
            .unwrap()
            .wait()
            .unwrap();

        let (resume, pause) = channel();
        let (alive, ready) = sync_channel(1);
        app.commands
            .as_ref()
            .unwrap()
            .send(Command::Hold(pause, alive))
            .unwrap();
        ready.recv_timeout(Duration::from_secs(1)).unwrap();

        let query = VisibleSearchText {
            query: "beacon",
            conversation: None,
            visibility: SearchVisibility::Inbox,
            before: None,
            limit: 1,
        };
        let observed_before = app.search_visible_messages(query).unwrap();
        assert!(observed_before.poll().is_none());
        let archive = app
            .update_conversation(1, 0, Change::Archive(true))
            .unwrap();
        let observed_after = app.search_visible_messages(query).unwrap();
        let archived = app
            .search_visible_messages(VisibleSearchText {
                visibility: SearchVisibility::Archived,
                ..query
            })
            .unwrap();
        for _ in 4..CAPACITY {
            drop(app.search_visible_messages(query).unwrap());
        }
        assert!(matches!(
            app.search_visible_messages(query),
            Err(Error::QueueFull)
        ));
        let oversized = "A".repeat(513);
        assert!(matches!(
            app.search_visible_messages(VisibleSearchText {
                query: &oversized,
                ..query
            }),
            Err(Error::Local(StoreError::Invalid("search query")))
        ));

        resume.send(()).unwrap();
        assert_eq!(observed_before.wait().unwrap().rows[0].id, id);
        archive.wait().unwrap();
        assert!(observed_after.wait().unwrap().rows.is_empty());
        assert_eq!(archived.wait().unwrap().rows[0].id, id);
        assert_eq!(
            app.search_messages(SearchText {
                query: "beacon",
                conversation: None,
                before: None,
                limit: 1,
            })
            .unwrap()
            .wait()
            .unwrap()
            .rows[0]
                .id,
            id
        );
        app.close().unwrap();
        let reopened = LocalApplication::start(path).unwrap();
        assert!(
            reopened
                .search_visible_messages(query)
                .unwrap()
                .wait()
                .unwrap()
                .rows
                .is_empty()
        );
        assert_eq!(
            reopened
                .search_visible_messages(VisibleSearchText {
                    visibility: SearchVisibility::Archived,
                    ..query
                })
                .unwrap()
                .wait()
                .unwrap()
                .rows[0]
                .id,
            id
        );
    }
}
