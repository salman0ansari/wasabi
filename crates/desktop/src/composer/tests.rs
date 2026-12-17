use super::*;
use gpui::{Entity, TestAppContext};
use wasabi_domain::outbox::{AccountId, ChatId, LinkGeneration};

fn scope() -> Scope {
    Scope {
        account: AccountId::new([1; 16]).unwrap(),
        generation: LinkGeneration::new(1).unwrap(),
        chat: ChatId::new([2; 16]).unwrap(),
    }
}

struct EditorHost {
    child: Entity<Composer>,
    other: FocusHandle,
}

impl Render for EditorHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(240.))
            .child(div().track_focus(&self.other))
            .child(self.child.clone())
    }
}

fn host(window: &mut Window, cx: &mut Context<EditorHost>, initial: &str) -> EditorHost {
    let draft = DirectText::new(initial.to_owned()).unwrap();
    let child = Composer::open(scope(), Some(&draft), window, cx).unwrap();
    let focus = child.read(cx).focus.clone();
    focus.focus(window, cx);
    EditorHost {
        child,
        other: cx.focus_handle(),
    }
}

#[gpui::test]
fn multiline_key_events_edit_focused_committed_draft(cx: &mut TestAppContext) {
    cx.update(bind_editor_keys);
    let handle = cx.add_window(|window, cx| host(window, cx, "first\n🇮🇳"));
    cx.run_until_parked();
    handle
        .update(cx, |host, window, cx| {
            host.child.update(cx, |editor, cx| {
                let bounds = editor.layout.as_ref().unwrap().element_bounds();
                let first = editor.bounds_for_range(0..0, bounds, window, cx).unwrap();
                let second = editor.bounds_for_range(6..6, bounds, window, cx).unwrap();
                assert!(second.top() > first.top());
                let hit = gpui::point(second.left(), second.top() + px(3.));
                assert_eq!(editor.character_index_for_point(hit, window, cx), Some(6));
            });
        })
        .unwrap();
    cx.simulate_keystrokes(handle.into(), "backspace backspace backspace enter");
    handle
        .update(cx, |host, window, cx| {
            host.child.update(cx, |editor, window_cx| {
                assert_eq!(editor.committed_draft(scope()).unwrap().as_str(), "firs\n");
                editor.replace_text_in_range(None, "दूसरी पंक्ति", window, window_cx);
                assert_eq!(
                    editor.committed_draft(scope()).unwrap().as_str(),
                    "firs\nदूसरी पंक्ति"
                );
                let foreign = Scope {
                    generation: LinkGeneration::new(2).unwrap(),
                    ..scope()
                };
                assert_eq!(editor.committed_draft(foreign), None);
            });
        })
        .unwrap();

    // No global or half-focused input changes can affect the editor.
    handle
        .update(cx, |host, window, cx| host.other.focus(window, cx))
        .unwrap();
    cx.run_until_parked();
    cx.simulate_keystrokes(handle.into(), "backspace enter");
    handle
        .update(cx, |host, _, cx| {
            assert_eq!(
                host.child
                    .read(cx)
                    .committed_draft(scope())
                    .unwrap()
                    .as_str(),
                "firs\nदूसरी पंक्ति"
            );
        })
        .unwrap();
}

#[gpui::test]
fn ime_commit_cancel_and_stale_selection_are_scope_exact(cx: &mut TestAppContext) {
    cx.update(bind_editor_keys);
    let handle = cx.add_window(|window, cx| host(window, cx, "A🙂語"));
    cx.run_until_parked();
    handle
        .update(cx, |host, window, cx| {
            host.child.update(cx, |editor, cx| {
                editor.set_selected_text_range(1..3, window, cx);
                editor.replace_and_mark_text_in_range(None, "にほ", Some(0..2), window, cx);
                assert_eq!(editor.marked_text_range(window, cx), Some(1..3));
                assert_eq!(editor.committed_draft(scope()).unwrap().as_str(), "A🙂語");
                let mut adjusted = None;
                assert_eq!(
                    editor
                        .text_for_range(0..4, &mut adjusted, window, cx)
                        .as_deref(),
                    Some("Aにほ語")
                );
                assert_eq!(adjusted, Some(0..4));
                editor.replace_text_in_range(Some(0..2), "wrong span", window, cx);
                assert_eq!(editor.marked_text_range(window, cx), Some(1..3));
            });
        })
        .unwrap();
    cx.simulate_keystrokes(handle.into(), "enter backspace");
    handle
        .update(cx, |host, window, cx| {
            host.child.update(cx, |editor, cx| {
                assert_eq!(editor.committed_draft(scope()).unwrap().as_str(), "A🙂語");
                assert_eq!(editor.marked_text_range(window, cx), Some(1..3));
                // Pinned Wayland clears a mark via an empty replacement of exactly
                // its visible span; the original selected emoji must survive.
                editor.replace_text_in_range(Some(1..3), "", window, cx);
                assert_eq!(editor.marked_text_range(window, cx), None);
                assert_eq!(
                    editor.selected_text_range(false, window, cx).unwrap().range,
                    1..3
                );
                let mut adjusted = None;
                assert_eq!(
                    editor
                        .text_for_range(2..3, &mut adjusted, window, cx)
                        .as_deref(),
                    Some("🙂")
                );
                assert_eq!(adjusted, Some(1..3));
                editor.replace_text_in_range(Some(2..3), "split a surrogate", window, cx);
                assert_eq!(editor.committed_draft(scope()).unwrap().as_str(), "A🙂語");
                editor.replace_and_mark_text_in_range(None, "にほん", Some(3..3), window, cx);
                editor.replace_text_in_range(None, "日本", window, cx);
                assert_eq!(editor.committed_draft(scope()).unwrap().as_str(), "A日本語");
                assert_eq!(editor.marked_text_range(window, cx), None);

                editor.retire(window, cx);
                editor.replace_text_in_range(None, "late commit", window, cx);
                assert!(!editor.accepts_text_input(window, cx));
                assert_eq!(editor.committed_draft(scope()), None);
            });
        })
        .unwrap();
}

#[test]
fn graphemes_and_bounds_are_non_destructive() {
    let initial = "👨‍👩‍👧‍👦क्‍षe\u{301}";
    let mut buffer = Buffer::new(initial.to_owned()).unwrap();
    assert!(buffer.delete(false));
    assert_eq!(buffer.draft().unwrap().as_str(), "👨‍👩‍👧‍👦क्‍ष");
    assert!(buffer.delete(false));
    assert_eq!(buffer.draft().unwrap().as_str(), "👨‍👩‍👧‍👦");
    assert!(!buffer.edit(None, &"🙂".repeat(DirectText::MAX_BYTES / 4)));
    assert!(!buffer.preedit(None, &"\n".repeat(buffer::MAX_BREAKS + 1), None));
    assert!(!buffer.edit(None, "\0"));
    assert_eq!(buffer.draft().unwrap().as_str(), "👨‍👩‍👧‍👦");
    assert!(buffer.delete(false));
    assert_eq!(buffer.draft(), None);
}

pub(crate) use explicit_save::mount_dirty_draft_for_departure;

mod explicit_save {
    use std::{cell::RefCell, num::NonZeroU64, rc::Rc};

    use gpui::Task;
    use wasabi_application::{
        desktop_draft::{DraftSaveKey, DraftVisit, DraftWriteGate, save_desktop_draft},
        outbox::{
            DispatchClaim, Draft, DraftReadStore, EnqueueOutcome, Outbox, OutboxError, OutboxStore,
            Result, Snapshot,
        },
    };
    use wasabi_domain::{
        ContentId, DraftRevision, Enqueue, FixedDispatchKey, Observation, OperationId, State,
    };

    use super::super::workspace_draft::DraftDepartureKind;
    use super::*;

    fn departure(composer: &Composer) -> Option<DraftDepartureKind> {
        composer
            .draft_save
            .as_ref()?
            .departure_kind(&composer.buffer)
    }

    fn rev(value: u64) -> DraftRevision {
        DraftRevision::new(value).unwrap()
    }

    struct Stored {
        draft: Option<Draft>,
        writes: Vec<DraftSaveKey>,
    }

    struct TestStore(Rc<RefCell<Stored>>);

    impl OutboxStore for TestStore {
        fn put_draft(
            &mut self,
            scope: Scope,
            expected: Option<DraftRevision>,
            body: DirectText,
        ) -> Result<DraftRevision> {
            let mut stored = self.0.borrow_mut();
            if scope != super::scope() {
                return Err(OutboxError::StaleScope);
            }
            if expected != stored.draft.as_ref().map(|draft| draft.revision) {
                return Err(OutboxError::StaleDraft);
            }
            let revision = rev(expected.map_or(1, |before| before.get() + 1));
            stored.draft = Some(Draft {
                revision,
                body: Some(body),
            });
            Ok(revision)
        }

        fn enqueue(&mut self, _: Enqueue) -> Result<EnqueueOutcome> {
            unreachable!("save cannot enqueue")
        }
        fn claim_next(&mut self, _: Scope, _: ContentId) -> Result<Option<DispatchClaim>> {
            unreachable!()
        }
        fn observe(&mut self, _: FixedDispatchKey, _: Observation) -> Result<State> {
            unreachable!()
        }
        fn cancel(&mut self, _: Scope, _: OperationId) -> Result<()> {
            unreachable!()
        }
        fn recover_interrupted(&mut self) -> Result<usize> {
            unreachable!()
        }
        fn snapshot(&mut self, _: Scope) -> Result<Snapshot> {
            unreachable!()
        }
    }

    impl DraftReadStore for TestStore {
        fn read_draft_only(&mut self, requested: Scope) -> Result<Option<Draft>> {
            if requested != scope() {
                return Err(OutboxError::StaleScope);
            }
            Ok(self.0.borrow().draft.clone())
        }
    }

    struct Gate {
        visit: DraftVisit,
        stored: Rc<RefCell<Stored>>,
    }

    impl DraftWriteGate for Gate {
        fn admit(&mut self, key: DraftSaveKey) -> bool {
            let mut stored = self.stored.borrow_mut();
            if key.scope != scope()
                || key.visit != self.visit
                || stored
                    .writes
                    .last()
                    .is_some_and(|prev| prev.attempt >= key.attempt)
            {
                return false;
            }
            stored.writes.push(key);
            true
        }
    }

    fn stored() -> Rc<RefCell<Stored>> {
        Rc::new(RefCell::new(Stored {
            draft: Some(Draft {
                revision: rev(7),
                body: DirectText::new("kept".to_owned()),
            }),
            writes: Vec::new(),
        }))
    }

    fn text(stored: &Stored) -> &str {
        stored
            .draft
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .as_str()
    }

    fn visit(incarnation: u64) -> DraftVisit {
        DraftVisit::new(NonZeroU64::new(incarnation).unwrap())
    }

    fn port(
        stored: Rc<RefCell<Stored>>,
        expected_visit: DraftVisit,
        open_visit: DraftVisit,
    ) -> DraftSavePort {
        let actor = Rc::new(RefCell::new((
            Outbox::new(TestStore(stored.clone())),
            Gate {
                visit: expected_visit,
                stored,
            },
        )));
        DraftSavePort::new(scope(), open_visit, move |request, _app| {
            let (outbox, gate) = &mut *actor.borrow_mut();
            Task::ready(Some(save_desktop_draft(outbox, gate, request)))
        })
    }

    fn make_host(
        port: DraftSavePort,
        snapshot: Option<Draft>,
        window: &mut Window,
        cx: &mut Context<EditorHost>,
    ) -> EditorHost {
        let child = Composer::open_with_draft_save(port, snapshot, window, cx).unwrap();
        let focus = child.read(cx).focus.clone();
        focus.focus(window, cx);
        EditorHost {
            child,
            other: cx.focus_handle(),
        }
    }

    fn status(composer: &Composer) -> &'static str {
        composer
            .draft_save
            .as_ref()
            .unwrap()
            .status(&composer.buffer)
    }

    #[gpui::test]
    fn explicit_save_uses_exact_cas_and_no_preedit_or_implicit_send(cx: &mut TestAppContext) {
        cx.update(bind_editor_keys);
        let stored = stored();
        let snapshot = stored.borrow().draft.clone();
        let port = port(stored.clone(), visit(7), visit(7));
        let handle = cx.add_window(|window, cx| make_host(port, snapshot, window, cx));
        cx.run_until_parked();

        handle
            .update(cx, |host, window, cx| {
                host.child.update(cx, |composer, cx| {
                    composer.replace_and_mark_text_in_range(None, " 日本", None, window, cx);
                    assert_eq!(status(composer), "Finish composing before saving.");
                    assert!(!composer.request_draft_save(None, window, cx));
                });
            })
            .unwrap();
        cx.simulate_keystrokes(handle.into(), "enter ctrl-s");
        assert!(stored.borrow().writes.is_empty());
        assert_eq!(text(&stored.borrow()), "kept");

        handle
            .update(cx, |host, window, cx| {
                host.child.update(cx, |composer, cx| {
                    composer.replace_text_in_range(None, " 日本", window, cx);
                    assert_eq!(status(composer), "Unsaved draft");
                });
            })
            .unwrap();
        cx.simulate_keystrokes(handle.into(), "ctrl-s");
        assert_eq!(stored.borrow().writes.len(), 1);
        assert_eq!(stored.borrow().writes[0].expected, Some(rev(7)));
        assert_eq!(text(&stored.borrow()), "kept 日本");
        handle
            .update(cx, |host, window, cx| {
                host.child.update(cx, |composer, cx| {
                    assert_eq!(status(composer), "Draft saved");
                    assert_eq!(departure(composer), None);
                    composer.replace_text_in_range(None, " old", window, cx);
                    assert_eq!(departure(composer), Some(DraftDepartureKind::Unsaved));
                    assert!(composer.request_draft_save(None, window, cx));
                    assert_eq!(status(composer), "Saving draft…");
                    assert_eq!(departure(composer), Some(DraftDepartureKind::Saving));
                    composer.replace_text_in_range(None, " newer", window, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
        handle
            .update(cx, |host, _, cx| {
                let composer = host.child.read(cx);
                assert_eq!(status(composer), "Unsaved draft");
                assert_eq!(
                    composer.committed_draft(scope()).unwrap().as_str(),
                    "kept 日本 old newer"
                );
            })
            .unwrap();
        assert_eq!(text(&stored.borrow()), "kept 日本 old");
        assert_eq!(stored.borrow().writes[1].expected, Some(rev(8)));
    }

    #[gpui::test]
    fn stale_visit_conflict_and_missing_ack_preserve_dirty_bytes(cx: &mut TestAppContext) {
        cx.update(bind_editor_keys);
        for mode in [
            "stale",
            "conflict",
            "missing",
            "wrong-reply",
            "suspended",
            "late-ack-after-lock",
        ] {
            let stored = stored();
            let snapshot = stored.borrow().draft.clone();
            let visit_id = visit(3);
            let port = if mode == "missing" {
                DraftSavePort::new(scope(), visit_id, |_, _| Task::ready(None))
            } else if mode == "wrong-reply" {
                let copy = stored.clone();
                DraftSavePort::new(scope(), visit_id, move |request, _| {
                    let key = DraftSaveKey {
                        visit: visit(17),
                        ..request.key()
                    };
                    let reply = save_desktop_draft(
                        &mut Outbox::new(TestStore(copy.clone())),
                        &mut Gate {
                            visit: visit_id,
                            stored: copy.clone(),
                        },
                        wasabi_application::desktop_draft::SaveDraft::new(
                            key,
                            request.body().clone(),
                        ),
                    );
                    Task::ready(Some(reply))
                })
            } else {
                port(
                    stored.clone(),
                    if mode == "stale" { visit(5) } else { visit_id },
                    visit_id,
                )
            };
            if mode == "conflict" {
                stored.borrow_mut().draft.as_mut().unwrap().revision = rev(8);
            }
            let handle = cx.add_window(|window, cx| make_host(port, snapshot, window, cx));
            cx.run_until_parked();
            handle
                .update(cx, |host, window, cx| {
                    host.child.update(cx, |composer, cx| {
                        composer.replace_text_in_range(None, " local", window, cx);
                        if mode == "suspended" {
                            composer.suspend_draft_save(window, cx);
                        }
                        assert_eq!(
                            composer.request_draft_save(None, window, cx),
                            mode != "suspended"
                        );
                        if mode == "late-ack-after-lock" {
                            composer.suspend_draft_save(window, cx);
                        }
                    });
                })
                .unwrap();
            cx.run_until_parked();
            handle
                .update(cx, |host, window, cx| {
                    host.child.update(cx, |composer, cx| {
                        let expected = match mode {
                            "stale" | "suspended" | "late-ack-after-lock" => {
                                "Draft save unavailable. Your edits are still here."
                            }
                            "conflict" => "Draft changed elsewhere. Your edits are still here.",
                            _ => "Save unconfirmed. Your edits are still here.",
                        };
                        assert_eq!(status(composer), expected);
                        let expected_departure = match mode {
                            "missing" | "wrong-reply" => DraftDepartureKind::SaveUnconfirmed,
                            _ => DraftDepartureKind::Unsaved,
                        };
                        assert_eq!(departure(composer), Some(expected_departure));
                        assert!(!composer.request_draft_save(None, window, cx));
                        assert_eq!(
                            composer.committed_draft(scope()).unwrap().as_str(),
                            "kept local"
                        );
                    });
                })
                .unwrap();
            if mode == "late-ack-after-lock" {
                // The actor already committed before lock. The retired UI
                // visit must not present that success or discard local bytes.
                assert_eq!(text(&stored.borrow()), "kept local");
            } else {
                assert_eq!(text(&stored.borrow()), "kept");
            }
        }
    }

    pub(crate) struct DepartureFixture {
        _session: wasabi_application::session::SessionGate,
        _writer: wasabi_application::desktop_draft::actor::DraftWriter,
        pub editor: Entity<Composer>,
        pub scope: Scope,
        pub save_posts: Rc<std::cell::Cell<usize>>,
    }

    /// Use the same owned versioned store fixture as the editor regressions,
    /// but install its real saved-thread lease into the actual workspace root.
    pub(crate) fn mount_dirty_draft_for_departure(
        view: &mut crate::WorkspaceView,
        window: &mut Window,
        cx: &mut Context<crate::WorkspaceView>,
    ) -> DepartureFixture {
        use super::super::workspace_draft::{WorkspaceDraftMount, WorkspaceDraftSeed};
        use wasabi_application::{
            desktop::{DesktopAccess, DesktopAccount, DesktopRevision, DesktopSnapshot},
            desktop_draft::actor::DraftWriter,
            desktop_thread::SavedThreadVisit,
            session::{LinkOwner, SessionGate},
        };
        use wasabi_domain::inbound::{AuthorId, DirectRoute};

        let scope = scope();
        let owner = LinkOwner {
            account: scope.account,
            generation: scope.generation,
        };
        let route = DirectRoute::new(
            scope,
            AuthorId::new([3; 16]).unwrap(),
            AuthorId::new([4; 16]).unwrap(),
        )
        .unwrap();
        let mut session = SessionGate::new(owner);
        session.unlock();
        let mut writer = DraftWriter::new();
        writer.select(&session, route).unwrap();
        let mut outbox = Outbox::new(TestStore(stored()));
        let revision = DesktopRevision::new(25);
        let snapshot = DesktopSnapshot {
            revision,
            access: DesktopAccess::SavedInbox {
                account: DesktopAccount {
                    account: owner.account,
                    generation: owner.generation,
                },
                selected: Some(scope.chat),
            },
        };
        view.snapshot = snapshot;
        assert!(view.show_saved_thread(
            revision,
            SavedThreadVisit::open(&session, route).unwrap(),
            Rc::new(|_| Box::pin(std::future::ready(None))),
            window,
            cx,
        ));
        let thread = view.saved_thread.as_ref().unwrap().clone();
        let prefill = writer.prefill(&mut outbox, &session, route).unwrap();
        let seed = WorkspaceDraftSeed::for_requested_view(revision, thread.entity_id(), prefill);
        let save_posts = Rc::new(std::cell::Cell::new(0));
        let seen = save_posts.clone();
        assert!(WorkspaceDraftMount::install(
            &mut view.saved_draft,
            snapshot,
            &thread,
            seed,
            move |_, _| {
                seen.set(seen.get() + 1);
                Task::ready(None)
            },
            window,
            cx,
        ));
        let editor = view.saved_draft.as_ref().unwrap().test_editor();
        editor.update(cx, |editor, cx| {
            assert_eq!(editor.committed_draft(scope).unwrap().as_str(), "kept");
            editor.focus.focus(window, cx);
            editor.replace_text_in_range(None, " dirty", window, cx);
        });
        DepartureFixture {
            _session: session,
            _writer: writer,
            editor,
            scope,
            save_posts,
        }
    }

    #[gpui::test]
    fn workspace_mount_rejects_old_viewport_and_retires_dirty_bytes_and_effects(
        cx: &mut TestAppContext,
    ) {
        use super::super::workspace_draft::{WorkspaceDraftMount, WorkspaceDraftSeed};
        use crate::thread::SavedThreadView;
        use wasabi_application::{
            desktop::{DesktopAccess, DesktopAccount, DesktopRevision, DesktopSnapshot},
            desktop_draft::actor::DraftWriter,
            desktop_thread::SavedThreadVisit,
            session::{LinkOwner, SessionGate},
        };
        use wasabi_domain::inbound::{AuthorId, DirectRoute};

        let stored = stored();
        let mut outbox = Outbox::new(TestStore(stored));
        let scope = scope();
        let route = DirectRoute::new(
            scope,
            AuthorId::new([3; 16]).unwrap(),
            AuthorId::new([4; 16]).unwrap(),
        )
        .unwrap();
        let mut session = SessionGate::new(LinkOwner {
            account: scope.account,
            generation: scope.generation,
        });
        session.unlock();
        let mut writer = DraftWriter::new();
        writer.select(&session, route).unwrap();
        let revision = DesktopRevision::new(25);
        let snapshot = DesktopSnapshot {
            revision,
            access: DesktopAccess::SavedInbox {
                account: DesktopAccount {
                    account: scope.account,
                    generation: scope.generation,
                },
                selected: Some(scope.chat),
            },
        };
        let handle = cx.add_window(|window, cx| host(window, cx, "unrelated owned fixture"));
        handle
            .update(cx, |_, window, cx| {
                let open = |cx: &mut App| {
                    SavedThreadView::open(
                        SavedThreadVisit::open(&session, route).unwrap(),
                        window,
                        Rc::new(|_| Box::pin(std::future::ready(None))),
                        cx,
                    )
                    .unwrap()
                };
                let old = open(cx);
                let live = open(cx);
                let seed = |outbox: &mut Outbox<TestStore>, writer: &mut DraftWriter, viewport| {
                    WorkspaceDraftSeed::for_requested_view(
                        revision,
                        viewport,
                        writer.prefill(outbox, &session, route).unwrap(),
                    )
                };
                let mut mount = None;
                assert!(!WorkspaceDraftMount::install(
                    &mut mount,
                    snapshot,
                    &live,
                    seed(&mut outbox, &mut writer, old.entity_id()),
                    |_, _| unreachable!("stale viewport must not post"),
                    window,
                    cx,
                ));
                let posts = Rc::new(std::cell::Cell::new(0));
                let seen = posts.clone();
                assert!(WorkspaceDraftMount::install(
                    &mut mount,
                    snapshot,
                    &live,
                    seed(&mut outbox, &mut writer, live.entity_id()),
                    move |_, _| {
                        seen.set(seen.get() + 1);
                        Task::ready(None)
                    },
                    window,
                    cx,
                ));
                assert!(!WorkspaceDraftMount::install(
                    &mut mount,
                    snapshot,
                    &live,
                    seed(&mut outbox, &mut writer, live.entity_id()),
                    |_, _| unreachable!("duplicate must not post"),
                    window,
                    cx,
                ));
                let mount = mount.as_mut().unwrap();
                let editor = mount.test_editor();
                assert!(mount.departure_review(cx).is_none());
                assert!(mount.pane(snapshot, live.entity_id(), window, cx).is_some());
                editor.update(cx, |editor, cx| {
                    assert_eq!(editor.committed_draft(scope).unwrap().as_str(), "kept");
                    editor.focus.focus(window, cx);
                    editor.replace_text_in_range(None, " dirty", window, cx);
                    assert_eq!(
                        editor.committed_draft(scope).unwrap().as_str(),
                        "kept dirty"
                    );
                });
                let switch_review = mount.departure_review(cx).unwrap();
                assert_eq!(switch_review.kind(), DraftDepartureKind::Unsaved);
                assert!(mount.matches_departure_review(&switch_review, cx));
                // Even an edit followed by the exact old bytes is a new
                // input epoch; the previously shown Switch warning expires.
                editor.update(cx, |editor, cx| {
                    editor.replace_text_in_range(None, "x", window, cx);
                    editor.keyboard(|buffer| buffer.delete(false), true, window, cx);
                    assert_eq!(
                        editor.committed_draft(scope).unwrap().as_str(),
                        "kept dirty"
                    );
                    editor.replace_and_mark_text_in_range(None, "仮", None, window, cx);
                });
                assert!(!mount.matches_departure_review(&switch_review, cx));
                let back_review = mount.departure_review(cx).unwrap();
                assert_eq!(back_review.kind(), DraftDepartureKind::Composing);
                assert!(mount.matches_departure_review(&back_review, cx));
                let _prompt = back_review.panel(window, |_, _, _, _| unreachable!());
                live.update(cx, |thread, cx| thread.retire(cx));
                assert!(!mount.matches_departure_review(&back_review, cx));
                assert!(mount.departure_review(cx).is_none());
                editor.update(cx, |editor, cx| {
                    assert!(!editor.accepts_text_input(window, cx));
                    assert!(!editor.request_draft_save(None, window, cx));
                });
                assert!(mount.pane(snapshot, live.entity_id(), window, cx).is_none());
                assert_eq!(editor.read(cx).committed_draft(scope), None);
                assert_eq!(posts.get(), 0);
            })
            .unwrap();
    }
}

#[gpui::test]
fn focused_native_paste_is_plain_bounded_and_does_not_save(cx: &mut TestAppContext) {
    use gpui::{ExternalPaths, Image, ImageFormat, Keystroke};
    use wasabi_application::desktop::DesktopSnapshot;

    let root = cx.add_window(|_, _| crate::WorkspaceView::new(DesktopSnapshot::unlinked()));
    let fixture = root
        .update(cx, |view, window, cx| {
            window.activate_window();
            mount_dirty_draft_for_departure(view, window, cx)
        })
        .unwrap();
    cx.run_until_parked();

    let before = root
        .update(cx, |_, window, cx| {
            assert!(window.is_window_active());
            fixture.editor.update(cx, |editor, cx| {
                editor.set_selected_text_range(5..10, window, cx);
                assert!(editor.focus.is_focused(window));
                assert_eq!(editor.buffer.committed_text(), "kept dirty");
                editor.input_epoch
            })
        })
        .unwrap();
    let paste = cx.read(|cx| {
        if cx.platform_info().is_mac() {
            "cmd-v"
        } else {
            "ctrl-v"
        }
    });
    let text = "न🙂\nnext";
    cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text.into())));
    cx.simulate_keystrokes(root.into(), paste);
    let after = format!("kept {text}");

    root.update(cx, |_, window, cx| {
        fixture.editor.update(cx, |editor, cx| {
            assert_eq!(editor.buffer.committed_text(), after);
            assert_eq!(editor.input_epoch, before + 1);
            assert_eq!(fixture.save_posts.get(), 0);

            let path_entry = ClipboardEntry::ExternalPaths(ExternalPaths(
                std::iter::once(std::path::PathBuf::from("/synthetic/never-open.txt")).collect(),
            ));
            let image = Image {
                format: ImageFormat::Png,
                bytes: vec![1, 2],
                id: 9,
            };
            let unsupported = [
                ClipboardItem {
                    entries: vec![path_entry.clone()],
                },
                ClipboardItem {
                    entries: vec!["not partial".to_owned().into(), path_entry],
                },
                ClipboardItem::new_image(&image),
                ClipboardItem::new_string_with_metadata("not plain".into(), "metadata".into()),
                ClipboardItem::new_string(String::new()),
                ClipboardItem::new_string("contains\0NUL".into()),
                ClipboardItem::new_string("x".repeat(DirectText::MAX_BYTES + 1)),
                ClipboardItem::new_string("\n".repeat(buffer::MAX_BREAKS + 1)),
            ];

            // A refused whole-item edit preserves the original caret/range,
            // committed bytes and edit epoch even with a useful selection.
            editor.set_selected_text_range(0..4, window, cx);
            let expected = editor.selected_text_range(false, window, cx).unwrap().range;
            let epoch = editor.input_epoch;
            for item in unsupported {
                editor.paste(item, window, cx);
                assert_eq!(editor.buffer.committed_text(), after);
                assert_eq!(editor.input_epoch, epoch);
                assert_eq!(
                    editor.selected_text_range(false, window, cx).unwrap().range,
                    expected
                );
            }

            let held = KeyDownEvent {
                keystroke: Keystroke::parse_with_os(paste, cx.platform_info().os).unwrap(),
                is_held: true,
                prefer_character_input: false,
            };
            assert!(editor.paste_shortcut(&held, window, cx));
            assert_eq!(editor.input_epoch, epoch);
            assert_eq!(editor.buffer.committed_text(), after);
            let mut foreign_chord = held.clone();
            foreign_chord.is_held = false;
            foreign_chord.keystroke.modifiers.shift = true;
            assert!(!editor.paste_shortcut(&foreign_chord, window, cx));
            foreign_chord.keystroke.modifiers.shift = false;
            foreign_chord.prefer_character_input = true;
            assert!(!editor.paste_shortcut(&foreign_chord, window, cx));

            editor.replace_and_mark_text_in_range(None, "候補", Some(0..2), window, cx);
            let marking = editor.marked_text_range(window, cx).unwrap();
            let ime_epoch = editor.input_epoch;
            editor.paste(
                ClipboardItem::new_string("not during IME".into()),
                window,
                cx,
            );
            assert_eq!(editor.marked_text_range(window, cx), Some(marking));
            assert_eq!(editor.input_epoch, ime_epoch);
            assert_eq!(editor.buffer.committed_text(), after);
        });
    })
    .unwrap();
    cx.simulate_keystrokes(root.into(), paste);

    root.update(cx, |_, window, cx| {
        fixture.editor.update(cx, |editor, cx| {
            assert!(editor.marked_text_range(window, cx).is_some());
            assert_eq!(editor.buffer.committed_text(), after);
        });
        window.blur(cx);
    })
    .unwrap();
    cx.simulate_keystrokes(root.into(), paste);
    root.update(cx, |_, window, cx| {
        fixture.editor.update(cx, |editor, cx| {
            let remaining = editor.input_epoch;
            editor.paste(ClipboardItem::new_string("not focused".into()), window, cx);
            assert_eq!(editor.buffer.committed_text(), after);
            assert_eq!(editor.input_epoch, remaining);
            editor.retire(window, cx);
            editor.paste(ClipboardItem::new_string("retired".into()), window, cx);
            assert!(editor.committed_draft(fixture.scope).is_none());
        });
        assert_eq!(fixture.save_posts.get(), 0);
    })
    .unwrap();
}
