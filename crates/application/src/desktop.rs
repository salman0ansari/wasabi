//! Local read models for the native desktop's account gate.
//! This boundary carries committed view state, not commands or credentials.

use wasabi_domain::outbox::{AccountId, ChatId, LinkGeneration};

/// A linked account as seen by the desktop, never a label or provider address.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct DesktopAccount {
    pub account: AccountId,
    pub generation: LinkGeneration,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum DesktopAccess {
    Unlinked,
    VaultLocked {
        account: Option<DesktopAccount>,
    },
    EmptyInbox {
        account: DesktopAccount,
    },
    SavedInbox {
        account: DesktopAccount,
        selected: Option<ChatId>,
    },
}

impl DesktopAccess {
    pub const fn account(self) -> Option<DesktopAccount> {
        match self {
            Self::Unlinked => None,
            Self::VaultLocked { account } => account,
            Self::EmptyInbox { account } | Self::SavedInbox { account, .. } => Some(account),
        }
    }
}

/// A revision within the selected desktop read subscription, distinct from
/// its account's link generation or an individual draft revision.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DesktopRevision(u64);

impl DesktopRevision {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Never wrap to a revision that could revive an old native response.
    pub fn checked_successor(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct DesktopSnapshot {
    pub revision: DesktopRevision,
    pub access: DesktopAccess,
}

impl DesktopSnapshot {
    pub const fn unlinked() -> Self {
        Self {
            revision: DesktopRevision::new(0),
            access: DesktopAccess::Unlinked,
        }
    }

    /// Updates on one subscription can't replace its account or generation.
    /// The composition owner starts a fresh subscription for account changes.
    pub fn advance(&mut self, next: Self) -> bool {
        if next.revision <= self.revision || next.access.account() != self.access.account() {
            return false;
        }
        *self = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(byte: u8, generation: u64) -> DesktopAccount {
        DesktopAccount {
            account: AccountId::new([byte; 16]).unwrap(),
            generation: LinkGeneration::new(generation).unwrap(),
        }
    }

    #[test]
    fn a_newer_lock_hides_the_empty_inbox_and_stale_access_cannot_return() {
        let account = account(3, 7);
        let empty = DesktopSnapshot {
            revision: DesktopRevision::new(60),
            access: DesktopAccess::EmptyInbox { account },
        };
        let locked = DesktopSnapshot {
            revision: DesktopRevision::new(61),
            access: DesktopAccess::VaultLocked {
                account: Some(account),
            },
        };
        let mut current = empty;
        assert!(current.advance(locked));
        assert!(!current.advance(empty));
        assert!(!current.advance(locked));
        assert!(current == locked);
    }

    #[test]
    fn later_revisions_cannot_move_an_account_or_link_generation() {
        let scoped = account(3, 7);
        let current = DesktopSnapshot {
            revision: DesktopRevision::new(1),
            access: DesktopAccess::EmptyInbox { account: scoped },
        };
        for other in [account(4, 7), account(3, 8)] {
            let mut view = current;
            assert!(!view.advance(DesktopSnapshot {
                revision: DesktopRevision::new(500),
                access: DesktopAccess::EmptyInbox { account: other },
            }));
            assert!(view == current);
        }
    }
}
