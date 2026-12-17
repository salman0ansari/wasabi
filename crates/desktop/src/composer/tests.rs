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

mod explicit_save {
    use std::{cell::RefCell, num::NonZeroU64, rc::Rc};

    use gpui::Task;
    use wasabi_application::{
        desktop_draft::{DraftSaveKey, DraftVisit, DraftWriteGate, save_desktop_draft},
        outbox::{
            DispatchClaim, Draft, EnqueueOutcome, Outbox, OutboxError, OutboxStore, Result,
            Snapshot,
        },
    };
    use wasabi_domain::{
        ContentId, DraftRevision, Enqueue, FixedDispatchKey, Observation, OperationId, State,
    };

    use super::*;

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
                    composer.replace_text_in_range(None, " old", window, cx);
                    assert!(composer.request_draft_save(None, window, cx));
                    assert_eq!(status(composer), "Saving draft…");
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
}
