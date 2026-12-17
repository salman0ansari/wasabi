//! Foreground mount for the serial owner's saved Inbox. No storage or SDK.

mod client;
pub(crate) mod departure;
mod lock;
pub(crate) mod outbox_panel;
pub mod owner;
pub(crate) mod prefill;
mod reviewed_queue;
use std::{future::Future, pin::Pin, rc::Rc};

use gpui::{Context, Entity, EntityId, FocusHandle, Subscription, Task, Window, WindowId};
use wasabi_application::{
    desktop::{DesktopAccess, DesktopAccount, DesktopRevision, DesktopSnapshot},
    desktop_draft::{SaveDraft, SaveDraftReply, actor::DraftPrefill},
    desktop_thread::{PageReply, PageRequest},
    local_workspace::{
        AcceptedInboxPage, MountedThread, SelectionTicket,
        bridge::{PendingQueueRequests, QueueRequests, WorkspaceStop},
    },
    saved_inbox::{SavedDirectChoice, SavedInboxCursor},
};

use crate::{
    WorkspaceView,
    saved_inbox::{InboxAction, InboxRequest, InboxRequestId, SavedInboxNavigator},
    thread::{ReadSavedPage, SavedThreadView},
};

pub type Reply<T> = Pin<Box<dyn Future<Output = Option<T>> + 'static>>;

/// Foreground adapters enqueue on the same admitted application's owner.
/// They never open or share a writer on the GPUI thread. None means that
/// this exact request could not be completed; no default route is tried.
pub type ListSavedInbox = Rc<dyn Fn(Option<SavedInboxCursor>) -> Reply<AcceptedInboxPage>>;
pub type OpenSavedInbox =
    Rc<dyn Fn(SavedDirectChoice, DesktopRevision) -> Reply<OpenedConversation>>;
pub type ReadSelectedPage = Rc<dyn Fn(SelectionTicket, PageRequest) -> Reply<PageReply>>;

#[derive(Clone)]
pub struct SavedInboxPort {
    pub list: ListSavedInbox,
    pub open: OpenSavedInbox,
    draft: Option<SelectedDraftPort>,
    pending_outbox: Option<PendingQueueRequests>,
    owner: Option<DesktopOwnerLease>,
}

type ReadSelectedDraft = Rc<dyn Fn(SelectionTicket) -> Reply<DraftPrefill>>;
type SaveSelectedDraft = Rc<dyn Fn(SelectionTicket, SaveDraft) -> Reply<SaveDraftReply>>;

#[derive(Clone)]
struct SelectedDraftPort {
    prefill: ReadSelectedDraft,
    save: SaveSelectedDraft,
    reviewed_queue: Option<QueueRequests>,
}

#[derive(Clone)]
struct DesktopOwnerLease {
    identity: Rc<()>,
    stop: WorkspaceStop,
}

impl SavedInboxPort {
    fn current(&self) -> bool {
        self.owner
            .as_ref()
            .is_none_or(|owner| !owner.stop.is_requested())
    }
}

/// Actual selection returned after the serial owner validated the original
/// choice. The reader also has to post the PageRequest to that same owner.
pub struct OpenedConversation {
    pub mount: MountedThread,
    pub snapshot: DesktopSnapshot,
    pub read: ReadSelectedPage,
}

pub(crate) struct NativeInbox {
    pub(crate) navigator: Entity<SavedInboxNavigator>,
    window: WindowId,
    account: DesktopAccount,
    port: SavedInboxPort,
    lock_focus: Option<FocusHandle>,
    _events: Subscription,
    pending: Option<InboxRequestId>,
    opening_thread: bool,
    task: Option<Task<()>>,
}

enum ResultForRequest {
    Page(Option<AcceptedInboxPage>),
    Open(SavedDirectChoice, Option<Box<OpenedConversation>>),
}

impl NativeInbox {
    pub(crate) fn opening_thread(&self) -> bool {
        self.opening_thread
    }

    pub(crate) fn current(
        &self,
        access: DesktopAccess,
        window: &Window,
        cx: &Context<WorkspaceView>,
    ) -> bool {
        self.window == window.window_handle().window_id()
            && self.port.current()
            && saved_account(access) == Some(self.account)
            && self.navigator.read(cx).is_current()
    }

    pub(crate) fn cancel(&mut self, cx: &mut Context<WorkspaceView>) {
        self.task.take();
        self.opening_thread = false;
        if let Some(id) = self.pending.take() {
            self.navigator.update(cx, |list, cx| list.cancel(id, cx));
        }
    }

    pub(crate) fn retire(self, cx: &mut Context<WorkspaceView>) {
        // Drop the subscription and any unfinished callback with the mount.
        self.navigator.update(cx, |list, cx| list.retire(cx));
    }
}

pub(crate) fn saved_account(access: DesktopAccess) -> Option<DesktopAccount> {
    match access {
        DesktopAccess::SavedInbox { account, .. } | DesktopAccess::EmptyInbox { account } => {
            Some(account)
        }
        _ => None,
    }
}

impl WorkspaceView {
    /// Mount an explicitly obtained page from this vault, including an
    /// authenticated empty page. Unlinked/locked default startup cannot use it.
    fn show_saved_inbox(
        &mut self,
        expected: DesktopRevision,
        initial: AcceptedInboxPage,
        port: SavedInboxPort,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(account) = saved_account(self.snapshot.access) else {
            return false;
        };
        if expected != self.snapshot.revision
            || !port.current()
            || (matches!(self.snapshot.access, DesktopAccess::EmptyInbox { .. })
                && (!initial.rows().is_empty() || initial.next().is_some()))
        {
            return false;
        }
        let Some(navigator) = SavedInboxNavigator::open(initial, account, window, cx) else {
            return false;
        };
        let events = cx.subscribe_in(&navigator, window, |view, from, event, window, cx| {
            view.request_saved_inbox(from, event, window, cx);
        });
        self.retire_saved_inbox(cx);
        self.retire_saved_thread(cx);
        self.saved_inbox = Some(NativeInbox {
            navigator,
            window: window.window_handle().window_id(),
            account,
            lock_focus: port.owner.as_ref().map(|_| cx.focus_handle()),
            port,
            _events: events,
            pending: None,
            opening_thread: false,
            task: None,
        });
        cx.notify();
        true
    }

    pub(crate) fn retire_saved_inbox(&mut self, cx: &mut Context<Self>) {
        if let Some(inbox) = self.saved_inbox.take() {
            inbox.retire(cx);
        }
    }

    fn request_saved_inbox(
        &mut self,
        emitter: &Entity<SavedInboxNavigator>,
        event: &InboxRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(inbox) = self.saved_inbox.as_ref() else {
            return;
        };
        if inbox.navigator.entity_id() != emitter.entity_id()
            || inbox.pending.is_some()
            || !inbox.current(self.snapshot.access, window, cx)
            || !emitter.read(cx).matches_pending(event.id)
        {
            return;
        }
        if matches!(&event.action, InboxAction::Open(_)) {
            self.retire_local_outbox(cx);
        }
        if self.defer_inbox_open(emitter, event, window, cx) {
            return;
        }
        self.admit_saved_inbox(emitter, event, window, cx);
    }

    pub(crate) fn admit_saved_inbox(
        &mut self,
        emitter: &Entity<SavedInboxNavigator>,
        event: &InboxRequest,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(inbox) = self.saved_inbox.as_mut() else {
            return;
        };
        if inbox.navigator.entity_id() != emitter.entity_id()
            || inbox.pending.is_some()
            || !inbox.current(self.snapshot.access, window, cx)
            || !inbox.navigator.read(cx).matches_pending(event.id)
        {
            return;
        }
        if matches!(&event.action, InboxAction::Open(_))
            && !inbox.navigator.read(cx).accepts_open(event.id)
        {
            return;
        }

        let expected = self.snapshot.revision;
        let id = event.id;
        let child = emitter.entity_id();
        let action = event.action.clone();
        let port = inbox.port.clone();
        inbox.pending = Some(id);
        inbox.opening_thread = matches!(&action, InboxAction::Open(_));
        inbox.task = Some(cx.spawn_in(window, async move |weak, cx| {
            let done = match action {
                InboxAction::FirstPage => ResultForRequest::Page((port.list)(None).await),
                InboxAction::NextPage(cursor) => {
                    ResultForRequest::Page((port.list)(Some(cursor)).await)
                }
                InboxAction::Open(choice) => {
                    let opened = (port.open)(choice.clone(), expected).await.map(Box::new);
                    ResultForRequest::Open(choice, opened)
                }
            };
            weak.update_in(cx, |view, window, cx| {
                view.complete_saved_inbox(
                    RequestCompletion {
                        child,
                        id,
                        expected,
                        done,
                    },
                    window,
                    cx,
                )
            })
            .ok();
        }));
        cx.notify();
    }

    fn complete_saved_inbox(
        &mut self,
        completion: RequestCompletion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let RequestCompletion {
            child,
            id,
            expected,
            done,
        } = completion;
        let Some(inbox) = self.saved_inbox.as_mut() else {
            return;
        };
        if inbox.navigator.entity_id() != child || inbox.pending != Some(id) {
            return;
        }
        inbox.pending = None;
        inbox.opening_thread = false;
        cx.notify();
        let navigator = inbox.navigator.clone();
        if expected != self.snapshot.revision || !inbox.current(self.snapshot.access, window, cx) {
            navigator.update(cx, |list, cx| list.cancel(id, cx));
            return;
        }
        let accepted = match done {
            ResultForRequest::Page(Some(page)) => {
                navigator.update(cx, |list, cx| list.apply_page(id, page, cx))
            }
            ResultForRequest::Open(choice, Some(opened)) => {
                self.install_conversation(&navigator, id, &choice, *opened, window, cx)
            }
            _ => false,
        };
        if !accepted {
            navigator.update(cx, |list, cx| list.fail(id, cx));
        }
    }

    fn install_conversation(
        &mut self,
        navigator: &Entity<SavedInboxNavigator>,
        id: InboxRequestId,
        choice: &SavedDirectChoice,
        opened: OpenedConversation,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !navigator.read(cx).accepts_open(id) {
            return false;
        }
        let OpenedConversation {
            mount,
            snapshot,
            read,
        } = opened;
        let Some((ticket, visit)) = mount.into_matching_choice(choice) else {
            return false;
        };
        let DesktopAccess::SavedInbox {
            account,
            selected: Some(chat),
        } = snapshot.access
        else {
            return false;
        };
        let scope = visit.scope();
        let mut next = self.snapshot;
        if !ticket.is_current()
            || scope.account != account.account
            || scope.generation != account.generation
            || scope.chat != chat
            || !next.advance(snapshot)
        {
            return false;
        }

        // Retiring the old projection never clears the expected pending
        // open. Nothing attaches or highlights the returned choice unless
        // both this mounted child and the exact live app receipt still agree.
        let exact_ticket = ticket.clone();
        let reader: ReadSavedPage = Rc::new(move |request| {
            if exact_ticket.is_current() {
                read(exact_ticket.clone(), request)
            } else {
                Box::pin(async { None })
            }
        });
        let Some(thread) = SavedThreadView::open(visit, window, reader, cx) else {
            return false;
        };
        self.retire_saved_thread(cx);
        if !navigator.update(cx, |list, cx| list.finish_open(id, cx)) {
            thread.update(cx, |thread, cx| thread.retire(cx));
            return false;
        }
        self.snapshot = next;
        self.saved_thread = Some(thread);
        self.saved_selection = Some(ticket);
        self.load_selected_draft(window, cx);
        cx.notify();
        true
    }
}

struct RequestCompletion {
    child: EntityId,
    id: InboxRequestId,
    expected: DesktopRevision,
    done: ResultForRequest,
}

pub(crate) fn current_selection(ticket: Option<&SelectionTicket>) -> bool {
    ticket.is_some_and(SelectionTicket::is_current)
}
