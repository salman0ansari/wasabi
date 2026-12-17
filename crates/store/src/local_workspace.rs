//! Admit only an already opened concrete store into the same-writer local
//! workspace. Does not choose a path, open a database or start an account.

use wasabi_application::{
    local_workspace::LocalWorkspaceWriter,
    outbox::{self, OutboxStore},
    session::LinkOwner,
};

use crate::CipherStore;

impl LocalWorkspaceWriter for CipherStore {
    fn exact_owner(&self) -> LinkOwner {
        LinkOwner {
            account: self.account,
            generation: self.generation,
        }
    }

    fn recover_before_admit(&mut self) -> outbox::Result<()> {
        OutboxStore::recover_interrupted(self).map(|_| ())
    }
}
