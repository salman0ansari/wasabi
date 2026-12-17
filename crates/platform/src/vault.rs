//! One explicitly requested, preselected Workspace-vault key use.
//!
//! There is intentionally no production key reader. In particular, this
//! does not use Secret Service discovery, disk cache, a plaintext key, a
//! generated key or a fixture as a fallback. With no exact trusted backend,
//! unlocking remains unavailable.

use std::sync::Arc;

use wasabi_domain::{AccountId, LinkGeneration};

/// An already-provisioned opaque local vault item identity, not a username,
/// file path, service search label, provider credential or visible account.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VaultEntryId([u8; 16]);

impl VaultEntryId {
    pub fn new(bytes: [u8; 16]) -> Option<Self> {
        (bytes != [0; 16]).then_some(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SelectedVault {
    pub account: AccountId,
    pub generation: LinkGeneration,
    pub entry: VaultEntryId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeyPurpose {
    WorkspaceDatabase,
    ProviderProtocol,
    AttachmentVault,
}

struct Attempt {
    vault: SelectedVault,
}

/// One non-cloneable request for one known existing item. A trusted reader
/// would borrow this handle to obtain the locator for the selected purpose.
/// Only one response can be applied, even if the same vault is selected again.
pub struct KeyRead(Arc<Attempt>);

impl KeyRead {
    pub fn selected(&self) -> SelectedVault {
        self.0.vault
    }

    pub const fn purpose(&self) -> KeyPurpose {
        KeyPurpose::WorkspaceDatabase
    }

    /// The trusted reader must return the handle it took into this exact
    /// read, paired with its own response. Do not look up a fresh request
    /// by account or reuse metadata from a different read.
    pub fn bind_reply<'secret>(self, reply: KeyReply<'secret>) -> KeyObservation<'secret> {
        KeyObservation { read: self, reply }
    }
}

/// A response carrying the original request, not the selected account at
/// completion time. The reader continues to own the backing secret.
pub struct KeyObservation<'secret> {
    read: KeyRead,
    reply: KeyReply<'secret>,
}

/// A response asserted by the future trusted existing-item reader, not a
/// wire structure, search result, or a proof from client-supplied attributes.
/// Existing means one exact preselected item proven bound to all fields
/// below, with the backing binary secret owned by the reader. None of the
/// failure variants can substitute another item or hand any bytes to an opener.
pub enum KeyReply<'secret> {
    Existing {
        vault: SelectedVault,
        purpose: KeyPurpose,
        value: KeyValue<'secret>,
    },
    NotFound,
    Locked,
    Ambiguous,
    Unavailable,
}

pub enum KeyValue<'secret> {
    Binary(&'secret [u8]),
    OtherOrUnproven,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultUnavailable {
    StaleRequest,
    Missing,
    Locked,
    Ambiguous,
    Unavailable,
    WrongItem,
    InvalidKey,
    StoreRefused,
}

/// Trusted application-owned encrypted store boundary. Implementations must
/// open an existing owned encrypted database, validate the account and
/// generation against its authenticated profile before yielding authority,
/// and refuse rather than create a database or fall back to plaintext.
/// Do not persist, log or return the key. The provider, not this trait,
/// owns and disposes of its key backing; no erasure claim is made here.
pub trait ExistingEncryptedVault {
    type ReadAuthority;

    fn open_owned(
        &mut self,
        selected: SelectedVault,
        application_database_key: &[u8; 32],
    ) -> Result<Self::ReadAuthority, StoreRefused>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreRefused;

/// Local lifetime of the application's explicit unlock action. Selection
/// changes, lock, and cancel must revoke before any late response can be
/// handled. Only the account actor may issue or consume these attempts.
#[derive(Default)]
pub struct VaultAccess {
    current: Option<Arc<Attempt>>,
}

impl VaultAccess {
    /// Call only on the current explicit, local user unlock action for an
    /// already selected Workspace. No lookup, creation or unlocking occurs.
    pub fn begin_explicit(&mut self, selected: SelectedVault) -> KeyRead {
        let attempt = Arc::new(Attempt { vault: selected });
        self.current = Some(attempt.clone());
        KeyRead(attempt)
    }

    pub fn cancel(&mut self) {
        self.current = None;
    }

    /// Match and consume exactly the still-current attempt. A stale response
    /// cannot consume a newer attempt, even after switching away and back.
    /// For the current request, any outcome consumes that explicit intent.
    /// Only the owned encrypted store opener can return read authority.
    pub fn open_from<O: ExistingEncryptedVault>(
        &mut self,
        observation: KeyObservation<'_>,
        opener: &mut O,
    ) -> Result<O::ReadAuthority, VaultUnavailable> {
        let KeyObservation { read, reply } = observation;
        if !self
            .current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &read.0))
        {
            return Err(VaultUnavailable::StaleRequest);
        }
        self.current = None;

        let (observed, purpose, value) = match reply {
            KeyReply::Existing {
                vault,
                purpose,
                value,
            } => (vault, purpose, value),
            KeyReply::NotFound => return Err(VaultUnavailable::Missing),
            KeyReply::Locked => return Err(VaultUnavailable::Locked),
            KeyReply::Ambiguous => return Err(VaultUnavailable::Ambiguous),
            KeyReply::Unavailable => return Err(VaultUnavailable::Unavailable),
        };
        if read.selected() != observed || read.purpose() != purpose {
            return Err(VaultUnavailable::WrongItem);
        }
        let KeyValue::Binary(value) = value else {
            return Err(VaultUnavailable::InvalidKey);
        };
        let key = <&[u8; 32]>::try_from(value).map_err(|_| VaultUnavailable::InvalidKey)?;
        if key == &[0; 32] {
            return Err(VaultUnavailable::InvalidKey);
        }

        opener
            .open_owned(read.selected(), key)
            .map_err(|StoreRefused| VaultUnavailable::StoreRefused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static SYNTHETIC_KEY: [u8; 32] = [42; 32];

    struct StoreFixture {
        expected: SelectedVault,
        readback: SelectedVault,
        calls: usize,
    }

    impl ExistingEncryptedVault for StoreFixture {
        type ReadAuthority = ();

        fn open_owned(
            &mut self,
            selected: SelectedVault,
            borrowed: &[u8; 32],
        ) -> Result<(), StoreRefused> {
            self.calls += 1;
            assert!(selected == self.expected);
            // Evidence that this adapter seam borrows the fixture backing and
            // does not store or clone key bytes before handing them over.
            assert!(std::ptr::eq(borrowed, &SYNTHETIC_KEY));
            (selected == self.readback)
                .then_some(())
                .ok_or(StoreRefused)
        }
    }

    fn selection(account: u8, generation: u64, token: u8) -> SelectedVault {
        SelectedVault {
            account: AccountId::new([account; 16]).unwrap(),
            generation: LinkGeneration::new(generation).unwrap(),
            entry: VaultEntryId::new([token; 16]).unwrap(),
        }
    }

    fn selected() -> SelectedVault {
        selection(1, 4, 3)
    }

    fn fixture() -> StoreFixture {
        StoreFixture {
            expected: selected(),
            readback: selected(),
            calls: 0,
        }
    }

    fn matching() -> KeyReply<'static> {
        KeyReply::Existing {
            vault: selected(),
            purpose: KeyPurpose::WorkspaceDatabase,
            value: KeyValue::Binary(&SYNTHETIC_KEY),
        }
    }

    #[test]
    fn exact_existing_item_is_borrowed_only_into_the_owned_store_opener() {
        let mut access = VaultAccess::default();
        let read = access.begin_explicit(selected());
        assert!(read.purpose() == KeyPurpose::WorkspaceDatabase);
        assert!(read.selected() == selected());
        let mut opener = fixture();
        assert_eq!(
            access.open_from(read.bind_reply(matching()), &mut opener),
            Ok(())
        );
        assert_eq!(opener.calls, 1);
    }

    #[test]
    fn locked_missing_ambiguous_and_unavailable_never_invoke_any_fallback() {
        let mut access = VaultAccess::default();
        let mut opener = fixture();
        for (reply, reason) in [
            (KeyReply::Locked, VaultUnavailable::Locked),
            (KeyReply::NotFound, VaultUnavailable::Missing),
            (KeyReply::Ambiguous, VaultUnavailable::Ambiguous),
            (KeyReply::Unavailable, VaultUnavailable::Unavailable),
        ] {
            let read = access.begin_explicit(selected());
            assert_eq!(
                access.open_from(read.bind_reply(reply), &mut opener),
                Err(reason)
            );
        }
        assert_eq!(opener.calls, 0);
    }

    #[test]
    fn foreign_account_generation_entry_or_other_purpose_never_opens() {
        let mut access = VaultAccess::default();
        let mut opener = fixture();
        for (vault, purpose) in [
            (selection(9, 4, 3), KeyPurpose::WorkspaceDatabase),
            (selection(1, 9, 3), KeyPurpose::WorkspaceDatabase),
            (selection(1, 4, 9), KeyPurpose::WorkspaceDatabase),
            (selected(), KeyPurpose::ProviderProtocol),
            (selected(), KeyPurpose::AttachmentVault),
        ] {
            let read = access.begin_explicit(selected());
            let reply = KeyReply::Existing {
                vault,
                purpose,
                value: KeyValue::Binary(&SYNTHETIC_KEY),
            };
            assert_eq!(
                access.open_from(read.bind_reply(reply), &mut opener),
                Err(VaultUnavailable::WrongItem)
            );
        }
        assert_eq!(opener.calls, 0);
    }

    #[test]
    fn wrong_format_all_zero_and_non_32_byte_values_never_open() {
        let mut access = VaultAccess::default();
        let mut opener = fixture();
        for value in [
            KeyValue::OtherOrUnproven,
            KeyValue::Binary(&[0; 32]),
            KeyValue::Binary(&[7; 31]),
            KeyValue::Binary(&[7; 33]),
        ] {
            let read = access.begin_explicit(selected());
            let reply = KeyReply::Existing {
                vault: selected(),
                purpose: read.purpose(),
                value,
            };
            assert_eq!(
                access.open_from(read.bind_reply(reply), &mut opener),
                Err(VaultUnavailable::InvalidKey)
            );
        }
        assert_eq!(opener.calls, 0);
        assert!(VaultEntryId::new([0; 16]).is_none());
    }

    #[test]
    fn cancel_and_same_selected_vault_aba_do_not_resurrect_old_authority() {
        let mut access = VaultAccess::default();
        let mut opener = fixture();
        let first = access.begin_explicit(selected());
        access.cancel();
        assert_eq!(
            access.open_from(first.bind_reply(matching()), &mut opener),
            Err(VaultUnavailable::StaleRequest)
        );

        let before = access.begin_explicit(selected());
        let intervening = access.begin_explicit(selection(2, 4, 2));
        let current = access.begin_explicit(selected());
        assert_eq!(
            access.open_from(before.bind_reply(matching()), &mut opener),
            Err(VaultUnavailable::StaleRequest)
        );
        assert_eq!(
            access.open_from(intervening.bind_reply(matching()), &mut opener),
            Err(VaultUnavailable::StaleRequest)
        );
        assert_eq!(opener.calls, 0);
        assert_eq!(
            access.open_from(current.bind_reply(matching()), &mut opener),
            Ok(())
        );
        assert_eq!(opener.calls, 1);
    }

    #[test]
    fn apparently_exact_key_cannot_override_owned_store_profile_refusal() {
        let mut access = VaultAccess::default();
        let mut opener = fixture();
        opener.readback = selection(1, 10, 3);
        let read = access.begin_explicit(selected());
        assert_eq!(
            access.open_from(read.bind_reply(matching()), &mut opener),
            Err(VaultUnavailable::StoreRefused)
        );
        assert_eq!(opener.calls, 1);
    }
}
