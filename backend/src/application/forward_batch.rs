use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, Store,
    forward_text::{
        ForwardSource,
        batch::{
            ForwardBatch, ForwardBatchOutcome, ForwardBatchReceipt, PreparedForwardBatch, Targets,
        },
    },
};

pub(super) enum Request {
    Prepare(ForwardSource, Targets, Reply<PreparedForwardBatch>),
    Enqueue(Box<ForwardBatch>, Reply<ForwardBatchOutcome>),
    Receipt(Box<ForwardBatch>, Reply<ForwardBatchReceipt>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Prepare(source, targets, reply) => {
                let _ = reply.send(store.prepare_forward_batch(source, targets.as_slice()));
            }
            Self::Enqueue(cmd, reply) => {
                let _ = reply.send(store.enqueue_forward_batch(*cmd));
            }
            Self::Receipt(cmd, reply) => {
                let _ = reply.send(store.forward_batch_receipt(*cmd));
            }
        }
    }
}

impl LocalApplication {
    pub fn prepare_forward_batch(
        &self,
        source: ForwardSource,
        targets: &[ConversationId],
    ) -> Result<Ticket<PreparedForwardBatch>> {
        // Fixed-size admission before any copy or queue interaction.
        let targets = Targets::checked(source, targets)?;
        self.submit(|reply| Command::ForwardBatch(Request::Prepare(source, targets, reply)))
    }

    pub fn enqueue_forward_batch(&self, cmd: ForwardBatch) -> Result<Ticket<ForwardBatchOutcome>> {
        cmd.validate()?;
        self.submit(|reply| Command::ForwardBatch(Request::Enqueue(Box::new(cmd), reply)))
    }

    pub fn forward_batch_receipt(&self, cmd: ForwardBatch) -> Result<Ticket<ForwardBatchReceipt>> {
        cmd.validate()?;
        self.submit(|reply| Command::ForwardBatch(Request::Receipt(Box::new(cmd), reply)))
    }
}
