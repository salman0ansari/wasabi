//! Vault-scoped listing and explicit selection of already persisted ordinary
//! direct conversations. No route may be discovered from provider or raw IDs.

use std::{error::Error, fmt};

use wasabi_domain::{ChatId, inbound::DirectRoute};

use crate::{
    desktop::DesktopAccount,
    desktop_thread::SavedThreadVisit,
    session::{LinkOwner, SessionGate, VaultAccountPermit},
};

pub const PAGE_SIZE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedInboxError {
    StaleAuthority,
    RouteNotSaved,
    Unavailable,
}

impl fmt::Display for SavedInboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::StaleAuthority => "the saved inbox is no longer open in this vault",
            Self::RouteNotSaved => "the exact saved conversation is no longer available",
            Self::Unavailable => "saved conversations are unavailable",
        })
    }
}

impl Error for SavedInboxError {}

pub type Result<T> = std::result::Result<T, SavedInboxError>;

/// Only useful to select a known exact row through `open_saved`. No raw local
/// or protocol identity is accessible from a view's choice.
#[derive(Clone, PartialEq, Eq)]
pub struct SavedDirectChoice {
    route: DirectRoute,
    vault: VaultAccountPermit,
}

impl fmt::Debug for SavedDirectChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SavedDirectChoice([opaque])")
    }
}

pub struct SavedDirectRow {
    last_saved_ms: i64,
    choice: SavedDirectChoice,
}

impl SavedDirectRow {
    pub fn last_saved_ms(&self) -> Option<i64> {
        self.choice.vault.live().then_some(self.last_saved_ms)
    }

    pub fn choice(&self) -> Option<&SavedDirectChoice> {
        self.choice.vault.live().then_some(&self.choice)
    }
}

#[derive(Clone)]
pub struct SavedInboxCursor {
    vault: VaultAccountPermit,
    after: ChatId,
}

pub struct SavedInboxPage {
    vault: VaultAccountPermit,
    rows: Vec<SavedDirectRow>,
    next: Option<SavedInboxCursor>,
}

impl SavedInboxPage {
    /// A retained view must clear its saved rows when this is false. Reopening
    /// the same owner does not revive already returned rows or cursors.
    pub fn is_current(&self) -> bool {
        self.vault.live()
    }

    /// Scope check for the native displayed account (including an empty page).
    /// The separate actor acceptance additionally checks the exact vault epoch.
    pub fn matches_displayed(&self, displayed: DesktopAccount) -> bool {
        self.vault.live_for_owner(LinkOwner {
            account: displayed.account,
            generation: displayed.generation,
        })
    }

    pub(super) fn shares_live_vault(&self, other: &Self) -> bool {
        self.vault == other.vault && self.vault.live()
    }

    pub(super) fn belongs_to(&self, session: &SessionGate) -> bool {
        session.local_vault_owner(&self.vault).is_some()
    }

    /// Stable local keyset order, not a claim about provider order or recency.
    pub fn rows(&self) -> &[SavedDirectRow] {
        if self.is_current() { &self.rows } else { &[] }
    }

    pub fn next(&self) -> Option<SavedInboxCursor> {
        self.is_current().then(|| self.next.clone()).flatten()
    }
}

/// App-to-store port request. Cannot be constructed with arbitrary owner or
/// cursor fields by a view.
pub struct SavedListQuery {
    owner: LinkOwner,
    after: Option<ChatId>,
}

impl SavedListQuery {
    pub fn owner(&self) -> LinkOwner {
        self.owner
    }

    pub fn after(&self) -> Option<ChatId> {
        self.after
    }
}

pub struct SavedRouteCheck {
    route: DirectRoute,
}

impl SavedRouteCheck {
    pub fn route(&self) -> DirectRoute {
        self.route
    }
}

/// Port result only, to turn into separately scoped view rows. Contains no
/// phone number, message, raw reference, label, or provider rank.
pub struct StoredDirectRoute {
    pub route: DirectRoute,
    pub last_saved_ms: i64,
}

pub struct SavedRoutePage {
    pub rows: Vec<StoredDirectRoute>,
    /// Exact last inspected in-scope key if another candidate exists, possibly
    /// not a displayed row if it lacked its exact original projection.
    pub next_after: Option<ChatId>,
}

pub trait SavedInboxStore {
    /// At most PAGE_SIZE rows and one lookahead, sorted by the local key only.
    fn list_saved(&mut self, query: SavedListQuery) -> Result<SavedRoutePage>;

    /// Revalidate the original stored route, both direct participants, and
    /// at least one intact current projection before a selected thread opens.
    fn still_saved(&mut self, check: SavedRouteCheck) -> Result<bool>;
}

pub fn list_saved(
    reader: &mut impl SavedInboxStore,
    session: &SessionGate,
    previous: Option<&SavedInboxCursor>,
) -> Result<SavedInboxPage> {
    let vault = session
        .local_vault()
        .ok_or(SavedInboxError::StaleAuthority)?;
    let after = match previous {
        Some(cursor) if cursor.vault == vault => Some(cursor.after),
        Some(_) => return Err(SavedInboxError::StaleAuthority),
        None => None,
    };
    let owner = session
        .local_vault_owner(&vault)
        .ok_or(SavedInboxError::StaleAuthority)?;
    let page = reader.list_saved(SavedListQuery { owner, after })?;
    if session.local_vault_owner(&vault) != Some(owner) {
        return Err(SavedInboxError::StaleAuthority);
    }

    if page.rows.len() > PAGE_SIZE {
        return Err(SavedInboxError::Unavailable);
    }
    let mut previous_key = after;
    let mut rows = Vec::with_capacity(page.rows.len());
    for row in page.rows {
        let scope = row.route.scope();
        if !owner.owns(scope)
            || row.last_saved_ms <= 0
            || previous_key.is_some_and(|key| scope.chat <= key)
        {
            return Err(SavedInboxError::Unavailable);
        }
        previous_key = Some(scope.chat);
        rows.push(SavedDirectRow {
            last_saved_ms: row.last_saved_ms,
            choice: SavedDirectChoice {
                route: row.route,
                vault: vault.clone(),
            },
        });
    }

    let next = if let Some(key) = page.next_after {
        // An invalid/suppressed slot may advance beyond the last visible row,
        // but it may never repeat the original page or skip a displayed key.
        if after.is_some_and(|after| key <= after) || previous_key.is_some_and(|seen| key < seen) {
            return Err(SavedInboxError::Unavailable);
        }
        Some(SavedInboxCursor {
            vault: vault.clone(),
            after: key,
        })
    } else {
        None
    };
    Ok(SavedInboxPage { vault, rows, next })
}

/// Explicit selection. The writer revalidates the actual exact saved route
/// before this call mints a new thread visit. No page/body is read here.
pub fn open_saved(
    reader: &mut impl SavedInboxStore,
    session: &SessionGate,
    choice: &SavedDirectChoice,
) -> Result<SavedThreadVisit> {
    let owner = session
        .local_vault_owner(&choice.vault)
        .ok_or(SavedInboxError::StaleAuthority)?;
    if !owner.owns(choice.route.scope()) {
        return Err(SavedInboxError::StaleAuthority);
    }
    let present = reader.still_saved(SavedRouteCheck {
        route: choice.route,
    })?;
    if session.local_vault_owner(&choice.vault) != Some(owner) {
        return Err(SavedInboxError::StaleAuthority);
    }
    if !present {
        return Err(SavedInboxError::RouteNotSaved);
    }
    SavedThreadVisit::open(session, choice.route).ok_or(SavedInboxError::StaleAuthority)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasabi_domain::{AccountId, LinkGeneration, Scope, inbound::AuthorId};

    struct Fixture {
        owner: LinkOwner,
        route: DirectRoute,
        visits: usize,
        selections: usize,
        present: bool,
        other_owner: bool,
    }

    impl SavedInboxStore for Fixture {
        fn list_saved(&mut self, q: SavedListQuery) -> Result<SavedRoutePage> {
            assert!(q.owner() == self.owner);
            self.visits += 1;
            let route = if self.other_owner {
                DirectRoute::new(
                    Scope {
                        account: AccountId::new([9; 16]).unwrap(),
                        ..self.route.scope()
                    },
                    self.route.local(),
                    self.route.peer(),
                )
                .unwrap()
            } else {
                self.route
            };
            Ok(SavedRoutePage {
                rows: vec![StoredDirectRoute {
                    route,
                    last_saved_ms: 42,
                }],
                next_after: Some(route.scope().chat),
            })
        }

        fn still_saved(&mut self, check: SavedRouteCheck) -> Result<bool> {
            self.selections += 1;
            assert_eq!(check.route(), self.route);
            Ok(self.present)
        }
    }

    fn local() -> (SessionGate, Fixture) {
        let owner = LinkOwner {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(2).unwrap(),
        };
        let route = DirectRoute::new(
            Scope {
                account: owner.account,
                generation: owner.generation,
                chat: ChatId::new([3; 16]).unwrap(),
            },
            AuthorId::new([4; 16]).unwrap(),
            AuthorId::new([5; 16]).unwrap(),
        )
        .unwrap();
        (
            SessionGate::new(owner),
            Fixture {
                owner,
                route,
                visits: 0,
                selections: 0,
                present: true,
                other_owner: false,
            },
        )
    }

    #[test]
    fn home_read_and_selection_share_vault_epoch_and_retire_on_same_owner_reopen() {
        let (mut session, mut saved) = local();
        assert!(matches!(
            list_saved(&mut saved, &session, None),
            Err(SavedInboxError::StaleAuthority)
        ));
        assert_eq!(saved.visits, 0);
        session.unlock();
        let page = list_saved(&mut saved, &session, None).unwrap();
        let row = &page.rows()[0];
        let choice = row.choice().unwrap().clone();
        let cursor = page.next().unwrap();
        assert_eq!(row.last_saved_ms(), Some(42));
        assert!(page.is_current());
        saved.present = false;
        assert!(matches!(
            open_saved(&mut saved, &session, &choice),
            Err(SavedInboxError::RouteNotSaved)
        ));
        saved.present = true;
        let visit = open_saved(&mut saved, &session, &choice).unwrap();
        assert_eq!(visit.scope(), saved.route.scope());
        assert!(visit.is_current());

        session.lock();
        assert!(row.choice().is_none());
        assert!(row.last_saved_ms().is_none());
        assert!(page.rows().is_empty());
        assert!(page.next().is_none());
        assert!(!visit.is_current());
        session.unlock();
        assert!(matches!(
            list_saved(&mut saved, &session, Some(&cursor)),
            Err(SavedInboxError::StaleAuthority)
        ));
        assert!(matches!(
            open_saved(&mut saved, &session, &choice),
            Err(SavedInboxError::StaleAuthority)
        ));
        assert_eq!(saved.visits, 1);
        assert_eq!(saved.selections, 2);
    }

    #[test]
    fn wrong_owner_payload_does_not_return_selectable_rows() {
        let (mut session, mut saved) = local();
        session.unlock();
        saved.other_owner = true;
        assert!(matches!(
            list_saved(&mut saved, &session, None),
            Err(SavedInboxError::Unavailable)
        ));
        assert_eq!(saved.selections, 0);
    }
}
