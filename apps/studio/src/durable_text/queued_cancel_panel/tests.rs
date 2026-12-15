use super::{CancelVisit, ForeignInput, Intent, Observed, QueuedCancelPanel, Stage, status_label};
use eframe::egui::{
    Context, Event, FullOutput, Id, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape,
    vec2,
};
use std::{
    num::NonZeroU64,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use wasabi_backend::{
    Delivery, Message, MessageId, Outcome as DeliveryOutcome, SearchText, SendText, Store,
    application::LocalApplication,
    queued_text_cancel::{CancelQueuedTextOutcome, CancelQueuedTextReadback},
    queued_text_edit::EditQueuedText,
};

const BODY: &str = "cancelproof original body";

fn epoch(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn visit() -> CancelVisit {
    CancelVisit::current(epoch(32), 991, 1, 1, true, ForeignInput::default()).unwrap()
}

fn build() -> (tempfile::TempDir, PathBuf, LocalApplication) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("actor");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "Synthetic source")
        .unwrap()
        .wait()
        .unwrap();
    app.track_conversation(2, "Synthetic other")
        .unwrap()
        .wait()
        .unwrap();
    (root, path, app)
}

fn stage(app: &LocalApplication, key: &str, text: &str, quote: Option<MessageId>) -> MessageId {
    app.stage_text(SendText {
        conversation: 1,
        request_key: key,
        text,
        reply_to: quote,
        now_ms: 1,
    })
    .unwrap()
    .wait()
    .unwrap()
}

fn current(app: &LocalApplication, message: MessageId) -> Message {
    app.context_around(1, message, 0)
        .unwrap()
        .wait()
        .unwrap()
        .rows
        .pop()
        .unwrap()
}

fn panel_stage(panel: &QueuedCancelPanel) -> &Stage {
    &panel.modal.as_ref().unwrap().stage
}

fn settle(panel: &mut QueuedCancelPanel, ctx: &Context, ready: impl Fn(&Stage) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !ready(panel_stage(panel)) {
        panel.poll(ctx, Some(visit()));
        assert!(
            Instant::now() < deadline,
            "local cancellation test didn't settle"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn frame(
    panel: &mut QueuedCancelPanel,
    app: &LocalApplication,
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
            panel.poll(ctx, Some(visit()));
            panel.show(app, ctx, Some(visit()), Some(3));
        },
    )
}

fn ready(
    panel: &mut QueuedCancelPanel,
    app: &LocalApplication,
    ctx: &Context,
    message: MessageId,
) -> FullOutput {
    assert!(panel.begin(app, Some(visit()), message.try_into().unwrap()));
    settle(panel, ctx, |stage| matches!(stage, Stage::Review(_)));
    frame(panel, app, ctx, Vec::new());
    frame(panel, app, ctx, Vec::new())
}

fn confirmed_location(output: &FullOutput) -> Pos2 {
    fn seek(shape: &Shape, clip: Rect) -> Option<Pos2> {
        match shape {
            Shape::Text(text) if text.galley.text() == "Confirm cancellation" => {
                let rect = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                rect.is_positive().then(|| rect.center())
            }
            Shape::Vec(shapes) => shapes.iter().find_map(|shape| seek(shape, clip)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|s| seek(&s.shape, s.clip_rect))
        .expect("real confirm control")
}

fn button(pos: Pos2, button: PointerButton, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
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

fn action(panel: &mut QueuedCancelPanel, app: &LocalApplication, ctx: &Context, intent: Intent) {
    frame(panel, app, ctx, Vec::new());
    panel.handle(app, Some(visit()), intent, Some(3));
}

#[test]
fn real_pointer_review_cancels_only_later_explicitly_and_the_row_quote_draft_fts_stay() {
    let (_root, path, app) = build();
    let quote = stage(&app, "quote", "A private quote fixture", None);
    let message = stage(&app, "target", BODY, Some(quote));
    let following = stage(&app, "following", "The next queued item", None);
    let version = app.draft(1).unwrap().wait().unwrap().version;
    app.save_draft(version, "Unsent quoted composer fixture", Some(quote))
        .unwrap()
        .wait()
        .unwrap();
    let draft = app.draft(1).unwrap().wait().unwrap();
    let ctx = Context::default();
    let mut panel = QueuedCancelPanel::default();
    let review = ready(&mut panel, &app, &ctx, message);
    let Stage::Review(preview) = panel_stage(&panel) else {
        panic!("typed review missing")
    };
    assert_eq!(preview.text, BODY);
    let confirm = confirmed_location(&review);
    for pressed in [true, false] {
        frame(
            &mut panel,
            &app,
            &ctx,
            vec![
                Event::PointerMoved(confirm),
                button(confirm, PointerButton::Secondary, pressed),
            ],
        );
    }
    assert_eq!(current(&app, message).delivery, Delivery::Queued);
    assert!(panel.take_admitted(Some(visit())).is_none());
    frame(&mut panel, &app, &ctx, Vec::new());
    let row_before = current(&app, message);
    for pressed in [true, false] {
        frame(
            &mut panel,
            &app,
            &ctx,
            vec![
                Event::PointerMoved(confirm),
                button(confirm, PointerButton::Primary, pressed),
            ],
        );
    }
    settle(&mut panel, &ctx, |stage| {
        matches!(stage, Stage::Terminal(Observed::Recorded))
    });
    let pending_hint = panel.take_admitted(Some(visit())).unwrap();
    assert_eq!((pending_hint.chat, pending_hint.message), (1, message));
    assert!(panel.take_admitted(Some(visit())).is_none());
    assert_eq!(
        panel.take_terminal_refresh(Some(visit())).unwrap().message,
        message
    );
    assert_eq!(status_label(row_before.delivery), None);
    let canceled = current(&app, message);
    assert_eq!(status_label(canceled.delivery), Some("Canceled locally"));
    assert_eq!(canceled.body, BODY);
    assert_eq!(canceled.reply_to, Some(quote));
    assert_eq!(app.draft(1).unwrap().wait().unwrap(), draft);
    app.close().unwrap();

    let mut store = Store::open(&path).unwrap();
    assert_eq!(
        store.context_around(1, message, 0).unwrap().rows.as_slice(),
        std::slice::from_ref(&canceled)
    );
    assert_eq!(store.draft(1).unwrap(), draft);
    assert_eq!(
        store
            .search_messages(SearchText {
                query: "cancelproof",
                conversation: Some(1),
                before: None,
                limit: 5
            })
            .unwrap()
            .rows,
        [canceled]
    );
    assert!(
        store
            .search_messages(SearchText {
                query: "cancelproof",
                conversation: Some(2),
                before: None,
                limit: 5
            })
            .unwrap()
            .rows
            .is_empty()
    );
    let first = store.claim_next(2, 5).unwrap().unwrap();
    assert_eq!(first.message.id, quote);
    store
        .finish(first.token, DeliveryOutcome::Confirmed, 3)
        .unwrap();
    assert_eq!(
        store.claim_next(3, 5).unwrap().unwrap().message.id,
        following
    );
}

#[test]
fn held_activation_and_same_frame_escape_never_confirm_the_cancel_control() {
    let (_root, _path, app) = build();
    let message = stage(&app, "target", BODY, None);
    let ctx = Context::default();
    let mut panel = QueuedCancelPanel::default();
    ready(&mut panel, &app, &ctx, message);
    // The first native Tab moves focus within the real modal. Regardless
    // of which widget gets focus, repeats must never click it.
    frame(&mut panel, &app, &ctx, vec![key(Key::Tab, true)]);
    frame(&mut panel, &app, &ctx, vec![key(Key::Tab, false)]);
    assert!(ctx.memory(|m| m.focused()).is_some());
    let _ = ctx.run(
        RawInput {
            events: vec![key(Key::Enter, true), key(Key::Space, true)],
            ..Default::default()
        },
        |_| {},
    );
    frame(
        &mut panel,
        &app,
        &ctx,
        vec![key(Key::Enter, true), key(Key::Space, true)],
    );
    assert!(matches!(panel_stage(&panel), Stage::Review(_)));
    frame(
        &mut panel,
        &app,
        &ctx,
        vec![key(Key::Enter, false), key(Key::Space, false)],
    );
    let confirm = confirmed_location(&frame(&mut panel, &app, &ctx, Vec::new()));
    // A popup owns Escape before the cancel dialog does.
    ctx.memory_mut(|m| m.open_popup(Id::new("cancel-test-child-popup")));
    frame(&mut panel, &app, &ctx, vec![key(Key::Escape, true)]);
    assert!(panel.is_open());
    ctx.memory_mut(|m| m.close_popup());
    frame(&mut panel, &app, &ctx, vec![key(Key::Escape, false)]);
    frame(
        &mut panel,
        &app,
        &ctx,
        vec![
            Event::PointerMoved(confirm),
            button(confirm, PointerButton::Primary, true),
        ],
    );
    frame(
        &mut panel,
        &app,
        &ctx,
        vec![
            button(confirm, PointerButton::Primary, false),
            key(Key::Escape, true),
        ],
    );
    assert!(!panel.is_open());
    assert!(panel.detached.is_none());
    assert!(panel.take_admitted(Some(visit())).is_none());
    assert_eq!(current(&app, message).delivery, Delivery::Queued);
    app.close().unwrap();
}

#[test]
fn stale_effective_body_requires_reprepare_and_separate_fresh_confirmation() {
    use super::Again;
    let (_root, _path, app) = build();
    let message = stage(&app, "target", BODY, None);
    let ctx = Context::default();
    let mut panel = QueuedCancelPanel::default();
    ready(&mut panel, &app, &ctx, message);
    let current_edit = app
        .editable_queued_text(1, message)
        .unwrap()
        .wait()
        .unwrap()
        .unwrap();
    app.edit_queued_text(EditQueuedText {
        expected: current_edit.version,
        text: "A changed effective queued body",
        now_ms: 2,
    })
    .unwrap()
    .wait()
    .unwrap();
    action(&mut panel, &app, &ctx, Intent::Confirm);
    settle(&mut panel, &ctx, |stage| {
        matches!(stage, Stage::FreshReview(Again::Changed))
    });
    assert!(panel.take_terminal_refresh(Some(visit())).is_none());
    action(&mut panel, &app, &ctx, Intent::Confirm);
    assert_eq!(current(&app, message).delivery, Delivery::Queued);
    action(&mut panel, &app, &ctx, Intent::Prepare);
    settle(&mut panel, &ctx, |stage| matches!(stage, Stage::Review(_)));
    let Stage::Review(review) = panel_stage(&panel) else {
        unreachable!()
    };
    assert_eq!(review.text, "A changed effective queued body");
    panel.handle(&app, Some(visit()), Intent::Confirm, Some(3));
    assert!(matches!(panel_stage(&panel), Stage::Review(_)));
    action(&mut panel, &app, &ctx, Intent::Confirm);
    settle(&mut panel, &ctx, |stage| {
        matches!(stage, Stage::Terminal(Observed::Recorded))
    });
    assert_eq!(
        current(&app, message).body,
        "A changed effective queued body"
    );
    app.close().unwrap();
}

#[test]
fn first_claim_winning_between_prepare_and_confirmation_is_unavailable_not_canceled() {
    let (_root, path, app) = build();
    let message = stage(&app, "target", BODY, None);
    let ctx = Context::default();
    let mut panel = QueuedCancelPanel::default();
    ready(&mut panel, &app, &ctx, message);
    let claim = Store::open(&path)
        .unwrap()
        .claim_next(2, 5)
        .unwrap()
        .unwrap();
    assert_eq!(claim.message.id, message);
    action(&mut panel, &app, &ctx, Intent::Confirm);
    settle(&mut panel, &ctx, |stage| {
        matches!(stage, Stage::Unavailable)
    });
    assert!(panel.take_terminal_refresh(Some(visit())).is_none());
    let row = current(&app, message);
    assert_eq!(row.delivery, Delivery::Leased);
    assert_eq!(row.body, BODY);
    app.close().unwrap();
}

#[test]
fn lost_confirm_receipt_resolves_exact_version_only_through_ordered_readback() {
    let (_root, _path, app) = build();
    let message = stage(&app, "target", BODY, None);
    let ctx = Context::default();
    let mut panel = QueuedCancelPanel::default();
    ready(&mut panel, &app, &ctx, message);
    action(&mut panel, &app, &ctx, Intent::Confirm);
    let Stage::Submitting(_, ticket) = panel_stage(&panel) else {
        panic!("not accepted")
    };
    // Only this test siphons off the actual mutation reply so the same actor
    // remains available to order Readback after the accepted command.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(result) = ticket.poll() {
            assert!(matches!(
                result,
                Ok(CancelQueuedTextOutcome::CanceledLocally)
            ));
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    settle(&mut panel, &ctx, |stage| matches!(stage, Stage::Unknown(_)));
    assert!(panel.take_terminal_refresh(Some(visit())).is_none());
    action(&mut panel, &app, &ctx, Intent::Confirm);
    assert!(matches!(panel_stage(&panel), Stage::Unknown(_)));
    action(&mut panel, &app, &ctx, Intent::Check);
    settle(&mut panel, &ctx, |stage| {
        matches!(stage, Stage::Terminal(Observed::CheckedRecorded))
    });
    assert_eq!(current(&app, message).delivery, Delivery::CanceledLocally);
    assert_eq!(
        panel.take_terminal_refresh(Some(visit())).unwrap().message,
        message
    );
    app.close().unwrap();
}

#[test]
fn accepted_sql_fault_readback_is_still_eligible_and_does_not_replay() {
    use super::Again;
    let (_root, path, app) = build();
    let message = stage(&app, "target", BODY, None);
    let db = rusqlite::Connection::open(path.join("wasabi-backend.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_cancel_fixture BEFORE UPDATE OF canceled_local_ms ON outbox
                     BEGIN SELECT RAISE(ABORT,'synthetic no write'); END;",
    )
    .unwrap();
    let ctx = Context::default();
    let mut panel = QueuedCancelPanel::default();
    ready(&mut panel, &app, &ctx, message);
    let Stage::Review(review) = panel_stage(&panel) else {
        unreachable!()
    };
    let old = review.version;
    action(&mut panel, &app, &ctx, Intent::Confirm);
    settle(&mut panel, &ctx, |stage| matches!(stage, Stage::Unknown(_)));
    action(&mut panel, &app, &ctx, Intent::Check);
    settle(&mut panel, &ctx, |stage| {
        matches!(stage, Stage::FreshReview(Again::StillEligible))
    });
    db.execute_batch("DROP TRIGGER fail_cancel_fixture;")
        .unwrap();
    action(&mut panel, &app, &ctx, Intent::Confirm);
    assert!(panel.take_terminal_refresh(Some(visit())).is_none());
    assert_eq!(
        app.read_queued_text_cancel(old).unwrap().wait().unwrap(),
        CancelQueuedTextReadback::StillEligible
    );
    action(&mut panel, &app, &ctx, Intent::Prepare);
    settle(&mut panel, &ctx, |stage| matches!(stage, Stage::Review(_)));
    assert_eq!(current(&app, message).delivery, Delivery::Queued);
    app.close().unwrap();
}

#[test]
fn wrong_overlay_or_selection_revokes_confirmation_and_accepted_close_is_not_a_rollback() {
    let (_root, _path, app) = build();
    let message = stage(&app, "target", BODY, None);
    let ctx = Context::default();
    let active = visit();
    let blocked = |overlay| {
        CancelVisit::current(
            active.window,
            active.actor,
            active.selection,
            1,
            true,
            overlay,
        )
    };
    let mut panel = QueuedCancelPanel::default();
    for moved in [
        Some(CancelVisit {
            window: epoch(87),
            ..active
        }),
        Some(CancelVisit {
            actor: 992,
            ..active
        }),
        Some(CancelVisit {
            selection: 2,
            ..active
        }),
        Some(CancelVisit { chat: 2, ..active }),
        blocked(ForeignInput {
            edit: true,
            ..ForeignInput::default()
        }),
        blocked(ForeignInput {
            media: true,
            ..ForeignInput::default()
        }),
        blocked(ForeignInput {
            forward: true,
            ..ForeignInput::default()
        }),
        CancelVisit::current(
            active.window,
            active.actor,
            active.selection,
            1,
            false,
            ForeignInput::default(),
        ),
    ] {
        ready(&mut panel, &app, &ctx, message);
        panel.handle(&app, moved, Intent::Confirm, Some(3));
        assert!(!panel.is_open());
        assert!(panel.take_admitted(moved).is_none());
        assert_eq!(current(&app, message).delivery, Delivery::Queued);
    }
    ready(&mut panel, &app, &ctx, message);
    action(&mut panel, &app, &ctx, Intent::Confirm);
    assert!(matches!(panel_stage(&panel), Stage::Submitting(..)));
    assert_eq!(panel.take_admitted(Some(active)).unwrap().message, message);
    panel.handle(&app, Some(active), Intent::Dismiss, Some(3));
    assert!(!panel.is_open());
    assert!(panel.detached.is_some());
    panel.poll(
        &ctx,
        Some(CancelVisit {
            selection: 9,
            ..active
        }),
    );
    assert!(panel.detached.is_none());
    assert!(panel.take_terminal_refresh(Some(active)).is_none());
    assert_eq!(current(&app, message).delivery, Delivery::CanceledLocally);
    app.close().unwrap();
}

mod window;
