//! Fixed-size commands on the existing bounded local Store actor.
//! Dropping the ticket only drops the response. Resolve uncertainty with an
//! ordered read, never a background replay or an implicit retry.

use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::queued_text_cancel::{
    CancelQueuedText, CancelQueuedTextOutcome, CancelQueuedTextReadback, CancelQueuedTextVersion,
    CancelableQueuedText, validate_scope,
};
use crate::{ConversationId, MessageId, Store};

pub(super) enum Request {
    Prepare(
        ConversationId,
        MessageId,
        Reply<Option<CancelableQueuedText>>,
    ),
    Commit(CancelQueuedText, Reply<CancelQueuedTextOutcome>),
    Readback(CancelQueuedTextVersion, Reply<CancelQueuedTextReadback>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Prepare(chat, message, reply) => {
                let _ = reply.send(store.prepare_queued_text_cancel(chat, message));
            }
            Self::Commit(cmd, reply) => {
                let _ = reply.send(store.cancel_queued_text(cmd));
            }
            Self::Readback(version, reply) => {
                let _ = reply.send(store.read_queued_text_cancel(version));
            }
        }
    }
}

impl LocalApplication {
    pub fn prepare_queued_text_cancel(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<Ticket<Option<CancelableQueuedText>>> {
        validate_scope(chat, message)?;
        self.submit(|reply| Command::QueuedTextCancel(Request::Prepare(chat, message, reply)))
    }

    pub fn cancel_queued_text(
        &self,
        cmd: CancelQueuedText,
    ) -> Result<Ticket<CancelQueuedTextOutcome>> {
        cmd.validate()?;
        self.submit(|reply| Command::QueuedTextCancel(Request::Commit(cmd, reply)))
    }

    pub fn read_queued_text_cancel(
        &self,
        version: CancelQueuedTextVersion,
    ) -> Result<Ticket<CancelQueuedTextReadback>> {
        version.validate()?;
        self.submit(|reply| Command::QueuedTextCancel(Request::Readback(version, reply)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{channel, sync_channel};

    use super::*;
    use crate::SendText;
    use crate::application::{CAPACITY, Error};

    #[test]
    fn rejected_submission_has_no_cancel_to_replay_when_capacity_returns() {
        let root = tempfile::tempdir().unwrap();
        let app = LocalApplication::start(root.path().join("actor")).unwrap();
        app.track_conversation(1, "Actor queue fixture")
            .unwrap()
            .wait()
            .unwrap();
        let id = app
            .stage_text(SendText {
                conversation: 1,
                request_key: "queue-full",
                text: "leave queued",
                reply_to: None,
                now_ms: 7,
            })
            .unwrap()
            .wait()
            .unwrap();
        let approved = app
            .prepare_queued_text_cancel(1, id)
            .unwrap()
            .wait()
            .unwrap()
            .unwrap()
            .version;

        let (release, pause) = channel();
        let (ready, entered) = sync_channel(1);
        app.commands
            .as_ref()
            .unwrap()
            .send(Command::Hold(pause, ready))
            .unwrap();
        entered.recv().unwrap();
        let reads: Vec<_> = (0..CAPACITY)
            .map(|_| app.page(1, None, 1).unwrap())
            .collect();
        assert!(matches!(
            app.cancel_queued_text(CancelQueuedText {
                expected: approved,
                now_ms: 8
            }),
            Err(Error::QueueFull)
        ));
        release.send(()).unwrap();
        for read in reads {
            read.wait().unwrap();
        }
        assert_eq!(
            app.read_queued_text_cancel(approved)
                .unwrap()
                .wait()
                .unwrap(),
            CancelQueuedTextReadback::StillEligible
        );
        app.close().unwrap();
    }
}
