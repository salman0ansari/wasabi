//! A known never-started local queue for an exact already saved direct chat.
//! Not a combined timeline, unknown-send inventory, provider status, or
//! dispatch control. No timestamp or delivery/read state is inferred here.

use std::fmt;

use wasabi_domain::{DirectText, OperationId, inbound::DirectRoute};

use crate::{
    outbox::{OutboxError, Result},
    session::VaultReadPermit,
};

use super::{LocalWorkspace, LocalWorkspaceWriter, SelectionTicket};

pub const PAGE_SIZE: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct QueuePosition(i64);

impl QueuePosition {
    pub fn new(value: i64) -> Option<Self> {
        (value > 0).then_some(Self(value))
    }

    pub fn get(self) -> i64 {
        self.0
    }
}

/// A store-facing query whose route and cursor are chosen by the current
/// actor, never constructed by a view.
pub struct QueueRead {
    route: DirectRoute,
    after: Option<QueuePosition>,
}

impl QueueRead {
    pub fn route(&self) -> DirectRoute {
        self.route
    }

    pub fn after(&self) -> Option<QueuePosition> {
        self.after
    }
}

pub struct QueueCancel {
    route: DirectRoute,
    operation: OperationId,
}

impl QueueCancel {
    pub fn route(&self) -> DirectRoute {
        self.route
    }

    pub fn operation(&self) -> OperationId {
        self.operation
    }
}

pub struct StoredQueuedItem {
    pub position: QueuePosition,
    pub operation: OperationId,
    pub body: DirectText,
}

pub struct StoredQueuedPage {
    pub rows: Vec<StoredQueuedItem>,
    pub has_more: bool,
}

pub trait PendingQueueStore {
    /// Revalidate the exact original saved direct route before reading at
    /// most one indexed window of the actual Queued state.
    fn list_never_started(&mut self, request: QueueRead) -> Result<StoredQueuedPage>;

    /// Revalidate the saved route, then require the exact operation still
    /// be Queued in the durable compare-and-set. No claim or retry path.
    fn cancel_never_started(&mut self, request: QueueCancel) -> Result<()>;
}

#[derive(Clone)]
struct QueueView {
    ticket: SelectionTicket,
    vault: VaultReadPermit,
    route: DirectRoute,
}

impl QueueView {
    fn same_origin(&self, other: &Self) -> bool {
        self.route == other.route && self.ticket.0.same(&other.ticket.0)
    }

    fn allows(&self, ticket: &SelectionTicket) -> bool {
        self.ticket.0.same(&ticket.0)
            && ticket.is_current()
            && self.vault.live_for(self.route.scope())
    }
}

/// Opaque original row; contains no public operation or route accessor.
#[derive(Clone)]
pub struct QueueChoice {
    view: QueueView,
    operation: OperationId,
}

impl QueueChoice {
    fn same_original(&self, other: &Self) -> bool {
        self.operation == other.operation && self.view.same_origin(&other.view)
    }
}

#[derive(Clone)]
pub struct QueueCursor {
    view: QueueView,
    after: QueuePosition,
}

pub struct QueuedItem {
    choice: QueueChoice,
    body: DirectText,
}

impl QueuedItem {
    pub fn body_for(&self, ticket: &SelectionTicket) -> Option<&DirectText> {
        self.choice.view.allows(ticket).then_some(&self.body)
    }

    pub fn choice_for(&self, ticket: &SelectionTicket) -> Option<&QueueChoice> {
        self.choice.view.allows(ticket).then_some(&self.choice)
    }
}

pub struct QueuedPage {
    view: QueueView,
    after: Option<QueuePosition>,
    rows: Vec<QueuedItem>,
    next: Option<QueueCursor>,
}

impl QueuedPage {
    /// A genuinely empty current page is distinguishable from revoked data.
    pub fn is_current_for(&self, ticket: &SelectionTicket) -> bool {
        self.view.allows(ticket)
    }

    /// Match the actual typed query boundary, not a caller's reply label.
    /// Cursor, including its original visit, remains opaque to the view.
    pub fn matches_request(
        &self,
        ticket: &SelectionTicket,
        expected: Option<&QueueCursor>,
    ) -> bool {
        self.is_current_for(ticket)
            && match expected {
                Some(cursor) => {
                    cursor.view.allows(ticket)
                        && self.view.same_origin(&cursor.view)
                        && self.after == Some(cursor.after)
                }
                None => self.after.is_none(),
            }
    }

    /// Oldest local queue position first. This is not message chronology.
    pub fn rows_for(&self, ticket: &SelectionTicket) -> &[QueuedItem] {
        if self.view.allows(ticket) {
            &self.rows
        } else {
            &[]
        }
    }

    pub fn next_for(&self, ticket: &SelectionTicket) -> Option<QueueCursor> {
        self.view
            .allows(ticket)
            .then(|| self.next.clone())
            .flatten()
    }
}

/// Opaque, body-free proof of one local cancellation, not deletion at a provider.
pub struct CancelledLocal(QueueChoice);

impl CancelledLocal {
    pub fn matches(&self, ticket: &SelectionTicket, original: &QueueChoice) -> bool {
        self.0.same_original(original) && self.0.view.allows(ticket) && original.view.allows(ticket)
    }
}

impl fmt::Debug for CancelledLocal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelledLocal").finish_non_exhaustive()
    }
}

impl PartialEq for CancelledLocal {
    fn eq(&self, other: &Self) -> bool {
        self.0.same_original(&other.0)
    }
}

impl Eq for CancelledLocal {}

impl<W: LocalWorkspaceWriter + PendingQueueStore> LocalWorkspace<W> {
    pub fn list_selected_never_started(
        &mut self,
        ticket: &SelectionTicket,
        cursor: Option<&QueueCursor>,
    ) -> Result<QueuedPage> {
        let view = fresh_view(self, ticket)?;
        let after = match cursor {
            Some(cursor) if current_for(self, ticket, &cursor.view) => Some(cursor.after),
            Some(_) => return Err(OutboxError::StaleScope),
            None => None,
        };
        let stored = self
            .writer
            .as_mut()
            .ok_or(OutboxError::StaleScope)?
            .store_mut()
            .list_never_started(QueueRead {
                route: view.route,
                after,
            })?;
        if !current_for(self, ticket, &view) {
            return Err(OutboxError::StaleScope);
        }
        if stored.rows.len() > PAGE_SIZE {
            return Err(OutboxError::Unavailable);
        }
        let mut previous = after;
        let mut rows: Vec<QueuedItem> = Vec::with_capacity(stored.rows.len());
        for row in stored.rows {
            if previous.is_some_and(|previous| row.position <= previous)
                || rows
                    .iter()
                    .any(|seen| seen.choice.operation == row.operation)
            {
                return Err(OutboxError::Unavailable);
            }
            previous = Some(row.position);
            rows.push(QueuedItem {
                choice: QueueChoice {
                    view: view.clone(),
                    operation: row.operation,
                },
                body: row.body,
            });
        }
        let next = if stored.has_more {
            if rows.len() != PAGE_SIZE {
                return Err(OutboxError::Unavailable);
            }
            Some(QueueCursor {
                view: view.clone(),
                after: previous.ok_or(OutboxError::Unavailable)?,
            })
        } else {
            None
        };
        Ok(QueuedPage {
            view,
            after,
            rows,
            next,
        })
    }

    /// Invoke only for a deliberate cancellation of the displayed local row.
    /// A prior claim/unknown/final outcome is rejected, never relabelled.
    pub fn cancel_selected_never_started(
        &mut self,
        ticket: &SelectionTicket,
        choice: &QueueChoice,
    ) -> Result<CancelledLocal> {
        if !current_for(self, ticket, &choice.view) {
            return Err(OutboxError::StaleScope);
        }
        let route = choice.view.route;
        let operation = choice.operation;
        self.writer
            .as_mut()
            .ok_or(OutboxError::StaleScope)?
            .store_mut()
            .cancel_never_started(QueueCancel { route, operation })?;
        Ok(CancelledLocal(choice.clone()))
    }
}

fn fresh_view<W: LocalWorkspaceWriter>(
    workspace: &LocalWorkspace<W>,
    ticket: &SelectionTicket,
) -> Result<QueueView> {
    if !workspace.accepts_mount(ticket) {
        return Err(OutboxError::StaleScope);
    }
    let route = workspace
        .mounted
        .as_ref()
        .ok_or(OutboxError::StaleScope)?
        .route;
    let vault = workspace
        .session
        .local_read_permit(route.scope())
        .ok_or(OutboxError::StaleScope)?;
    Ok(QueueView {
        ticket: ticket.clone(),
        vault,
        route,
    })
}

fn current_for<W: LocalWorkspaceWriter>(
    workspace: &LocalWorkspace<W>,
    ticket: &SelectionTicket,
    view: &QueueView,
) -> bool {
    view.allows(ticket)
        && workspace.accepts_mount(ticket)
        && workspace
            .mounted
            .as_ref()
            .is_some_and(|active| active.route == view.route)
        && workspace
            .session
            .local_read_current(&view.vault, view.route.scope())
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use wasabi_domain::{AccountId, ChatId, LinkGeneration, Scope, inbound::AuthorId};

    use super::*;
    use crate::{
        desktop_thread::SavedThreadVisit,
        inbound::{self, Committed, CurrentWindow, EligibleText, InboundStore, ReceivedPage},
        saved_inbox::{
            self, SavedInboxStore, SavedListQuery, SavedRouteCheck, SavedRoutePage,
            StoredDirectRoute,
        },
        session::LinkOwner,
    };

    #[derive(Default)]
    struct Local {
        visible: Cell<bool>,
        cancellable: Cell<bool>,
        cancel_attempts: Cell<usize>,
    }

    struct Fixture {
        owner: LinkOwner,
        route: DirectRoute,
        present: Rc<Local>,
    }

    impl LocalWorkspaceWriter for Fixture {
        fn exact_owner(&self) -> LinkOwner {
            self.owner
        }

        fn recover_before_admit(&mut self) -> Result<()> {
            Ok(())
        }
    }

    impl SavedInboxStore for Fixture {
        fn list_saved(&mut self, request: SavedListQuery) -> saved_inbox::Result<SavedRoutePage> {
            assert!(request.owner() == self.owner);
            Ok(SavedRoutePage {
                rows: vec![StoredDirectRoute {
                    route: self.route,
                    last_saved_ms: 5,
                }],
                next_after: None,
            })
        }

        fn still_saved(&mut self, request: SavedRouteCheck) -> saved_inbox::Result<bool> {
            Ok(self.route == request.route())
        }
    }

    impl InboundStore for Fixture {
        fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
            unreachable!("queue view never captures messages")
        }

        fn read_current(&mut self, _: CurrentWindow) -> inbound::Result<ReceivedPage> {
            unreachable!("queue view is not the message timeline")
        }
    }

    impl PendingQueueStore for Fixture {
        fn list_never_started(&mut self, request: QueueRead) -> Result<StoredQueuedPage> {
            assert_eq!(request.route(), self.route);
            let rows = if self.present.visible.get() && request.after().is_none() {
                vec![StoredQueuedItem {
                    position: QueuePosition::new(1).unwrap(),
                    operation: OperationId::new([8; 16]).unwrap(),
                    body: DirectText::new("owned queued text".into()).unwrap(),
                }]
            } else {
                Vec::new()
            };
            Ok(StoredQueuedPage {
                rows,
                has_more: false,
            })
        }

        fn cancel_never_started(&mut self, request: QueueCancel) -> Result<()> {
            assert_eq!(request.route(), self.route);
            assert_eq!(request.operation(), OperationId::new([8; 16]).unwrap());
            self.present
                .cancel_attempts
                .set(self.present.cancel_attempts.get() + 1);
            if !self.present.cancellable.replace(false) {
                return Err(OutboxError::NotCancellable);
            }
            self.present.visible.set(false);
            Ok(())
        }
    }

    fn fixture() -> (LocalWorkspace<Fixture>, Rc<Local>) {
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
        let present = Rc::new(Local::default());
        present.visible.set(true);
        present.cancellable.set(true);
        let mut workspace = LocalWorkspace::new(owner);
        workspace
            .admit_opened(Fixture {
                owner,
                route,
                present: present.clone(),
            })
            .unwrap();
        (workspace, present)
    }

    fn select(workspace: &mut LocalWorkspace<Fixture>) -> (SelectionTicket, SavedThreadVisit) {
        let page = workspace.list_inbox(None).unwrap();
        workspace
            .open_choice(page.rows()[0].choice().unwrap())
            .unwrap()
            .into_parts()
    }

    #[test]
    fn exact_current_local_choice_does_not_expose_a_started_or_retired_item() {
        let (mut workspace, state) = fixture();
        let (first, _old) = select(&mut workspace);
        let prior = workspace.list_selected_never_started(&first, None).unwrap();
        let old_selection = prior.rows_for(&first)[0]
            .choice_for(&first)
            .unwrap()
            .clone();

        let (current, _visit) = select(&mut workspace);
        assert!(prior.rows_for(&current).is_empty());
        assert!(prior.rows_for(&first).is_empty());
        assert_eq!(
            workspace.cancel_selected_never_started(&current, &old_selection),
            Err(OutboxError::StaleScope),
        );
        assert_eq!(state.cancel_attempts.get(), 0);

        let page = workspace
            .list_selected_never_started(&current, None)
            .unwrap();
        let row = &page.rows_for(&current)[0];
        assert_eq!(
            row.body_for(&current).unwrap().as_str(),
            "owned queued text"
        );
        assert!(row.body_for(&first).is_none());
        let chosen = row.choice_for(&current).unwrap();
        state.cancellable.set(false); // Authoritative claim after view read.
        assert_eq!(
            workspace.cancel_selected_never_started(&current, chosen),
            Err(OutboxError::NotCancellable)
        );
        assert_eq!(state.cancel_attempts.get(), 1);
        workspace.lock();
        assert!(row.body_for(&current).is_none());
        assert!(page.rows_for(&current).is_empty());
        assert_eq!(
            workspace.cancel_selected_never_started(&current, chosen),
            Err(OutboxError::StaleScope)
        );
        assert_eq!(state.cancel_attempts.get(), 1);
    }
    #[test]
    fn empty_page_proves_its_original_cursor_and_live_selection() {
        let (mut workspace, state) = fixture();
        let (ticket, _visit) = select(&mut workspace);
        let first = workspace
            .list_selected_never_started(&ticket, None)
            .unwrap();
        let cursor = QueueCursor {
            view: first.view.clone(),
            after: QueuePosition::new(1).unwrap(),
        };
        state.visible.set(false);
        let empty = workspace
            .list_selected_never_started(&ticket, Some(&cursor))
            .unwrap();
        assert!(empty.is_current_for(&ticket));
        assert!(empty.rows_for(&ticket).is_empty());
        assert!(empty.matches_request(&ticket, Some(&cursor)));
        assert!(!empty.matches_request(&ticket, None));
        assert!(!first.matches_request(&ticket, Some(&cursor)));
        let wrong_position = QueueCursor {
            view: first.view.clone(),
            after: QueuePosition::new(2).unwrap(),
        };
        assert!(!empty.matches_request(&ticket, Some(&wrong_position)));
        let (reselected, _same_chat) = select(&mut workspace);
        assert!(!empty.is_current_for(&reselected));
        assert!(!empty.matches_request(&ticket, Some(&cursor)));
        assert!(matches!(
            workspace.list_selected_never_started(&reselected, Some(&cursor)),
            Err(OutboxError::StaleScope)
        ));
    }

    #[test]
    fn cancellation_receipt_is_opaque_and_only_matches_its_current_original() {
        let (mut workspace, _) = fixture();
        let (ticket, _visit) = select(&mut workspace);
        let page = workspace
            .list_selected_never_started(&ticket, None)
            .unwrap();
        let original = page.rows_for(&ticket)[0].choice_for(&ticket).unwrap();
        let other = QueueChoice {
            view: original.view.clone(),
            operation: OperationId::new([9; 16]).unwrap(),
        };
        let receipt = workspace
            .cancel_selected_never_started(&ticket, original)
            .unwrap();
        assert!(receipt.matches(&ticket, original));
        assert!(!receipt.matches(&ticket, &other));
        assert_eq!(format!("{receipt:?}"), "CancelledLocal { .. }");
        workspace.lock();
        assert!(!receipt.matches(&ticket, original));
    }
}
