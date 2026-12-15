use super::*;
use egui::{FullOutput, Pos2, RawInput, Rect, Shape, vec2};
use std::{path::PathBuf, thread, time::Instant};
use wasabi_backend::{Delivery, SendText, Store};

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn live() -> EditScope {
    EditScope::current(id(1), 2, 3, 1, true, Occlusion::default()).unwrap()
}

fn fixture() -> (tempfile::TempDir, PathBuf, LocalApplication, MessageId) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("edit-fixture");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "First fixture")
        .unwrap()
        .wait()
        .unwrap();
    app.track_conversation(2, "Second fixture")
        .unwrap()
        .wait()
        .unwrap();
    let original = app
        .stage_text(SendText {
            conversation: 1,
            request_key: "edit-flow",
            text: "Original queued fixture",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap()
        .wait()
        .unwrap();
    (root, path, app, original)
}

fn read(app: &LocalApplication, message: MessageId) -> EditableQueuedText {
    app.editable_queued_text(1, message)
        .unwrap()
        .wait()
        .unwrap()
        .unwrap()
}

fn stage(panel: &QueuedTextEditor) -> &Stage {
    &panel.session.as_ref().unwrap().stage
}

fn drive(panel: &mut QueuedTextEditor, ctx: &Context, predicate: impl Fn(&Stage) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !predicate(stage(panel)) {
        assert!(Instant::now() < deadline, "edit state failed to settle");
        panel.poll(ctx, Some(live()));
        thread::sleep(Duration::from_millis(1));
    }
}

fn begin(panel: &mut QueuedTextEditor, app: &LocalApplication, ctx: &Context, message: MessageId) {
    assert!(panel.begin(app, Some(live()), message.try_into().unwrap()));
    drive(panel, ctx, |phase| {
        matches!(
            phase,
            Stage::Review {
                purpose: ReadPurpose::Initial,
                ..
            }
        )
    });
}

fn frame(
    panel: &mut QueuedTextEditor,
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
            panel.poll(ctx, Some(live()));
            panel.show(app, ctx, Some(live()), Some(20));
        },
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

fn control(out: &FullOutput, label: &str) -> Pos2 {
    fn locate(shape: &Shape, label: &str) -> Option<Pos2> {
        match shape {
            Shape::Text(text) if text.galley.text() == label => {
                Some(text.pos + text.galley.size() / 2.)
            }
            Shape::Vec(shapes) => shapes.iter().find_map(|shape| locate(shape, label)),
            _ => None,
        }
    }
    out.shapes
        .iter()
        .find_map(|item| locate(&item.shape, label))
        .expect("actual labelled control")
}

fn click(panel: &mut QueuedTextEditor, app: &LocalApplication, ctx: &Context, point: Pos2) {
    for pressed in [true, false] {
        frame(
            panel,
            app,
            ctx,
            vec![
                Event::PointerMoved(point),
                Event::PointerButton {
                    pos: point,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
    }
}

fn adopt_proposal(panel: &mut QueuedTextEditor, app: &LocalApplication, ctx: &Context, text: &str) {
    frame(panel, app, ctx, Vec::new());
    panel.handle(app, ctx, Some(live()), Intent::BeginEditing, Some(20));
    let session = panel.session.as_mut().unwrap();
    let Stage::Editing { working, .. } = &mut session.stage else {
        panic!("review not adopted")
    };
    working.text = text.into();
    frame(panel, app, ctx, Vec::new());
}

#[test]
fn true_review_and_pointer_save_never_write_composer_drafts_or_mark_before_ack() {
    let (_root, path, app, message) = fixture();
    let ctx = Context::default();
    let mut panel = QueuedTextEditor::default();
    let source = app.draft(1).unwrap().wait().unwrap().version;
    let other = app.draft(2).unwrap().wait().unwrap().version;
    app.save_draft(source, "Separate source draft", None)
        .unwrap()
        .wait()
        .unwrap();
    app.save_draft(other, "Separate other draft", None)
        .unwrap()
        .wait()
        .unwrap();
    let source = app.draft(1).unwrap().wait().unwrap();
    let other = app.draft(2).unwrap().wait().unwrap();

    begin(&mut panel, &app, &ctx, message);
    frame(&mut panel, &app, &ctx, Vec::new());
    let review = frame(&mut panel, &app, &ctx, Vec::new());
    let open = control(&review, "Edit text");
    click(&mut panel, &app, &ctx, open);
    assert!(matches!(stage(&panel), Stage::Editing { .. }));
    assert!(!panel.session.as_ref().unwrap().armed);
    assert!(panel.take_reload(Some(live())).is_none());
    let original = app.context_around(1, message, 0).unwrap().wait().unwrap();
    assert_eq!(edited_label(&original.rows[0]), None);
    let widget = panel.session.as_ref().unwrap().widget;
    ctx.memory_mut(|memory| memory.request_focus(widget));
    frame(
        &mut panel,
        &app,
        &ctx,
        vec![Event::Text(" — review correction".into())],
    );
    frame(&mut panel, &app, &ctx, Vec::new());
    let editing = frame(&mut panel, &app, &ctx, Vec::new());
    let save = control(&editing, "Save local edit");
    assert_eq!(read(&app, message).text, "Original queued fixture");
    click(&mut panel, &app, &ctx, save);
    drive(&mut panel, &ctx, |phase| matches!(phase, Stage::Applied));
    let refreshed = panel.take_reload(Some(live())).unwrap();
    assert_eq!((refreshed.chat, refreshed.message), (1, message));
    assert!(panel.take_reload(Some(live())).is_none());
    assert!(egui::TextEdit::load_state(&ctx, widget).is_none());
    assert_eq!(app.draft(1).unwrap().wait().unwrap(), source);
    assert_eq!(app.draft(2).unwrap().wait().unwrap(), other);
    app.close().unwrap();
    let reopened = Store::open(&path).unwrap();
    let context = reopened.context_around(1, message, 0).unwrap();
    assert!(context.rows[0].body.contains("review correction"));
    assert_eq!(context.rows[0].delivery, Delivery::Queued);
    assert_eq!(edited_label(&context.rows[0]), Some("Edited locally"));
}

#[test]
fn held_keys_never_save_and_escape_prioritizes_popup_then_cancels_only_editor() {
    let (_root, _path, app, message) = fixture();
    let ctx = Context::default();
    let mut panel = QueuedTextEditor::default();
    begin(&mut panel, &app, &ctx, message);
    adopt_proposal(&mut panel, &app, &ctx, "Must not save");
    let widget = panel.session.as_ref().unwrap().widget;
    ctx.memory_mut(|memory| memory.request_focus(widget));
    frame(&mut panel, &app, &ctx, Vec::new());
    // Prime Enter without painting while it is held. A subsequent press is
    // a real egui repeat, regardless of the RawInput `repeat` flag supplied.
    let _ = ctx.run(
        RawInput {
            events: vec![key(Key::Enter, true)],
            ..Default::default()
        },
        |_| {},
    );
    // Once Tab handles the native focus shift, the still-held Enter cannot
    // activate any focused button. The new key release also never writes.
    frame(&mut panel, &app, &ctx, vec![key(Key::Tab, true)]);
    frame(
        &mut panel,
        &app,
        &ctx,
        vec![key(Key::Tab, false), key(Key::Enter, true)],
    );
    frame(&mut panel, &app, &ctx, vec![key(Key::Enter, false)]);
    assert!(matches!(stage(&panel), Stage::Editing { .. }));
    assert_eq!(read(&app, message).text, "Original queued fixture");
    let popup = Id::new("synthetic-own-popup");
    ctx.memory_mut(|memory| memory.open_popup(popup));
    frame(&mut panel, &app, &ctx, vec![key(Key::Escape, true)]);
    assert!(panel.is_open());
    frame(&mut panel, &app, &ctx, vec![key(Key::Escape, false)]);
    ctx.memory_mut(|memory| memory.close_popup());
    frame(&mut panel, &app, &ctx, vec![key(Key::Escape, true)]);
    assert!(!panel.is_open());
    assert!(egui::TextEdit::load_state(&ctx, widget).is_none());
    assert_eq!(read(&app, message).text, "Original queued fixture");
    app.close().unwrap();
}

#[test]
fn stale_response_copies_only_current_body_and_requires_a_new_review_and_save() {
    let (_root, _path, app, message) = fixture();
    let ctx = Context::default();
    let mut panel = QueuedTextEditor::default();
    begin(&mut panel, &app, &ctx, message);
    adopt_proposal(&mut panel, &app, &ctx, "Losing proposal");
    let version = read(&app, message).version;
    assert!(matches!(
        app.edit_queued_text(EditQueuedText {
            expected: version,
            text: "Other local correction",
            now_ms: 10
        })
        .unwrap()
        .wait()
        .unwrap(),
        EditQueuedTextOutcome::Applied(_)
    ));
    panel.handle(&app, &ctx, Some(live()), Intent::Save, Some(20));
    drive(&mut panel, &ctx, |stage| {
        matches!(
            stage,
            Stage::Review {
                purpose: ReadPurpose::Conflict,
                ..
            }
        )
    });
    let Stage::Review { current, .. } = stage(&panel) else {
        unreachable!()
    };
    assert_eq!(current.text, "Other local correction");
    panel.handle(&app, &ctx, Some(live()), Intent::Save, Some(21));
    assert!(matches!(
        stage(&panel),
        Stage::Review {
            purpose: ReadPurpose::Conflict,
            ..
        }
    ));
    assert!(panel.take_reload(Some(live())).is_none());
    adopt_proposal(&mut panel, &app, &ctx, "Only new approved correction");
    panel.handle(&app, &ctx, Some(live()), Intent::Save, Some(22));
    drive(&mut panel, &ctx, |stage| matches!(stage, Stage::Applied));
    assert_eq!(read(&app, message).text, "Only new approved correction");
    app.close().unwrap();
}

#[test]
fn lost_result_displays_unconfirmed_ordered_read_and_never_replays_even_if_equal() {
    let (_root, _path, app, message) = fixture();
    let ctx = Context::default();
    let mut panel = QueuedTextEditor::default();
    begin(&mut panel, &app, &ctx, message);
    adopt_proposal(
        &mut panel,
        &app,
        &ctx,
        "Saved without visible acknowledgment",
    );
    panel.handle(&app, &ctx, Some(live()), Intent::Save, Some(20));
    let Stage::Saving(ticket) = stage(&panel) else {
        panic!("not submitted")
    };
    // A test-owned consumer deliberately drops the real accepted ack before
    // the controller's first poll. Production never double-consumes tickets.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(result) = ticket.poll() {
            assert!(matches!(result, Ok(EditQueuedTextOutcome::Applied(_))));
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    drive(&mut panel, &ctx, |stage| matches!(stage, Stage::Uncertain));
    let committed = read(&app, message);
    assert_eq!(committed.text, "Saved without visible acknowledgment");
    frame(&mut panel, &app, &ctx, Vec::new());
    panel.handle(&app, &ctx, Some(live()), Intent::Save, Some(21));
    assert!(matches!(stage(&panel), Stage::Uncertain));
    panel.handle(&app, &ctx, Some(live()), Intent::Check, Some(22));
    drive(&mut panel, &ctx, |stage| {
        matches!(
            stage,
            Stage::Review {
                purpose: ReadPurpose::VerifyUnknown,
                ..
            }
        )
    });
    let Stage::Review { current, .. } = stage(&panel) else {
        unreachable!()
    };
    assert_eq!(current, &committed);
    assert!(panel.take_reload(Some(live())).is_none());
    panel.handle(&app, &ctx, Some(live()), Intent::Save, Some(23));
    assert!(matches!(
        stage(&panel),
        Stage::Review {
            purpose: ReadPurpose::VerifyUnknown,
            ..
        }
    ));
    assert_eq!(read(&app, message), committed);
    app.close().unwrap();
}

#[test]
fn revoked_windows_profiles_selections_and_modals_drop_unsaved_input_and_stale_ack() {
    let (_root, _path, app, message) = fixture();
    let ctx = Context::default();
    let mut panel = QueuedTextEditor::default();
    let owner = live();
    let mode = |blocked| {
        EditScope::current(
            owner.owner,
            owner.profile,
            owner.selection,
            1,
            true,
            blocked,
        )
    };
    let revisions = [
        Some(EditScope {
            owner: id(8),
            ..owner
        }),
        Some(EditScope {
            profile: 8,
            ..owner
        }),
        Some(EditScope {
            selection: 8,
            ..owner
        }),
        Some(EditScope { chat: 2, ..owner }),
        mode(Occlusion {
            media: true,
            ..Occlusion::default()
        }),
        mode(Occlusion {
            forward: true,
            ..Occlusion::default()
        }),
        mode(Occlusion {
            other: true,
            ..Occlusion::default()
        }),
        EditScope::current(
            owner.owner,
            owner.profile,
            owner.selection,
            1,
            false,
            Occlusion::default(),
        ),
    ];
    for wrong in revisions {
        begin(&mut panel, &app, &ctx, message);
        adopt_proposal(&mut panel, &app, &ctx, "Must stay in original owner only");
        panel.handle(&app, &ctx, wrong, Intent::Save, Some(20));
        assert!(!panel.is_open());
        assert!(panel.take_reload(wrong).is_none());
        assert_eq!(read(&app, message).text, "Original queued fixture");
    }
    assert!(!panel.begin(&app, None, message.try_into().unwrap()));
    begin(&mut panel, &app, &ctx, message);
    adopt_proposal(&mut panel, &app, &ctx, "Accepted before leave");
    panel.handle(&app, &ctx, Some(owner), Intent::Save, Some(20));
    assert!(matches!(stage(&panel), Stage::Saving(_)));
    assert!(panel.poll(
        &ctx,
        Some(EditScope {
            profile: 9,
            ..owner
        })
    ));
    assert!(!panel.is_open());
    assert_eq!(read(&app, message).text, "Accepted before leave");
    assert!(panel.take_reload(Some(owner)).is_none());
    app.close().unwrap();
}

#[test]
fn first_claim_wins_without_edit_or_marker_and_exact_unchanged_is_not_applied() {
    let (_root, path, app, message) = fixture();
    let ctx = Context::default();
    let mut panel = QueuedTextEditor::default();
    begin(&mut panel, &app, &ctx, message);
    adopt_proposal(&mut panel, &app, &ctx, "Original queued fixture");
    panel.handle(&app, &ctx, Some(live()), Intent::Save, Some(20));
    drive(&mut panel, &ctx, |stage| matches!(stage, Stage::Unchanged));
    assert!(panel.take_reload(Some(live())).is_none());
    panel.close(&ctx);
    begin(&mut panel, &app, &ctx, message);
    adopt_proposal(&mut panel, &app, &ctx, "Too late to alter");
    let mut store = Store::open(&path).unwrap();
    let claim = store.claim_next(21, 10).unwrap().unwrap();
    assert_eq!(claim.message.id, message);
    assert!(!claim.message.edited_locally);
    panel.handle(&app, &ctx, Some(live()), Intent::Save, Some(22));
    drive(&mut panel, &ctx, |stage| {
        matches!(stage, Stage::Unavailable)
    });
    assert!(panel.take_reload(Some(live())).is_none());
    let current = store.context_around(1, message, 0).unwrap();
    assert_eq!(current.rows[0].body, "Original queued fixture");
    assert_eq!(edited_label(&current.rows[0]), None);
    app.close().unwrap();
}

#[test]
fn unicode_payload_keeps_a_byte_bound_and_rejects_nul_without_truncating() {
    let mut buffer = WorkingText {
        text: "é".repeat(8191),
        rejected_input: false,
    };
    assert_eq!(buffer.insert_text("é", 0), 1);
    assert_eq!(buffer.text.len(), MAX_TEXT_BYTES);
    assert_eq!(buffer.insert_text("⛅", 0), 0);
    assert!(buffer.rejected_input);
    assert_eq!(buffer.text.len(), MAX_TEXT_BYTES);
    buffer.delete_char_range(0..1);
    assert_eq!(buffer.insert_text("\0", 0), 0);
    assert!(!buffer.text.contains('\0'));
    assert!(!valid_working_text(" \t\n "));
}

#[test]
fn close_after_acceptance_can_refresh_same_owner_but_never_reopens_or_replays() {
    let (_root, _path, app, message) = fixture();
    let ctx = Context::default();
    let mut panel = QueuedTextEditor::default();
    begin(&mut panel, &app, &ctx, message);
    adopt_proposal(&mut panel, &app, &ctx, "Accepted before Close");
    panel.handle(&app, &ctx, Some(live()), Intent::Save, Some(20));
    assert!(matches!(stage(&panel), Stage::Saving(_)));
    panel.handle(&app, &ctx, Some(live()), Intent::Close, Some(21));
    assert!(!panel.is_open());
    assert!(!panel.begin(&app, Some(live()), message.try_into().unwrap()));
    let committed = read(&app, message);
    let deadline = Instant::now() + Duration::from_secs(2);
    while panel.detached.is_some() {
        panel.poll(&ctx, Some(live()));
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    assert!(!panel.is_open());
    assert_eq!(panel.take_reload(Some(live())).unwrap().message, message);
    assert!(panel.take_reload(Some(live())).is_none());
    assert_eq!(committed.text, "Accepted before Close");
    assert_eq!(read(&app, message), committed);
    app.close().unwrap();
}

#[test]
fn escape_on_save_release_wins_with_no_accepted_request() {
    let (_root, _path, app, message) = fixture();
    let ctx = Context::default();
    let mut panel = QueuedTextEditor::default();
    begin(&mut panel, &app, &ctx, message);
    adopt_proposal(&mut panel, &app, &ctx, "Do not accept on same-frame Escape");
    let output = frame(&mut panel, &app, &ctx, Vec::new());
    let pos = control(&output, "Save local edit");
    let primary = |pressed| Event::PointerButton {
        pos,
        pressed,
        button: PointerButton::Primary,
        modifiers: Modifiers::NONE,
    };
    frame(
        &mut panel,
        &app,
        &ctx,
        vec![Event::PointerMoved(pos), primary(true)],
    );
    frame(
        &mut panel,
        &app,
        &ctx,
        vec![primary(false), key(Key::Escape, true)],
    );
    assert!(!panel.is_open());
    assert!(panel.detached.is_none());
    assert_eq!(read(&app, message).text, "Original queued fixture");
    app.close().unwrap();
}

#[test]
fn a_foreign_sqlite_actor_cannot_use_another_profiles_prepared_editor_token() {
    let (root, _path, app, message) = fixture();
    let foreign = LocalApplication::start(root.path().join("other-profile")).unwrap();
    foreign
        .track_conversation(1, "Alias fixture")
        .unwrap()
        .wait()
        .unwrap();
    let alias = foreign
        .stage_text(SendText {
            conversation: 1,
            request_key: "foreign-alias",
            text: "Foreign body",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(alias, message);
    let ctx = Context::default();
    let mut panel = QueuedTextEditor::default();
    begin(&mut panel, &app, &ctx, message);
    adopt_proposal(
        &mut panel,
        &app,
        &ctx,
        "A token from the first actual profile",
    );
    // Deliberately bypass the app's live profile epoch to verify the Store
    // token is an independent write barrier even at the same numeric IDs.
    panel.handle(&foreign, &ctx, Some(live()), Intent::Save, Some(20));
    drive(&mut panel, &ctx, |stage| {
        matches!(stage, Stage::Unavailable)
    });
    assert_inert(&mut panel, &app, &foreign, message);
    app.close().unwrap();
    foreign.close().unwrap();
}

fn assert_inert(
    panel: &mut QueuedTextEditor,
    app: &LocalApplication,
    foreign: &LocalApplication,
    message: MessageId,
) {
    assert!(panel.take_reload(Some(live())).is_none());
    assert_eq!(read(app, message).text, "Original queued fixture");
    assert_eq!(read(foreign, message).text, "Foreign body");
}

mod window;
