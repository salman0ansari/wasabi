//! Internal admission for one explicitly selected existing Workspace.
//! This module does not obtain a key or attach to the native app.

use std::path::PathBuf;
use wasabi_application::{
    local_workspace::{LocalWorkspace, OpenError},
    session::LinkOwner,
};
use wasabi_platform::vault::{
    ExistingEncryptedVault, KeyObservation, KeyRead, SelectedVault, StoreRefused, VaultAccess,
    VaultUnavailable,
};
use wasabi_store::CipherStore;

struct ControlledSelection {
    file: PathBuf,
    vault: SelectedVault,
}

impl ControlledSelection {
    fn owner(&self) -> LinkOwner {
        LinkOwner {
            account: self.vault.account,
            generation: self.vault.generation,
        }
    }
}

struct ExistingOnly<'a>(&'a ControlledSelection);

impl ExistingEncryptedVault for ExistingOnly<'_> {
    type ReadAuthority = CipherStore;

    fn open_owned(
        &mut self,
        selected: SelectedVault,
        application_database_key: &[u8; 32],
    ) -> Result<Self::ReadAuthority, StoreRefused> {
        if selected != self.0.vault {
            return Err(StoreRefused);
        }
        CipherStore::open_exact(&self.0.file, application_database_key, self.0.owner())
            .map_err(|_| StoreRefused)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultOpenError {
    Transferred,
    Key(VaultUnavailable),
    Admission(OpenError),
}

/// Bound to an existing file and owner already selected by a trusted local
/// controller. It must not accept a file path from a UI or key backend.
/// The file path and raw key never travel in a view or error.
pub struct SelectedWorkspaceOpen {
    selection: Option<ControlledSelection>,
    key_access: VaultAccess,
}

impl SelectedWorkspaceOpen {
    pub fn from_owned_selection(file: PathBuf, vault: SelectedVault) -> Self {
        Self {
            selection: Some(ControlledSelection { file, vault }),
            key_access: VaultAccess::default(),
        }
    }

    /// Only for a fresh explicit unlock action. This creates a typed read
    /// request; it does not read a key, open a file or unlock any view.
    pub fn begin_explicit(&mut self) -> Result<KeyRead, VaultOpenError> {
        let selected = self.selection.as_ref().ok_or(VaultOpenError::Transferred)?;
        Ok(self.key_access.begin_explicit(selected.vault))
    }

    /// The controller must cancel on lock or selection change before any
    /// pending result is applied; a replacement selection gets a new
    /// object. An already transferred actor owns its own lock lifecycle.
    pub fn cancel(&mut self) {
        self.key_access.cancel();
    }

    /// Consume the same still-current request's response. The original
    /// selected SQLCipher writer is opened once using the borrowed key;
    /// application admission alone performs recovery and grants read
    /// authority. No writer or view is returned after any failed step.
    pub fn complete(
        &mut self,
        reply: KeyObservation<'_>,
    ) -> Result<LocalWorkspace<CipherStore>, VaultOpenError> {
        let selected = self.selection.as_ref().ok_or(VaultOpenError::Transferred)?;
        let mut opener = ExistingOnly(selected);
        let opened = self
            .key_access
            .open_from(reply, &mut opener)
            .map_err(VaultOpenError::Key)?;
        let mut workspace = LocalWorkspace::new(selected.owner());
        workspace
            .admit_opened(opened)
            .map_err(VaultOpenError::Admission)?;
        self.selection = None;
        Ok(workspace)
    }
}
