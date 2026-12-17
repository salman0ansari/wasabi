//! TestPlatform plus the real bounded actor, using only this owned fixture.
//! No thread, provider, filesystem/database, or display backend is started.
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context as PollContext, Poll, Waker},
};

use gpui::{KeyUpEvent, Keystroke, PlatformInput, TestAppContext, WindowHandle, size};
use wasabi_application::{
    desktop::DesktopAccount,
    inbound::{
        self, Committed, CurrentWindow, EligibleText, InboundStore, LocalMessageId, ReceivedPage,
        ReceivedRow,
    },
    local_workspace::{
        LocalWorkspace, LocalWorkspaceWriter,
        bridge::{Pending, PendingQueueBridge, Step, bounded_with_stop_drafts_queue_and_pending},
        enqueue::{ExactDraftIntent, ReviewedDraftQueueStore, ReviewedEnqueueOutcome},
        pending_queue::{
            PendingQueueStore, QueueCancel, QueuePosition, QueueRead, StoredQueuedItem,
            StoredQueuedPage,
        },
    },
    outbox::{DispatchClaim, Draft, DraftReadStore, EnqueueOutcome, OutboxStore, Snapshot},
    saved_inbox::{
        self, SavedDirectChoice, SavedInboxStore, SavedListQuery, SavedRouteCheck, SavedRoutePage,
        StoredDirectRoute,
    },
    session::LinkOwner,
};
use wasabi_domain::{
    AccountId, ChatId, ContentId, DirectText, DraftRevision, Enqueue, FixedDispatchKey,
    LinkGeneration, Observation, OperationId, Scope, State,
    inbound::{AuthorId, DirectRoute},
};

use super::*;

pub(crate) struct Data {
    rows: [(State, &'static str); 3],
    pub(crate) reads: usize,
    pub(crate) cancelled: Vec<OperationId>,
}

pub(crate) struct Writer {
    owner: LinkOwner,
    route: DirectRoute,
    data: Arc<Mutex<Data>>,
    native_mount: bool,
}

impl LocalWorkspaceWriter for Writer {
    fn exact_owner(&self) -> LinkOwner {
        self.owner
    }

    fn recover_before_admit(&mut self) -> outbox::Result<()> {
        Ok(())
    }
}

impl SavedInboxStore for Writer {
    fn list_saved(&mut self, req: SavedListQuery) -> saved_inbox::Result<SavedRoutePage> {
        assert!(req.owner() == self.owner);
        Ok(SavedRoutePage {
            rows: vec![StoredDirectRoute {
                route: self.route,
                last_saved_ms: 7,
            }],
            next_after: None,
        })
    }

    fn still_saved(&mut self, req: SavedRouteCheck) -> saved_inbox::Result<bool> {
        Ok(req.route() == self.route)
    }
}

impl InboundStore for Writer {
    fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
        unreachable!("the fixture never captures messages")
    }

    fn read_current(&mut self, _: CurrentWindow) -> inbound::Result<ReceivedPage> {
        assert!(
            self.native_mount,
            "opening an outbox directly reads no timeline"
        );
        Ok(ReceivedPage {
            rows: vec![ReceivedRow {
                id: LocalMessageId::new(1).unwrap(),
                body: DirectText::new("Owned saved conversation".into()).unwrap(),
                created_ms: 7,
            }],
            older: None,
        })
    }
}

impl OutboxStore for Writer {
    fn put_draft(
        &mut self,
        _: Scope,
        _: Option<DraftRevision>,
        _: DirectText,
    ) -> outbox::Result<DraftRevision> {
        unreachable!("this UI never writes a draft")
    }

    fn enqueue(&mut self, _: Enqueue) -> outbox::Result<EnqueueOutcome> {
        unreachable!("this UI never enqueues")
    }

    fn claim_next(&mut self, _: Scope, _: ContentId) -> outbox::Result<Option<DispatchClaim>> {
        unreachable!("listing and cancellation never claim or dispatch")
    }

    fn observe(&mut self, _: FixedDispatchKey, _: Observation) -> outbox::Result<State> {
        unreachable!("there is no provider")
    }

    fn cancel(&mut self, _: Scope, _: OperationId) -> outbox::Result<()> {
        unreachable!("the app must cancel only through its selected-route-aware command")
    }

    fn recover_interrupted(&mut self) -> outbox::Result<usize> {
        unreachable!("the fixture admits this exact writer independently")
    }

    fn snapshot(&mut self, _: Scope) -> outbox::Result<Snapshot> {
        unreachable!("no whole-queue or timeline snapshot")
    }
}

impl DraftReadStore for Writer {
    fn read_draft_only(&mut self, scope: Scope) -> outbox::Result<Option<Draft>> {
        assert!(self.native_mount && scope == self.route.scope());
        Ok(None)
    }
}

impl ReviewedDraftQueueStore for Writer {
    fn enqueue_exact_reviewed_draft(
        &mut self,
        _: ExactDraftIntent,
    ) -> outbox::Result<ReviewedEnqueueOutcome> {
        unreachable!("the outbox does not queue new items")
    }
}

impl PendingQueueStore for Writer {
    fn list_never_started(&mut self, req: QueueRead) -> outbox::Result<StoredQueuedPage> {
        assert_eq!(req.route(), self.route);
        assert!(req.after().is_none());
        let mut data = self.data.lock().unwrap();
        data.reads += 1;
        let mut rows = Vec::new();
        for (index, &(state, body)) in data.rows.iter().enumerate() {
            if state == State::Queued {
                rows.push(StoredQueuedItem {
                    position: QueuePosition::new(i64::try_from(index + 1).unwrap()).unwrap(),
                    operation: op(index),
                    body: DirectText::new(body.to_owned()).unwrap(),
                });
            }
        }
        assert!(rows.len() <= PAGE_SIZE);
        Ok(StoredQueuedPage {
            rows,
            has_more: false,
        })
    }

    fn cancel_never_started(&mut self, req: QueueCancel) -> outbox::Result<()> {
        assert_eq!(req.route(), self.route);
        let index = (0..3)
            .find(|&index| op(index) == req.operation())
            .ok_or(OutboxError::NotCancellable)?;
        let mut data = self.data.lock().unwrap();
        if data.rows[index].0 != State::Queued {
            return Err(OutboxError::NotCancellable);
        }
        data.rows[index].0 = State::Cancelled;
        data.cancelled.push(req.operation());
        Ok(())
    }
}

fn op(index: usize) -> OperationId {
    OperationId::new([u8::try_from(10 + index).unwrap(); 16]).unwrap()
}

pub(crate) fn owned_workspace(
    native_mount: bool,
) -> (LocalWorkspace<Writer>, Arc<Mutex<Data>>, DesktopAccount) {
    let owner = LinkOwner {
        account: AccountId::new([1; 16]).unwrap(),
        generation: LinkGeneration::new(3).unwrap(),
    };
    let route = DirectRoute::new(
        Scope {
            account: owner.account,
            generation: owner.generation,
            chat: ChatId::new([5; 16]).unwrap(),
        },
        AuthorId::new([6; 16]).unwrap(),
        AuthorId::new([7; 16]).unwrap(),
    )
    .unwrap();
    let data = Arc::new(Mutex::new(Data {
        rows: [
            (State::Queued, "first owned text"),
            (State::Unknown, "not part of this view"),
            (State::Queued, "second owned text"),
        ],
        reads: 0,
        cancelled: Vec::new(),
    }));
    let mut workspace = LocalWorkspace::new(owner);
    workspace
        .admit_opened(Writer {
            owner,
            route,
            data: data.clone(),
            native_mount,
        })
        .unwrap();
    (
        workspace,
        data,
        DesktopAccount {
            account: owner.account,
            generation: owner.generation,
        },
    )
}

fn owner() -> (
    PendingQueueBridge<Writer>,
    Arc<Mutex<Data>>,
    SavedDirectChoice,
) {
    let (mut workspace, data, _) = owned_workspace(false);
    let page = workspace.list_inbox(None).unwrap();
    let choice = page.rows()[0].choice().unwrap().clone();
    (
        bounded_with_stop_drafts_queue_and_pending(workspace, || {
            unreachable!("listing and cancellation never allocate an operation")
        }),
        data,
        choice,
    )
}

fn settled<T>(mut pending: Pending<T>) -> T {
    match Pin::new(&mut pending).poll(&mut PollContext::from_waker(Waker::noop())) {
        Poll::Ready(Ok(value)) => value,
        _ => panic!("the owned actor did not settle its requested step"),
    }
}

struct Host(Entity<LocalOutboxView>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

fn paint(window: WindowHandle<Host>, cx: &mut TestAppContext) {
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, app| window.draw(app).clear(app))
        .unwrap();
}

fn keyboard(
    window: WindowHandle<Host>,
    cx: &mut TestAppContext,
    button: impl FnOnce(&LocalOutboxView) -> &FocusHandle,
) {
    window
        .update(cx, |host, window, cx| {
            let focus = button(host.0.read(cx)).clone();
            window.focus(&focus, cx);
        })
        .unwrap();
    paint(window, cx);
    enter(window, cx);
}

// The TestPlatform's simulate_keystrokes sends key-down only. Native Div
// activation requires the release on the same still-focused control.
fn enter(window: WindowHandle<Host>, cx: &mut TestAppContext) {
    let os = cx.read(|cx| cx.platform_info().os);
    let keystroke = Keystroke::parse_with_os("enter", os).unwrap();
    cx.simulate_keystrokes(window.into(), "enter");
    cx.update_window(window.into(), |_, window, cx| {
        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    })
    .unwrap();
}

#[gpui::test]
fn local_outbox_activates_one_exact_cancel_and_retires_a_ready_same_chat_reply(
    cx: &mut TestAppContext,
) {
    let (mut bridge, data, selected) = owner();
    let opened = bridge.inbox.open(selected.clone()).unwrap();
    assert_eq!(bridge.pump.try_step(), Step::Ran);
    let (ticket, _visit) = settled(opened)
        .unwrap()
        .into_matching_choice(&selected)
        .unwrap();
    assert_eq!(bridge.pump.try_step(), Step::Idle);
    assert_eq!(data.lock().unwrap().reads, 0);

    // The explicit action mounts the child; selecting the chat did not read it.
    let pending = bridge.pending.clone();
    let stop = bridge.stop.clone();
    let window = cx.open_window(size(px(480.), px(520.)), move |window, cx| {
        Host(LocalOutboxView::open(ticket, pending, stop, window, cx).unwrap())
    });
    assert_eq!(bridge.pump.try_step(), Step::Ran);
    assert_eq!(bridge.pump.try_step(), Step::Idle);
    assert_eq!(data.lock().unwrap().reads, 1);
    paint(window, cx);
    window
        .update(cx, |host, window, cx| {
            let view = host.0.read(cx);
            assert!(view.close.is_focused(window));
            let rows = view.page.as_ref().unwrap().rows_for(&view.selected);
            let text: Vec<_> = rows
                .iter()
                .map(|row| row.body_for(&view.selected).unwrap().as_str())
                .collect();
            assert_eq!(text, ["first owned text", "second owned text"]);
        })
        .unwrap();

    keyboard(window, cx, |view| &view.rows[0]);
    assert_eq!(bridge.pump.try_step(), Step::Idle);
    paint(window, cx);
    window
        .update(cx, |host, window, cx| {
            let view = host.0.read(cx);
            assert!(view.phase == Phase::Review(0));
            assert!(view.keep.is_focused(window));
        })
        .unwrap();
    // Keyboard activation on the safe default returns to the list.
    enter(window, cx);
    assert_eq!(bridge.pump.try_step(), Step::Idle);
    assert!(data.lock().unwrap().cancelled.is_empty());
    window
        .update(cx, |host, _, cx| {
            assert!(host.0.read(cx).phase == Phase::Idle);
        })
        .unwrap();

    keyboard(window, cx, |view| &view.rows[0]);
    keyboard(window, cx, |view| &view.confirm);
    assert!(data.lock().unwrap().cancelled.is_empty());
    assert_eq!(bridge.pump.try_step(), Step::Ran);
    assert_eq!(bridge.pump.try_step(), Step::Idle);
    assert_eq!(data.lock().unwrap().cancelled, [op(0)]);
    assert_eq!(data.lock().unwrap().rows[1].0, State::Unknown);
    assert_eq!(data.lock().unwrap().rows[2].0, State::Queued);
    paint(window, cx);
    window
        .update(cx, |host, _, cx| {
            let view = host.0.read(cx);
            assert!(view.choice(0).is_none());
            assert!(view.choice(1).is_some());
            assert_eq!(
                view.message,
                Some("Cancelled in the local outbox before it started.")
            );
        })
        .unwrap();

    // Deliver a genuine new page containing the surviving text to its
    // Pending slot, but replace this visit before GPUI takes the response.
    keyboard(window, cx, |view| &view.refresh);
    assert_eq!(bridge.pump.try_step(), Step::Ran);
    assert_eq!(data.lock().unwrap().reads, 2);
    let opened = bridge.inbox.open(selected.clone()).unwrap();
    assert_eq!(bridge.pump.try_step(), Step::Ran);
    let (replacement, _same_chat) = settled(opened)
        .unwrap()
        .into_matching_choice(&selected)
        .unwrap();
    assert!(replacement.is_current());
    paint(window, cx);
    window
        .update(cx, |host, window, cx| {
            host.0.update(cx, |old, cx| {
                assert!(!old.is_current(window));
                assert!(old.phase == Phase::Retired);
                assert!(old.page.is_none());
                assert!(old.choice(0).is_none());
                old.choose(old.serial, Action::ConfirmCancel, window, cx);
                old.choose(old.serial, Action::Refresh, window, cx);
            });
        })
        .unwrap();
    assert_eq!(bridge.pump.try_step(), Step::Idle);
    assert_eq!(data.lock().unwrap().reads, 2);
    assert_eq!(data.lock().unwrap().cancelled, [op(0)]);
}
