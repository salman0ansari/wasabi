use super::*;
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use wasabi_backend::{SendText, inbox_state::Change};

fn app(path: &Path) -> (LocalApplication, MessageId, ForwardVisit) {
    let app = LocalApplication::start(path.to_owned()).unwrap();
    for (chat, name) in [
        (1, "Source fixture"),
        (2, "Inbox target"),
        (3, "Archived target"),
    ] {
        app.track_conversation(chat, name).unwrap().wait().unwrap();
    }
    app.update_conversation(3, 0, Change::Archive(true))
        .unwrap()
        .wait()
        .unwrap();
    let message = app
        .stage_text(SendText {
            conversation: 1,
            request_key: "plain-source",
            text: "Fixture plain text",
            reply_to: None,
            now_ms: 3,
        })
        .unwrap()
        .wait()
        .unwrap();
    (app, message, ForwardVisit::inbox(1, 1, true).unwrap())
}

#[track_caller]
fn until(
    app: &LocalApplication,
    panel: &mut ForwardDialog,
    visit: Option<ForwardVisit>,
    phase: Phase,
) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        panel.poll(app, visit);
        if panel
            .session
            .as_ref()
            .is_some_and(|session| session.phase == phase && session.pending.is_none())
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Forward phase didn't settle: {phase:?}"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn offered(
    app: &LocalApplication,
    panel: &mut ForwardDialog,
    source: MessageId,
    visit: ForwardVisit,
) {
    assert!(panel.begin(app, visit, source as u64));
    until(app, panel, Some(visit), Phase::Inbox);
    let inbox = panel.session.as_ref().unwrap();
    let mut candidates: Vec<_> = inbox.rows.iter().map(|choice| choice.id).collect();
    candidates.sort_unstable();
    assert_eq!(candidates, [1, 2]);
    panel.handle(app, Intent::Choose(3), None);
    assert!(panel.session.as_ref().unwrap().pending.is_none());
    panel.handle(app, Intent::Choose(2), None);
    until(app, panel, Some(visit), Phase::Review);
}

#[test]
fn current_inbox_choice_and_review_never_queue_until_deliberate_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let (app, source, visit) = app(&temp.path().join("p"));
    assert!(ForwardVisit::inbox(1, 2, false).is_none());
    let mut panel = ForwardDialog::new(42);
    offered(&app, &mut panel, source, visit);
    assert!(app.page(2, None, 5).unwrap().wait().unwrap().is_empty());
    panel.handle(&app, Intent::Close, None);
    assert!(!panel.is_open());
    assert!(app.page(2, None, 5).unwrap().wait().unwrap().is_empty());

    offered(&app, &mut panel, source, visit);
    panel.handle(&app, Intent::Confirm, Some(8));
    assert_eq!(panel.session.as_ref().unwrap().phase, Phase::Sending);
    panel.handle(&app, Intent::Confirm, Some(81)); // repeated input must not submit again
    let other = ForwardVisit::inbox(2, 9, true).unwrap();
    panel.poll(&app, Some(other));
    assert!(!panel.is_open());
    let deadline = Instant::now() + Duration::from_secs(2);
    while panel.complete.is_none() {
        panel.poll(&app, Some(other));
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    let stored = panel.take_completed().unwrap();
    assert_eq!(stored.chat, 2);
    assert!(!stored.already_stored);
    let rows = app.page(2, None, 5).unwrap().wait().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, stored.message);
    assert!(rows[0].forwarded_locally);
    assert_eq!(rows[0].body, "Fixture plain text");
    assert!(rows[0].reply_to.is_none());
    app.close().unwrap();
}

fn uncertain(panel: &mut ForwardDialog, sequence: &str) {
    // Model a missing UI acknowledgment at the controller boundary using a
    // real Store-issued pair. This helper itself does not queue anything.
    let session = panel.session.as_mut().unwrap();
    let (target, Some(destination)) = session.target.clone().unwrap() else {
        panic!("explicitly picked destination must be verified");
    };
    session.frozen = Some(Frozen {
        source: session.source.unwrap(),
        destination,
        target,
        key: format!("fixture-forward-{sequence}"),
        now_ms: 12,
    });
    session.phase = Phase::Uncertain;
}

#[test]
fn missing_receipt_cannot_write_and_only_fresh_confirmation_reissues_the_frozen_request() {
    let temp = tempfile::tempdir().unwrap();
    let (app, source, visit) = app(&temp.path().join("p"));
    let mut panel = ForwardDialog::new(42);
    offered(&app, &mut panel, source, visit);
    uncertain(&mut panel, "missing");
    panel.handle(&app, Intent::Confirm, Some(999));
    assert!(panel.session.as_ref().unwrap().pending.is_none());

    panel.handle(&app, Intent::Check, None);
    until(&app, &mut panel, Some(visit), Phase::ConfirmExactRetry);
    assert!(app.page(2, None, 5).unwrap().wait().unwrap().is_empty());
    panel.handle(&app, Intent::Close, None);
    let new = ForwardVisit::inbox(1, 9, true).unwrap();
    assert!(panel.begin(&app, new, source as u64));
    assert_eq!(panel.session.as_ref().unwrap().phase, Phase::Uncertain);
    panel.handle(&app, Intent::Confirm, Some(347));
    assert!(panel.session.as_ref().unwrap().pending.is_none());

    panel.handle(&app, Intent::Check, None);
    until(&app, &mut panel, Some(new), Phase::ConfirmExactRetry);
    panel.handle(&app, Intent::Confirm, Some(999));
    until(&app, &mut panel, Some(new), Phase::Done);
    let rows = app.page(2, None, 5).unwrap().wait().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].created_ms, 12);
    assert!(rows[0].forwarded_locally);
    app.close().unwrap();
}

#[test]
fn ordered_receipt_after_actual_dropped_ack_recovers_exactly_once_and_conflict_stays_unknown() {
    let temp = tempfile::tempdir().unwrap();
    let (app, source, visit) = app(&temp.path().join("p"));
    let mut panel = ForwardDialog::new(42);
    offered(&app, &mut panel, source, visit);
    uncertain(&mut panel, "lost");
    let request = panel
        .session
        .as_ref()
        .unwrap()
        .frozen
        .as_ref()
        .unwrap()
        .request();
    drop(app.enqueue_forward_text(request).unwrap());
    panel.handle(&app, Intent::Check, None);
    until(&app, &mut panel, Some(visit), Phase::Done);
    let recovered = panel.take_completed().unwrap();
    assert!(recovered.already_stored);
    assert_eq!(app.page(2, None, 5).unwrap().wait().unwrap().len(), 1);
    panel.handle(&app, Intent::Close, None);

    offered(&app, &mut panel, source, visit);
    uncertain(&mut panel, "conflict");
    app.stage_text(SendText {
        conversation: 2,
        request_key: "fixture-forward-conflict",
        text: "Independent record",
        reply_to: None,
        now_ms: 12,
    })
    .unwrap()
    .wait()
    .unwrap();
    panel.handle(&app, Intent::Check, None);
    until(&app, &mut panel, Some(visit), Phase::Uncertain);
    assert!(
        panel
            .session
            .as_ref()
            .unwrap()
            .notice
            .is_some_and(|note| note.contains("conflicts"))
    );
    panel.handle(&app, Intent::Confirm, Some(19));
    assert!(panel.session.as_ref().unwrap().pending.is_none());
    assert_eq!(app.page(2, None, 5).unwrap().wait().unwrap().len(), 2);
    app.close().unwrap();
}

#[test]
fn inbox_filter_precedes_the_limit_and_next_cursor_cannot_leave_the_profile() {
    let temp = tempfile::tempdir().unwrap();
    let (app, source, visit) = app(&temp.path().join("mine"));
    for id in 100..100 + PAGE as i64 + 3 {
        app.track_conversation(id, "Inbox choice")
            .unwrap()
            .wait()
            .unwrap();
        app.stage_text(SendText {
            conversation: id,
            request_key: &format!("fixture-inbox-sort-{id}"),
            text: "Recent fixture activity",
            reply_to: None,
            now_ms: 6,
        })
        .unwrap()
        .wait()
        .unwrap();
    }
    // These higher-ranked pinned rows would consume the page if archive
    // were filtered in the UI (after SQL LIMIT).
    for id in 200..200 + 2 * PAGE as i64 {
        use wasabi_backend::application::PreferenceResult;
        app.track_conversation(id, "Must not be offered")
            .unwrap()
            .wait()
            .unwrap();
        let PreferenceResult::Applied(pinned) = app
            .update_conversation(id, 0, Change::Pin(true))
            .unwrap()
            .wait()
            .unwrap()
        else {
            panic!("expected initial pin")
        };
        app.update_conversation(id, pinned.revision, Change::Archive(true))
            .unwrap()
            .wait()
            .unwrap();
    }

    let mut panel = ForwardDialog::new(42);
    assert!(panel.begin(&app, visit, source as u64));
    until(&app, &mut panel, Some(visit), Phase::Inbox);
    let first = panel.session.as_ref().unwrap();
    assert_eq!(first.rows.len(), PAGE);
    assert!(first.rows.iter().all(|row| row.id != 2));
    assert!(
        first
            .rows
            .iter()
            .all(|row| row.id < 200 && row.label != "Must not be offered")
    );
    let cursor = first.next.expect("second page");
    panel.handle(&app, Intent::Choose(200), None);
    assert!(panel.session.as_ref().unwrap().pending.is_none());
    panel.handle(&app, Intent::Next, None);
    until(&app, &mut panel, Some(visit), Phase::Inbox);
    assert!(
        panel
            .session
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.id == 2)
    );
    panel.handle(&app, Intent::Choose(2), None);
    until(&app, &mut panel, Some(visit), Phase::Review);
    assert!(app.page(2, None, 5).unwrap().wait().unwrap().is_empty());

    let foreign = LocalApplication::start(temp.path().join("other")).unwrap();
    foreign
        .track_conversation(2, "Same local id, different profile")
        .unwrap()
        .wait()
        .unwrap();
    assert!(matches!(
        foreign
            .inbox_page(Filter::Inbox, Some(cursor), PAGE)
            .unwrap()
            .wait(),
        Err(Error::Local(StoreError::Invalid("inbox cursor scope")))
    ));
    foreign.close().unwrap();
    app.close().unwrap();
}

#[test]
fn modal_and_same_chat_generation_changes_revoke_unsubmitted_consent_and_archive_recheck() {
    let temp = tempfile::tempdir().unwrap();
    let (app, source, visit) = app(&temp.path().join("mine"));
    let mut panel = ForwardDialog::new(42);
    offered(&app, &mut panel, source, visit);
    // The future shell passes no Inbox visit while Gallery/PNG owns input.
    // Closing that competing modal cannot restore an obsolete Review.
    assert!(panel.poll(&app, None));
    assert!(!panel.is_open());
    panel.handle(&app, Intent::Confirm, Some(5));
    assert!(app.page(2, None, 5).unwrap().wait().unwrap().is_empty());

    offered(&app, &mut panel, source, visit);
    let new_generation = ForwardVisit::inbox(1, 2, true).unwrap();
    assert!(panel.poll(&app, Some(new_generation)));
    panel.handle(&app, Intent::Confirm, Some(6));
    assert!(app.page(2, None, 5).unwrap().wait().unwrap().is_empty());

    offered(&app, &mut panel, source, new_generation);
    // A real archive write between destination review and confirmation
    // revokes the capability to create a new local forward.
    app.update_conversation(2, 0, Change::Archive(true))
        .unwrap()
        .wait()
        .unwrap();
    panel.handle(&app, Intent::Confirm, Some(7));
    until(&app, &mut panel, Some(new_generation), Phase::Refused);
    assert!(panel.take_completed().is_none());
    assert!(app.page(2, None, 5).unwrap().wait().unwrap().is_empty());
    app.close().unwrap();
}

#[test]
fn forward_preserves_both_drafts_and_excludes_the_source_quote_and_provenance() {
    use wasabi_backend::{Delivery, application::DraftOutcome};

    let temp = tempfile::tempdir().unwrap();
    let (app, quote, visit) = app(&temp.path().join("mine"));
    let source = app
        .stage_text(SendText {
            conversation: 1,
            request_key: "quoted-source",
            text: "Only text copied",
            reply_to: Some(quote),
            now_ms: 4,
        })
        .unwrap()
        .wait()
        .unwrap();
    let target_anchor = app
        .stage_text(SendText {
            conversation: 2,
            request_key: "target-anchor",
            text: "Existing target post",
            reply_to: None,
            now_ms: 5,
        })
        .unwrap()
        .wait()
        .unwrap();
    let keep = |chat, text: &str, quote| {
        let version = app.draft(chat).unwrap().wait().unwrap().version;
        let DraftOutcome::Applied(draft) = app
            .save_draft(version, text, Some(quote))
            .unwrap()
            .wait()
            .unwrap()
        else {
            panic!("fixture draft didn't apply");
        };
        draft
    };
    let source_draft = keep(1, "Unsent source text", quote);
    let dest_draft = keep(2, "Unsent target text", target_anchor);

    let mut panel = ForwardDialog::new(42);
    offered(&app, &mut panel, source, visit);
    panel.handle(&app, Intent::Confirm, Some(6));
    until(&app, &mut panel, Some(visit), Phase::Done);
    let queued = panel.take_completed().unwrap();
    assert_eq!(app.draft(1).unwrap().wait().unwrap(), source_draft);
    assert_eq!(app.draft(2).unwrap().wait().unwrap(), dest_draft);
    let dest = app.page(2, None, 5).unwrap().wait().unwrap();
    let forward = dest.iter().find(|row| row.id == queued.message).unwrap();
    assert_eq!(dest.len(), 2);
    assert!(forward.forwarded_locally);
    assert_eq!(forward.conversation, 2);
    assert_eq!(forward.reply_to, None);
    assert_eq!(forward.body, "Only text copied");
    assert_eq!(forward.delivery, Delivery::Queued);
    let unchanged = app.context_around(1, source, 0).unwrap().wait().unwrap();
    assert_eq!(unchanged.rows[0].reply_to, Some(quote));
    assert!(!unchanged.rows[0].forwarded_locally);
    app.close().unwrap();
}

#[test]
fn egui_keyboard_choice_and_held_enter_need_a_separate_pointer_confirmation() {
    use egui::{FullOutput, PointerButton, Pos2, RawInput, Rect, Shape, vec2};

    fn frame(
        panel: &mut ForwardDialog,
        app: &LocalApplication,
        visit: ForwardVisit,
        ctx: &Context,
        events: Vec<Event>,
    ) -> FullOutput {
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
                events,
                ..Default::default()
            },
            |ctx| {
                panel.poll(app, Some(visit));
                panel.show(app, ctx, Some(visit), Some(10));
            },
        )
    }

    fn key(key: Key, pressed: bool, repeat: bool) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat,
            modifiers: Modifiers::NONE,
        }
    }

    fn confirm_location(output: &FullOutput) -> Option<Pos2> {
        fn find(shape: &Shape) -> Option<Pos2> {
            match shape {
                Shape::Text(text) if text.galley.text() == "Confirm local forward" => {
                    Some(text.pos + text.galley.size() / 2.)
                }
                Shape::Vec(shapes) => shapes.iter().find_map(find),
                _ => None,
            }
        }
        output.shapes.iter().find_map(|shape| find(&shape.shape))
    }

    let temp = tempfile::tempdir().unwrap();
    let (app, source, visit) = app(&temp.path().join("mine"));
    let mut panel = ForwardDialog::new(42);
    let ctx = Context::default();
    assert!(panel.begin(&app, visit, source as u64));
    until(&app, &mut panel, Some(visit), Phase::Inbox);
    frame(&mut panel, &app, visit, &ctx, vec![]);
    frame(
        &mut panel,
        &app,
        visit,
        &ctx,
        vec![key(Key::ArrowDown, true, false)],
    );
    frame(
        &mut panel,
        &app,
        visit,
        &ctx,
        vec![key(Key::Enter, true, false)],
    );
    assert_eq!(
        panel.session.as_ref().map(|session| session.phase),
        Some(Phase::Destination),
        "ArrowDown must move the chooser highlight, not focus Cancel"
    );
    // Paint with the Destination ticket deliberately unpolled so the worker
    // cannot race this exact pending-phase repeat regression.
    let _ = ctx.run(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
            events: vec![key(Key::Enter, true, true)],
            ..Default::default()
        },
        |ctx| panel.show(&app, ctx, Some(visit), Some(10)),
    );
    assert_eq!(
        panel.session.as_ref().map(|session| session.phase),
        Some(Phase::Destination)
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        frame(
            &mut panel,
            &app,
            visit,
            &ctx,
            vec![key(Key::Enter, true, true)],
        );
        assert!(panel.is_open(), "held Enter dismissed the Forward dialog");
        if panel.session.as_ref().unwrap().phase == Phase::Review {
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    // The Review's default Cancel has acquired focus. Autorepeat must
    // neither close it nor submit as focus and layout settle.
    for _ in 0..3 {
        frame(
            &mut panel,
            &app,
            visit,
            &ctx,
            vec![key(Key::Enter, true, true)],
        );
        let session = panel.session.as_ref().expect("held Enter closed Review");
        assert_eq!(session.phase, Phase::Review);
        assert!(!session.review_armed);
    }
    assert!(app.page(2, None, 5).unwrap().wait().unwrap().is_empty());
    frame(
        &mut panel,
        &app,
        visit,
        &ctx,
        vec![key(Key::Enter, false, false)],
    );
    frame(&mut panel, &app, visit, &ctx, vec![]);
    // A new Enter on the default-focused Cancel is a genuine decision, not
    // the old chooser's autorepeat. It closes without creating a request.
    frame(
        &mut panel,
        &app,
        visit,
        &ctx,
        vec![key(Key::Enter, true, false)],
    );
    frame(
        &mut panel,
        &app,
        visit,
        &ctx,
        vec![key(Key::Enter, false, false)],
    );
    assert!(!panel.is_open());
    assert!(app.page(2, None, 5).unwrap().wait().unwrap().is_empty());

    offered(&app, &mut panel, source, visit);
    frame(&mut panel, &app, visit, &ctx, vec![]);
    let settled = frame(&mut panel, &app, visit, &ctx, vec![]);
    let pos = confirm_location(&settled).expect("visible distinct confirmation");
    for pressed in [true, false] {
        frame(
            &mut panel,
            &app,
            visit,
            &ctx,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
    }
    until(&app, &mut panel, Some(visit), Phase::Done);
    assert_eq!(panel.take_completed().unwrap().chat, 2);
    assert_eq!(app.page(2, None, 5).unwrap().wait().unwrap().len(), 1);
    app.close().unwrap();
}

mod window;

#[test]
fn keyboard_motion_reveals_the_last_target_and_focused_cancel_owns_enter() {
    use egui::{FullOutput, Pos2, RawInput, Rect, Shape, vec2};

    fn frame(
        panel: &mut ForwardDialog,
        app: &LocalApplication,
        ctx: &Context,
        visit: ForwardVisit,
        events: Vec<Event>,
    ) -> FullOutput {
        ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
                events,
                ..Default::default()
            },
            |ctx| panel.show(app, ctx, Some(visit), Some(23)),
        )
    }

    fn key(key: Key, pressed: bool) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    fn visible(out: &FullOutput, label: &str) -> bool {
        fn visit(shape: &Shape, clip: Rect, label: &str) -> bool {
            match shape {
                Shape::Text(text) if text.galley.text() == label => {
                    clip.contains(Rect::from_min_size(text.pos, text.galley.size()).center())
                }
                Shape::Vec(shapes) => shapes.iter().any(|s| visit(s, clip, label)),
                _ => false,
            }
        }
        out.shapes
            .iter()
            .any(|s| visit(&s.shape, s.clip_rect, label))
    }

    let temp = tempfile::tempdir().unwrap();
    let (app, source, visit) = app(&temp.path().join("mine"));
    for i in 0..PAGE - 2 {
        app.track_conversation(100 + i as i64, &format!("Additional chooser target {i}"))
            .unwrap()
            .wait()
            .unwrap();
    }
    let ctx = Context::default();
    let mut panel = ForwardDialog::new(42);
    assert!(panel.begin(&app, visit, source as u64));
    until(&app, &mut panel, Some(visit), Phase::Inbox);
    let last_label = panel
        .session
        .as_ref()
        .unwrap()
        .rows
        .last()
        .unwrap()
        .label
        .clone();
    frame(&mut panel, &app, &ctx, visit, vec![]);
    for _ in 1..PAGE {
        frame(
            &mut panel,
            &app,
            &ctx,
            visit,
            vec![key(Key::ArrowDown, true)],
        );
        frame(
            &mut panel,
            &app,
            &ctx,
            visit,
            vec![key(Key::ArrowDown, false)],
        );
    }
    let mut seen = false;
    for _ in 0..12 {
        let out = frame(&mut panel, &app, &ctx, visit, vec![]);
        seen |= visible(&out, &last_label);
    }
    assert_eq!(panel.session.as_ref().unwrap().highlight, Some(PAGE - 1));
    assert!(seen, "keyboard target stayed clipped");

    // Walk to the actual native footer by Tab. Arrow-driven row selection
    // must not shadow Enter on that independently focused Cancel control.
    let cancel = *panel.session.as_ref().unwrap().footer.last().unwrap();
    assert!(!ctx.memory(|memory| memory.has_focus(cancel)));
    for _ in 0..5 {
        frame(&mut panel, &app, &ctx, visit, vec![key(Key::Tab, true)]);
        frame(&mut panel, &app, &ctx, visit, vec![key(Key::Tab, false)]);
        if ctx.memory(|memory| memory.has_focus(cancel)) {
            break;
        }
    }
    assert!(ctx.memory(|memory| memory.has_focus(cancel)));
    frame(&mut panel, &app, &ctx, visit, vec![key(Key::Enter, true)]);
    frame(&mut panel, &app, &ctx, visit, vec![key(Key::Enter, false)]);
    assert!(!panel.is_open());
    assert!(app.page(2, None, 3).unwrap().wait().unwrap().is_empty());
    app.close().unwrap();
}

#[test]
fn held_space_leaves_focused_inbox_cancel_inert_but_pointer_and_escape_dismiss() {
    use egui::{PointerButton, Pos2, RawInput, Rect, vec2};

    fn input(events: Vec<Event>) -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
            events,
            ..Default::default()
        }
    }

    fn key(key: Key, pressed: bool) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let (app, source, visit) = app(&temp.path().join("repeat"));
    for dismiss_by_escape in [false, true] {
        let ctx = Context::default();
        let mut panel = ForwardDialog::new(42);
        // Space was already down before the dialog. egui reclassifies future
        // held Key press events as repeats regardless of their raw bit.
        let _ = ctx.run(input(vec![key(Key::Space, true)]), |_| {});
        assert!(panel.begin(&app, visit, source as u64));
        until(&app, &mut panel, Some(visit), Phase::Inbox);
        let mut show = |events| {
            let _ = ctx.run(input(events), |ctx| {
                panel.show(&app, ctx, Some(visit), Some(23));
            });
            (
                panel.is_open(),
                panel
                    .session
                    .as_ref()
                    .and_then(|session| session.footer.last().copied()),
            )
        };
        let cancel = show(Vec::new()).1.unwrap();
        ctx.memory_mut(|memory| memory.request_focus(cancel));
        assert_eq!(show(vec![key(Key::Space, true)]), (true, Some(cancel)));

        if dismiss_by_escape {
            assert!(!show(vec![key(Key::Space, true), key(Key::Escape, true)]).0);
        } else {
            let pos = Pos2::new(4., 4.);
            for pressed in [true, false] {
                let visible = show(vec![
                    key(Key::Space, true),
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ])
                .0;
                assert_eq!(visible, pressed);
            }
        }
        assert!(app.page(2, None, 5).unwrap().wait().unwrap().is_empty());
    }
    app.close().unwrap();
}
