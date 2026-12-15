//! Local unread is a saved summary, not a UI selection or an outbox phase.
use wasabi_backend::inbox_state::{Change, ChatSummary};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Badge {
    None,
    Manual,
    Count(usize),
}

impl Badge {
    pub(crate) fn visible(self) -> bool {
        self != Self::None
    }
}

#[derive(Clone, Copy)]
pub(super) struct Snapshot {
    pub(super) revision: i64,
    pub(super) latest: Option<i64>,
    pub(super) count: usize,
    marked: bool,
}

impl Snapshot {
    pub(super) fn from_summary(row: &ChatSummary) -> Self {
        Self {
            revision: row.preferences.revision,
            latest: row.latest,
            count: usize::try_from(row.unread).unwrap_or_default(),
            marked: row.preferences.marked_unread,
        }
    }

    pub(super) fn badge(self) -> Badge {
        if self.count > 0 {
            Badge::Count(self.count)
        } else if self.marked {
            Badge::Manual
        } else {
            Badge::None
        }
    }

    pub(super) fn action(self) -> (&'static str, Change) {
        if self.badge().visible() {
            (
                "Mark as read locally",
                self.latest
                    .map_or(Change::MarkUnread(false), Change::ReadThrough),
            )
        } else {
            ("Mark as unread locally", Change::MarkUnread(true))
        }
    }
}

impl super::DurableText {
    pub(crate) fn unread_badge(&self, chat: u64) -> Option<Badge> {
        self.controls.unread_badge(chat)
    }

    pub(crate) fn unread_loading(&self, chat: u64) -> bool {
        self.controls.unread_loading(chat)
    }
}

#[cfg(test)]
mod tests;
