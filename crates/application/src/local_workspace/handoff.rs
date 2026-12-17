//! An owned response from the selected local workspace, not an assertion
//! supplied by the desktop. A receipt still expires on vault retirement.

use crate::{
    desktop::DesktopAccount,
    saved_inbox::{SavedDirectRow, SavedInboxCursor, SavedInboxPage},
};

use super::{LocalWorkspace, LocalWorkspaceWriter, SelectionTicket};

/// Only a current LocalWorkspace can accept this page. No external factory
/// or conversions from raw read models are provided.
pub struct AcceptedInboxPage {
    page: SavedInboxPage,
}

impl AcceptedInboxPage {
    pub fn is_current(&self) -> bool {
        self.page.is_current()
    }

    pub fn matches_displayed(&self, account: DesktopAccount) -> bool {
        self.page.matches_displayed(account)
    }

    /// Opaque same original live vault check, even when either page has no
    /// rows. Useful before appending to a mounted list from the same actor.
    pub fn same_origin(&self, other: &Self) -> bool {
        self.page.shares_live_vault(&other.page)
    }

    pub fn rows(&self) -> &[SavedDirectRow] {
        self.page.rows()
    }

    pub fn next(&self) -> Option<SavedInboxCursor> {
        self.page.next()
    }

    /// Consume the proof for the displayed account. The resulting page retains
    /// the originating vault proof and still expires on lock or owner change.
    pub fn into_display(self, account: DesktopAccount) -> Option<SavedInboxPage> {
        self.matches_displayed(account).then_some(self.page)
    }
}

impl<W: LocalWorkspaceWriter> LocalWorkspace<W> {
    /// Uses the existing borrowed same-actor check, including for empty pages.
    pub fn accept_inbox_owned(&self, page: SavedInboxPage) -> Option<AcceptedInboxPage> {
        self.accept_inbox(&page)
            .then_some(AcceptedInboxPage { page })
    }
}

impl SelectionTicket {
    /// Lifetime only; the actor must still check this is its current mount,
    /// and a native view still checks its own request incarnation before paint.
    pub fn is_current(&self) -> bool {
        self.0.live()
    }
}
