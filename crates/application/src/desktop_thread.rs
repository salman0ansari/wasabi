//! Authorized offline reads of already saved ordinary direct text.
//! This use case cannot discover a route, fetch history, or send a receipt.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::SeqCst},
};
use wasabi_domain::{Scope, inbound::DirectRoute};

use crate::{
    inbound::{self, CaptureError, InboundStore, PageCursor, ReceivedPage},
    session::{SessionGate, VaultReadPermit},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PageIntent {
    Latest,
    Older,
}

pub struct SavedThreadVisit {
    route: DirectRoute,
    vault: VaultReadPermit,
    pending: Option<Arc<AtomicBool>>,
    older: Option<PageCursor>,
}

pub struct PageRequest {
    route: DirectRoute,
    vault: VaultReadPermit,
    slot: Arc<AtomicBool>,
    cursor: Option<PageCursor>,
}

pub struct PageReply {
    slot: Arc<AtomicBool>,
    completed: inbound::Result<ReceivedPage>,
}

impl SavedThreadVisit {
    /// The caller must already have deliberately selected this actual saved
    /// route in the current opened vault. The store also rechecks that binding
    /// when it reads. No route can be discovered or inserted here.
    pub fn open(session: &SessionGate, selected: DirectRoute) -> Option<Self> {
        Some(Self {
            route: selected,
            vault: session.local_read_permit(selected.scope())?,
            pending: None,
            older: None,
        })
    }

    pub fn scope(&self) -> Scope {
        self.route.scope()
    }

    /// A retained view must clear visible bodies on false, not cache them
    /// under a replacement visit or repopulate them on a later vault unlock.
    pub fn is_current(&self) -> bool {
        self.vault.live_for(self.scope())
    }

    pub fn request(&mut self, intent: PageIntent) -> Option<PageRequest> {
        if !self.is_current() || self.pending.is_some() {
            return None;
        }
        let cursor = match intent {
            PageIntent::Latest => None,
            PageIntent::Older => Some(self.older?),
        };
        let slot = Arc::new(AtomicBool::new(true));
        self.pending = Some(slot.clone());
        Some(PageRequest {
            route: self.route,
            vault: self.vault.clone(),
            slot,
            cursor,
        })
    }

    /// A stale response, including an error, cannot clear the current
    /// request or replace the accepted cursor. A current failed read can
    /// be retried without losing the previously shown saved page.
    pub fn accept(&mut self, reply: PageReply) -> Option<inbound::Result<ReceivedPage>> {
        if !self.is_current() {
            self.cancel_pending();
            return None;
        }
        let slot = self.pending.as_ref()?;
        if !Arc::ptr_eq(slot, &reply.slot) || !slot.load(SeqCst) {
            return None;
        }
        self.cancel_pending();
        if let Ok(page) = &reply.completed {
            self.older = page.older;
        }
        Some(reply.completed)
    }

    pub fn cancel_pending(&mut self) {
        if let Some(slot) = self.pending.take() {
            slot.store(false, SeqCst);
        }
    }
}

impl Drop for SavedThreadVisit {
    fn drop(&mut self) {
        self.cancel_pending();
    }
}

/// Call on the owner of the selected encrypted app store, not the GPUI
/// foreground. An invalidated request never creates a new page authority.
pub fn load_page(
    reader: &mut impl InboundStore,
    session: &SessionGate,
    request: PageRequest,
) -> PageReply {
    let PageRequest {
        route,
        vault,
        slot,
        cursor,
    } = request;
    let allowed = || slot.load(SeqCst) && session.local_read_current(&vault, route.scope());
    let completed = if allowed() {
        let read = inbound::read_saved_local(reader, route, cursor);
        if allowed() {
            read
        } else {
            Err(CaptureError::StaleAuthority)
        }
    } else {
        Err(CaptureError::StaleAuthority)
    };
    PageReply { slot, completed }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        inbound::{Committed, CurrentWindow, EligibleText, LocalMessageId, ReceivedRow},
        session::LinkOwner,
    };
    use wasabi_domain::{AccountId, ChatId, DirectText, LinkGeneration, inbound::AuthorId};

    struct SavedRows {
        calls: usize,
        fail: bool,
    }

    impl InboundStore for SavedRows {
        fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
            unreachable!("view never inserts or changes a record")
        }

        fn read_current(&mut self, window: CurrentWindow) -> inbound::Result<ReceivedPage> {
            self.calls += 1;
            assert!(window.requires_saved_route());
            if self.fail {
                return Err(CaptureError::Unavailable);
            }
            let latest = window.cursor().is_none();
            let id = LocalMessageId::new(if latest { 2 } else { 1 }).unwrap();
            let created_ms = id.get();
            Ok(ReceivedPage {
                rows: vec![ReceivedRow {
                    id,
                    created_ms,
                    body: DirectText::new("owned fixture".into()).unwrap(),
                }],
                older: latest.then(|| PageCursor::new(window.route(), id, created_ms, id).unwrap()),
            })
        }
    }

    fn fixture() -> (SessionGate, DirectRoute) {
        let owner = LinkOwner {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(3).unwrap(),
        };
        let route = DirectRoute::new(
            Scope {
                account: owner.account,
                generation: owner.generation,
                chat: ChatId::new([2; 16]).unwrap(),
            },
            AuthorId::new([4; 16]).unwrap(),
            AuthorId::new([5; 16]).unwrap(),
        )
        .unwrap();
        (SessionGate::new(owner), route)
    }

    #[test]
    fn local_vault_opens_saved_pages_without_connecting_and_failure_keeps_cursor() {
        let (mut session, route) = fixture();
        assert!(SavedThreadVisit::open(&session, route).is_none());
        session.unlock();
        let mut visit = SavedThreadVisit::open(&session, route).unwrap();
        let mut saved = SavedRows {
            calls: 0,
            fail: false,
        };
        assert!(visit.request(PageIntent::Older).is_none());
        let first = visit.request(PageIntent::Latest).unwrap();
        assert!(visit.request(PageIntent::Latest).is_none());
        let first = visit
            .accept(load_page(&mut saved, &session, first))
            .unwrap()
            .unwrap();
        assert_eq!(first.rows[0].id.get(), 2);
        saved.fail = true;
        let older = visit.request(PageIntent::Older).unwrap();
        assert_eq!(
            visit
                .accept(load_page(&mut saved, &session, older))
                .unwrap(),
            Err(CaptureError::Unavailable),
        );
        saved.fail = false;
        let older = visit.request(PageIntent::Older).unwrap();
        let older = visit
            .accept(load_page(&mut saved, &session, older))
            .unwrap()
            .unwrap();
        assert_eq!(older.rows[0].id.get(), 1);
        assert!(visit.request(PageIntent::Older).is_none());
        assert_eq!(saved.calls, 3);
    }

    #[test]
    fn same_route_reopened_or_reunlocked_cannot_use_an_old_request_or_reply() {
        let (mut session, route) = fixture();
        session.unlock();
        let mut old = SavedThreadVisit::open(&session, route).unwrap();
        let mut saved = SavedRows {
            calls: 0,
            fail: false,
        };
        let prepared = old.request(PageIntent::Latest).unwrap();
        let reply = load_page(&mut saved, &session, prepared);
        let mut replacement = SavedThreadVisit::open(&session, route).unwrap();
        let pending = replacement.request(PageIntent::Latest).unwrap();
        assert!(replacement.accept(reply).is_none());
        assert!(replacement.request(PageIntent::Latest).is_none());
        drop(old);
        session.lock();
        session.unlock();
        assert!(!replacement.is_current());
        let blocked = load_page(&mut saved, &session, pending);
        assert!(replacement.accept(blocked).is_none());
        assert_eq!(saved.calls, 1);
    }
}
