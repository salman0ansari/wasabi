use std::{
    cell::{Cell, RefCell},
    future::{poll_fn, ready},
    task::{Poll, Waker},
};

use gpui::{EntityInputHandler, Focusable, TestAppContext, WindowHandle};
use wasabi_application::{
    desktop::{DesktopAccess, DesktopAccount, DesktopRevision, DesktopSnapshot},
    inbound::{self, Committed, CurrentWindow, EligibleText, InboundStore, ReceivedPage},
    local_workspace::{
        LocalWorkspace, LocalWorkspaceWriter,
        enqueue::{ExactDraftIntent, ReviewedDraftQueueStore, ReviewedEnqueueOutcome},
    },
    outbox::{DispatchClaim, Draft, DraftReadStore, EnqueueOutcome, OutboxStore, Snapshot},
    saved_inbox::{
        self, SavedInboxStore, SavedListQuery, SavedRouteCheck, SavedRoutePage, StoredDirectRoute,
    },
    session::LinkOwner,
};
use wasabi_domain::{
    AccountId, ChatId, ContentId, Enqueue, FixedDispatchKey, LinkGeneration, Observation, State,
    inbound::{AuthorId, DirectRoute},
};

use super::*;
use crate::{
    composer::workspace_draft::{DraftDepartureKind, WorkspaceDraftSeed},
    thread::SavedThreadView,
};

const BODY: &str = "  A🙂\nनमस्ते  ";

// This fixture deliberately doesn't use reviewed + 1. The editor must use
// the verified worker tombstone, not compute its own revision.
fn tombstone() -> DraftRevision {
    DraftRevision::new(43).unwrap()
}

#[derive(Default)]
struct HeldReply {
    release: Option<bool>,
    waker: Option<Waker>,
}

impl HeldReply {
    fn release(slot: &Rc<RefCell<Self>>, lose_receipt: bool) {
        let waker = {
            let mut slot = slot.borrow_mut();
            slot.release = Some(lose_receipt);
            slot.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

type Saved = Rc<RefCell<Vec<(Option<DraftRevision>, DirectText)>>>;

struct Fixture {
    owner: LinkOwner,
    route: DirectRoute,
    stored: Option<Draft>,
    commits: Rc<RefCell<Vec<Enqueue>>>,
    saves: Saved,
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
    fn list_saved(&mut self, query: SavedListQuery) -> saved_inbox::Result<SavedRoutePage> {
        assert!(query.owner() == self.owner);
        Ok(SavedRoutePage {
            rows: vec![StoredDirectRoute {
                route: self.route,
                last_saved_ms: 1,
            }],
            next_after: None,
        })
    }

    fn still_saved(&mut self, check: SavedRouteCheck) -> saved_inbox::Result<bool> {
        Ok(check.route() == self.route)
    }
}

impl InboundStore for Fixture {
    fn commit_exact(&mut self, _: EligibleText) -> inbound::Result<Committed> {
        unreachable!("review cannot capture inbound data")
    }

    fn read_current(&mut self, _: CurrentWindow) -> inbound::Result<ReceivedPage> {
        unreachable!("review reads the selected draft only")
    }
}

impl DraftReadStore for Fixture {
    fn read_draft_only(&mut self, scope: Scope) -> Result<Option<Draft>> {
        assert_eq!(scope, self.route.scope());
        Ok(self.stored.clone())
    }
}

impl ReviewedDraftQueueStore for Fixture {
    fn enqueue_exact_reviewed_draft(
        &mut self,
        intent: ExactDraftIntent,
    ) -> Result<ReviewedEnqueueOutcome> {
        let intent = intent.into_enqueue();
        let stored = self.stored.as_ref().unwrap();
        assert_eq!(intent.scope, self.route.scope());
        assert_eq!(intent.draft_revision, Some(stored.revision));
        assert_eq!(Some(&intent.body), stored.body.as_ref());
        assert!(
            !self
                .commits
                .borrow()
                .iter()
                .any(|prior| prior.operation == intent.operation)
        );
        let cleared_revision = if self.commits.borrow().is_empty() {
            tombstone()
        } else {
            DraftRevision::new(stored.revision.get() + 1).unwrap()
        };
        self.commits.borrow_mut().push(intent);
        self.stored = Some(Draft {
            revision: cleared_revision,
            body: None,
        });
        Ok(ReviewedEnqueueOutcome::Queued { cleared_revision })
    }
}

impl OutboxStore for Fixture {
    fn put_draft(
        &mut self,
        scope: Scope,
        expected: Option<DraftRevision>,
        body: DirectText,
    ) -> Result<DraftRevision> {
        assert_eq!(scope, self.route.scope());
        if self.stored.as_ref().map(|draft| draft.revision) != expected {
            return Err(OutboxError::StaleDraft);
        }
        self.saves.borrow_mut().push((expected, body.clone()));
        let revision = DraftRevision::new(expected.map_or(1, |rev| rev.get() + 1)).unwrap();
        self.stored = Some(Draft {
            revision,
            body: Some(body),
        });
        Ok(revision)
    }

    fn enqueue(&mut self, _: Enqueue) -> Result<EnqueueOutcome> {
        unreachable!("review must use the exact draft enqueue only")
    }

    fn claim_next(&mut self, _: Scope, _: ContentId) -> Result<Option<DispatchClaim>> {
        unreachable!("review never claims or dispatches")
    }

    fn observe(&mut self, _: FixedDispatchKey, _: Observation) -> Result<State> {
        unreachable!("review has no provider outcomes")
    }

    fn cancel(&mut self, _: Scope, _: OperationId) -> Result<()> {
        unreachable!("cancel review never touches the local outbox")
    }

    fn recover_interrupted(&mut self) -> Result<usize> {
        unreachable!("fixture verifies explicit initial admission")
    }

    fn snapshot(&mut self, _: Scope) -> Result<Snapshot> {
        unreachable!("no broad snapshot read")
    }
}

#[derive(Clone)]
struct FixturePort {
    actor: Rc<RefCell<LocalWorkspace<Fixture>>>,
    prepares: Rc<Cell<u8>>,
    commits: Rc<RefCell<Vec<Enqueue>>>,
    saves: Saved,
}

impl FixturePort {
    fn new(owner: LinkOwner, route: DirectRoute) -> Self {
        let commits = Rc::new(RefCell::new(Vec::new()));
        let saves = Rc::new(RefCell::new(Vec::new()));
        let mut actor = LocalWorkspace::new(owner);
        actor
            .admit_opened(Fixture {
                owner,
                route,
                stored: Some(Draft {
                    revision: DraftRevision::new(7).unwrap(),
                    body: DirectText::new(BODY.to_owned()),
                }),
                commits: commits.clone(),
                saves: saves.clone(),
            })
            .unwrap();
        Self {
            actor: Rc::new(RefCell::new(actor)),
            prepares: Rc::new(Cell::new(0)),
            commits,
            saves,
        }
    }

    fn open(
        &self,
    ) -> (
        SelectionTicket,
        wasabi_application::desktop_thread::SavedThreadVisit,
    ) {
        let mut actor = self.actor.borrow_mut();
        let page = actor.list_inbox(None).unwrap();
        actor
            .open_choice(page.rows()[0].choice().unwrap())
            .unwrap()
            .into_parts()
    }

    fn port(&self, hold: Option<Rc<RefCell<HeldReply>>>) -> DraftQueuePort {
        let prepare = self.actor.clone();
        let confirm = self.actor.clone();
        let counter = self.prepares.clone();
        DraftQueuePort::new(
            move |ticket, revision, _| {
                let ordinal = counter.get() + 1;
                counter.set(ordinal);
                let op = OperationId::new([ordinal; 16]).unwrap();
                Task::ready(Some(
                    prepare
                        .borrow_mut()
                        .review_selected_draft(&ticket, revision, op)
                        .map(|review| (op, review)),
                ))
            },
            move |ticket, review, body, app| {
                let mut reply = Some(
                    confirm
                        .borrow_mut()
                        .queue_reviewed_draft(&ticket, review, body),
                );
                let Some(hold) = hold.clone() else {
                    return Task::ready(reply);
                };
                app.spawn(async move |_| {
                    poll_fn(move |cx| {
                        let mut held = hold.borrow_mut();
                        match held.release {
                            Some(true) => Poll::Ready(None),
                            Some(false) => Poll::Ready(reply.take()),
                            None => {
                                held.waker = Some(cx.waker().clone());
                                Poll::Pending
                            }
                        }
                    })
                    .await
                })
            },
        )
    }
}

struct Harness {
    mount: WorkspaceDraftMount,
    queue: Entity<WorkspaceDraftQueue>,
    _thread: Entity<SavedThreadView>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .child(self.mount.test_editor())
            .child(self.queue.clone())
    }
}

fn mount(
    cx: &mut TestAppContext,
    hold: Option<Rc<RefCell<HeldReply>>>,
) -> (WindowHandle<Harness>, FixturePort, Scope) {
    let owner = LinkOwner {
        account: AccountId::new([1; 16]).unwrap(),
        generation: LinkGeneration::new(2).unwrap(),
    };
    let scope = Scope {
        account: owner.account,
        generation: owner.generation,
        chat: ChatId::new([3; 16]).unwrap(),
    };
    let route = DirectRoute::new(
        scope,
        AuthorId::new([4; 16]).unwrap(),
        AuthorId::new([5; 16]).unwrap(),
    )
    .unwrap();
    let store = FixturePort::new(owner, route);
    let foreign = FixturePort::new(owner, route);
    let (foreign_ticket, _foreign_visit) = foreign.open();
    let (ticket, visit) = store.open();
    let snapshot = DesktopSnapshot {
        revision: DesktopRevision::new(3),
        access: DesktopAccess::SavedInbox {
            account: DesktopAccount {
                account: owner.account,
                generation: owner.generation,
            },
            selected: Some(scope.chat),
        },
    };
    let prefill = store
        .actor
        .borrow_mut()
        .prefill_selected_draft(&ticket)
        .unwrap();
    let store_for_mount = store.clone();
    let handle = cx.add_window(move |window, cx| {
        let thread =
            SavedThreadView::open(visit, window, Rc::new(|_| Box::pin(ready(None))), cx).unwrap();
        let seed =
            WorkspaceDraftSeed::for_requested_view(snapshot.revision, thread.entity_id(), prefill);
        let mut mount = None;
        let save_actor = store_for_mount.actor.clone();
        let saved_ticket = ticket.clone();
        assert!(WorkspaceDraftMount::install(
            &mut mount,
            snapshot,
            &thread,
            seed,
            move |request, _| Task::ready(
                save_actor
                    .borrow_mut()
                    .save_selected_draft(&saved_ticket, request)
            ),
            window,
            cx
        ));
        let mut mount = mount.unwrap();
        assert!(!mount.install_local_queue(foreign_ticket, foreign.port(None), window, cx));
        assert!(mount.install_local_queue(ticket, store_for_mount.port(hold), window, cx));
        let queue = mount.local_queue.as_ref().unwrap().clone();
        Harness {
            mount,
            queue,
            _thread: thread,
        }
    });
    (handle, store, scope)
}

#[gpui::test]
fn only_the_current_review_of_the_saved_body_can_queue_it(cx: &mut TestAppContext) {
    let (handle, store, scope) = mount(cx, None);

    handle
        .update(cx, |host, window, cx| {
            let editor = host.mount.test_editor();
            let before = host
                .queue
                .read(cx)
                .with_source(cx, |source, _| source)
                .unwrap();
            editor.update(cx, |editor, cx| {
                editor.focus_handle(cx).focus(window, cx);
                editor.replace_and_mark_text_in_range(None, "候補", None, window, cx);
            });
            host.queue.update(cx, |queue, cx| {
                queue.choose(Choice::Review(before), window, cx)
            });
            assert_eq!(store.prepares.get(), 0);
            editor.update(cx, |editor, cx| {
                let mark = editor.marked_text_range(window, cx).unwrap();
                editor.replace_text_in_range(Some(mark), "", window, cx);
            });
            host.queue.update(cx, |queue, cx| {
                let after = queue.with_source(cx, |source, _| source).unwrap();
                queue.choose(Choice::Review(after), window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    let old = handle
        .update(cx, |host, window, cx| {
            host.queue.update(cx, |queue, cx| {
                let Phase::Preview(old, _, review) = &queue.phase else {
                    panic!("real exact preview")
                };
                assert_eq!(review.body_for(&queue.ticket).unwrap().as_str(), BODY);
                assert!(store.commits.borrow().is_empty());
                let old = *old;
                queue.choose(Choice::Cancel(old), window, cx);
                let source = queue.with_source(cx, |source, _| source).unwrap();
                queue.choose(Choice::Review(source), window, cx);
                old
            })
        })
        .unwrap();
    cx.run_until_parked();

    handle
        .update(cx, |host, window, cx| {
            host.queue.update(cx, |queue, cx| {
                let Phase::Preview(current, ..) = queue.phase else {
                    panic!("new review")
                };
                assert!(old != current);
                queue.choose(Choice::Confirm(old), window, cx);
                assert!(store.commits.borrow().is_empty());
                queue.choose(Choice::Confirm(current), window, cx);
                queue.choose(Choice::Confirm(current), window, cx);
                assert_eq!(store.commits.borrow().len(), 1);
            })
        })
        .unwrap();
    cx.run_until_parked();

    handle
        .update(cx, |host, _, cx| {
            assert!(matches!(
                host.queue.read(cx).phase,
                Phase::Committed(revision) if revision == tombstone()
            ));
            assert!(
                host.mount
                    .test_editor()
                    .read(cx)
                    .committed_draft(scope)
                    .is_none()
            );
        })
        .unwrap();
    assert_eq!(store.prepares.get(), 2);
    assert_eq!(store.commits.borrow()[0].body.as_str(), BODY);
    assert_eq!(
        store.commits.borrow()[0].operation,
        OperationId::new([2; 16]).unwrap()
    );

    // Editing alone never rearms a committed review. A new actual explicit
    // save opens another review, still without implicitly queueing anything.
    let next = "A new saved draft";
    handle
        .update(cx, |host, window, cx| {
            let editor = host.mount.test_editor();
            editor.update(cx, |editor, cx| {
                editor.focus_handle(cx).focus(window, cx);
                editor.replace_text_in_range(None, next, window, cx);
            });
            assert!(matches!(host.queue.read(cx).phase, Phase::Committed(_)));
            editor.update(cx, |editor, cx| {
                assert!(editor.request_draft_save(None, window, cx))
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(store.saves.borrow()[0].0, Some(tombstone()));
    assert_eq!(store.prepares.get(), 2);
    assert_eq!(store.commits.borrow().len(), 1);
    handle
        .update(cx, |host, window, cx| {
            host.queue.update(cx, |queue, cx| {
                assert!(matches!(queue.phase, Phase::Idle));
                let source = queue.with_source(cx, |source, _| source).unwrap();
                assert!(source.revision.get() > tombstone().get());
                queue.choose(Choice::Review(source), window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(store.commits.borrow().len(), 1);
    handle
        .update(cx, |host, window, cx| {
            host.queue.update(cx, |queue, cx| {
                let Phase::Preview(request, _, review) = &queue.phase else {
                    panic!("separate new review")
                };
                assert_eq!(review.body_for(&queue.ticket).unwrap().as_str(), next);
                queue.choose(Choice::Confirm(*request), window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    let commits = store.commits.borrow();
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[1].body.as_str(), next);
    assert_ne!(commits[0].operation, commits[1].operation);
}

#[gpui::test]
fn matching_tombstone_preserves_new_edits_and_preedit_and_unknown_keeps_save_fenced(
    cx: &mut TestAppContext,
) {
    for lose_receipt in [false, true] {
        let held = Rc::new(RefCell::new(HeldReply::default()));
        let (handle, store, scope) = mount(cx, Some(held.clone()));

        handle
            .update(cx, |host, window, cx| {
                host.queue.update(cx, |queue, cx| {
                    let source = queue.with_source(cx, |source, _| source).unwrap();
                    queue.choose(Choice::Review(source), window, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();

        handle
            .update(cx, |host, window, cx| {
                host.queue.update(cx, |queue, cx| {
                    let Phase::Preview(current, ..) = queue.phase else {
                        panic!("exact review")
                    };
                    queue.choose(Choice::Confirm(current), window, cx);
                });
                let editor = host.mount.test_editor();
                editor.update(cx, |editor, cx| {
                    editor.focus_handle(cx).focus(window, cx);
                    editor.replace_text_in_range(None, "new", window, cx);
                    assert!(!editor.request_draft_save(None, window, cx));
                    editor.replace_and_mark_text_in_range(None, "候補", None, window, cx);
                });
                assert_eq!(
                    host.mount.departure_review(cx).unwrap().kind(),
                    DraftDepartureKind::Composing
                );
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(store.commits.borrow().len(), 1);
        assert!(store.saves.borrow().is_empty());

        HeldReply::release(&held, lose_receipt);
        cx.run_until_parked();
        handle
            .update(cx, |host, window, cx| {
                host.mount.test_editor().update(cx, |editor, cx| {
                    assert_eq!(
                        editor.committed_draft(scope).unwrap().as_str(),
                        format!("{BODY}new")
                    );
                    let mark = editor
                        .marked_text_range(window, cx)
                        .expect("queue callback must not consume IME");
                    assert!(!editor.request_draft_save(None, window, cx));
                    editor.replace_text_in_range(Some(mark), "", window, cx);
                    assert_eq!(editor.request_draft_save(None, window, cx), !lose_receipt);
                });
            })
            .unwrap();
        cx.run_until_parked();
        if lose_receipt {
            assert!(store.saves.borrow().is_empty());
            handle
                .update(cx, |host, _, cx| {
                    assert_eq!(
                        host.mount.departure_review(cx).unwrap().kind(),
                        DraftDepartureKind::QueueUnconfirmed
                    );
                    assert!(matches!(
                        host.queue.read(cx).phase,
                        Phase::Settled(
                            "Queue result unconfirmed. Reopen this chat to refresh the saved draft."
                        )
                    ));
                })
                .unwrap();
        } else {
            let saves = store.saves.borrow();
            assert_eq!(saves.len(), 1);
            assert_eq!(saves[0].0, Some(tombstone()));
            assert_eq!(saves[0].1.as_str(), format!("{BODY}new"));
        }
    }
}
