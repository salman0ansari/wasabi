//! Does not open history. These typed tickets read/cas-write only local
//! metadata. An accepted write is durable even if its ticket is dropped.
use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, Error as StoreError, Store,
    reading_positions::{ReadingOutcome, ReadingPosition, ReadingRevision, SavedReadingPosition},
};

pub(super) enum Request {
    Read(ConversationId, Reply<SavedReadingPosition>),
    Save(ReadingRevision, ReadingPosition, Reply<ReadingOutcome>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Read(chat, reply) => {
                let _ = reply.send(store.reading_position(chat));
            }
            Self::Save(expected, position, reply) => {
                let _ = reply.send(store.save_reading_position(expected, position));
            }
        }
    }
}

impl LocalApplication {
    pub fn reading_position(&self, chat: ConversationId) -> Result<Ticket<SavedReadingPosition>> {
        if chat <= 0 {
            return Err(StoreError::Invalid("reading conversation").into());
        }
        self.submit(|reply| Command::ReadingPosition(Request::Read(chat, reply)))
    }

    pub fn save_reading_position(
        &self,
        expected: ReadingRevision,
        position: ReadingPosition,
    ) -> Result<Ticket<ReadingOutcome>> {
        if matches!(position, ReadingPosition::Anchor { message, .. } if message <= 0) {
            return Err(StoreError::Invalid("reading anchor").into());
        }
        self.submit(|reply| Command::ReadingPosition(Request::Save(expected, position, reply)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SendText,
        application::{CAPACITY, Error, channel, sync_channel},
        reading_positions::ReadingOffset,
    };
    use std::time::Duration;

    #[test]
    fn typed_actor_is_bounded_and_accepted_positions_survive_dropped_ack_and_close() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("profile");
        let app = LocalApplication::start(path.clone()).unwrap();
        app.track_conversation(1, "First").unwrap().wait().unwrap();
        app.track_conversation(2, "Second").unwrap().wait().unwrap();
        let row = app
            .stage_text(SendText {
                conversation: 1,
                request_key: "fixture-position",
                text: "Synthetic actor payload",
                reply_to: None,
                now_ms: 9,
            })
            .unwrap()
            .wait()
            .unwrap();
        let value = ReadingPosition::Anchor {
            message: row,
            offset: ReadingOffset::new(-31).unwrap(),
        };
        let initial = app.reading_position(1).unwrap().wait().unwrap();
        let other = app.reading_position(2).unwrap().wait().unwrap();
        assert!(matches!(
            app.save_reading_position(other.version, value)
                .unwrap()
                .wait(),
            Err(Error::Local(StoreError::MissingReference))
        ));
        assert!(matches!(
            app.reading_position(0),
            Err(Error::Local(StoreError::Invalid(_)))
        ));

        let (resume, pause) = channel();
        let (started, reached) = sync_channel(1);
        app.commands
            .as_ref()
            .unwrap()
            .send(Command::Hold(pause, started))
            .unwrap();
        reached.recv_timeout(Duration::from_secs(1)).unwrap();
        let accepted = app.save_reading_position(initial.version, value).unwrap();
        assert!(accepted.poll().is_none());
        drop(accepted);
        let stale = app
            .save_reading_position(initial.version, ReadingPosition::Latest)
            .unwrap();
        for _ in 2..CAPACITY {
            drop(app.reading_position(1).unwrap());
        }
        assert!(matches!(
            app.save_reading_position(initial.version, value),
            Err(Error::QueueFull)
        ));
        resume.send(()).unwrap();
        app.close().unwrap();

        let reopened = LocalApplication::start(path).unwrap();
        let current = reopened.reading_position(1).unwrap().wait().unwrap();
        assert_eq!(current.position, value);
        assert_eq!(current.version.revision(), 1);
        assert_eq!(reopened.reading_position(2).unwrap().wait().unwrap(), other);
        assert_eq!(stale.wait().unwrap(), ReadingOutcome::Refresh(current));
    }
}
