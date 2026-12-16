use super::*;
use eframe::egui::{Event, Pos2, RawInput, Rect, Vec2};
use wasabi_backend::{Delivery, Message};

fn owner() -> PinVisit {
    PinVisit {
        actor_epoch: NonZeroU128::new(7).unwrap(),
        view_session: 1,
        selection: 2,
        chat: 3,
        pane: 4,
    }
}

fn snapshot(version: u64, target: PinTarget, text: Option<&str>) -> PinSnapshot<u64> {
    PinSnapshot {
        state: PinState { version, target },
        summary: text.map(str::to_string),
    }
}

fn marker(controller: &mut WorkspaceMessagePin<u64>, visit: PinVisit) {
    let read = controller.sync_visit(Some(visit)).unwrap();
    controller.finish_read(read, Ok(snapshot(5, PinTarget::Saved(22), Some("Old pin"))));
}

fn saved(chat: ConversationId, id: MessageId, body: &str, delivery: Delivery) -> Message {
    Message {
        id,
        conversation: chat,
        body: body.into(),
        reply_to: None,
        created_ms: 0,
        delivery,
        forwarded_locally: false,
        edited_locally: false,
        #[cfg(target_os = "linux")]
        image: None,
        #[cfg(target_os = "linux")]
        group_author: None,
        #[cfg(target_os = "linux")]
        received_media: None,
        #[cfg(target_os = "linux")]
        linked_poll: None,
        #[cfg(target_os = "linux")]
        linked_quote: None,
        #[cfg(target_os = "linux")]
        linked_reactions: [0; 7],
        #[cfg(target_os = "linux")]
        edited_on_whatsapp: false,
        #[cfg(target_os = "linux")]
        revoked_on_whatsapp: false,
    }
}

fn exact(chat: ConversationId) -> RevealAnswer<u64> {
    RevealAnswer::Exact {
        state: PinState {
            version: 5,
            target: PinTarget::Saved(22),
        },
        context: MessageContext {
            anchor: 22,
            rows: vec![
                saved(chat, 8, "Older neighbor", Delivery::Queued),
                saved(chat, 22, "The exact saved pin", Delivery::CanceledLocally),
                saved(chat, 51, "Newer neighbor", Delivery::Received),
            ],
        },
    }
}

#[test]
fn no_pin_is_quiet_but_an_unavailable_pin_can_be_removed_explicitly() {
    let mut ui = WorkspaceMessagePin::default();
    let visit = owner();
    let request = ui.sync_visit(Some(visit)).unwrap();
    assert!(ui.sync_visit(Some(visit)).is_none());
    assert!(!ui.has_banner(visit));
    ui.finish_read(request, Ok(snapshot(1, PinTarget::None, None)));
    assert!(!ui.has_banner(visit));
    assert!(!ui.allows_removal(visit, &1, Foreground::Free));
    let next = ui.invalidate_after_accepted_change(visit).unwrap();
    ui.finish_read(next, Ok(snapshot(2, PinTarget::Unavailable, None)));
    assert!(ui.has_banner(visit));
    assert!(ui.allows_removal(visit, &2, Foreground::Free));
    assert!(!ui.allows_removal(visit, &2, Foreground::OtherOwner));
    assert!(
        ui.begin_reveal(visit, &2, 22, Foreground::Free, None)
            .is_none()
    );
}

#[test]
fn stale_same_numeric_id_cannot_show_after_session_actor_or_selection_switch() {
    let old = owner();
    for next in [
        PinVisit {
            selection: old.selection + 1,
            ..old
        },
        PinVisit {
            view_session: old.view_session + 1,
            ..old
        },
        PinVisit {
            // Identical low bits must not alias another actual DurableText.
            actor_epoch: NonZeroU128::new((1_u128 << 120) | old.actor_epoch.get()).unwrap(),
            ..old
        },
        PinVisit {
            pane: old.pane + 1,
            ..old
        },
    ] {
        let mut ui = WorkspaceMessagePin::default();
        marker(&mut ui, old);
        let reveal = ui
            .begin_reveal(old, &5, 22, Foreground::Free, None)
            .unwrap();
        assert!(!ui.covers_chat(old));
        let read = ui.sync_visit(Some(next)).unwrap();
        ui.finish_read(
            read,
            Ok(snapshot(5, PinTarget::Saved(22), Some("New scope"))),
        );
        ui.finish_reveal(reveal.stamp, Ok(exact(old.chat)), Foreground::Free);
        assert!(!ui.covers_chat(next));
        assert!(
            ui.begin_reveal(old, &5, 22, Foreground::Free, None)
                .is_none()
        );
        assert!(
            ui.begin_reveal(next, &5, 22, Foreground::Free, None)
                .is_some()
        );
    }
}

#[test]
fn pending_context_yields_and_same_chat_accepted_change_rejects_old_answer() {
    let visit = owner();
    let mut ui = WorkspaceMessagePin::default();
    marker(&mut ui, visit);
    let first = ui
        .begin_reveal(visit, &5, 22, Foreground::Free, None)
        .unwrap();
    ui.finish_reveal(first.stamp, Ok(exact(visit.chat)), Foreground::OtherOwner);
    assert!(!ui.covers_chat(visit));
    let second = ui
        .begin_reveal(visit, &5, 22, Foreground::Free, None)
        .unwrap();
    let fresh = ui.invalidate_after_accepted_change(visit).unwrap();
    ui.finish_reveal(second.stamp, Ok(exact(visit.chat)), Foreground::Free);
    assert!(!ui.covers_chat(visit));
    ui.finish_read(
        fresh,
        Ok(snapshot(6, PinTarget::Saved(23), Some("Updated"))),
    );
    assert!(
        ui.begin_reveal(visit, &5, 22, Foreground::Free, None)
            .is_none()
    );
    assert!(
        ui.begin_reveal(visit, &6, 23, Foreground::Free, None)
            .is_some()
    );
}

#[test]
fn exact_nearby_context_never_substitutes_for_a_missing_or_foreign_anchor() {
    let visit = owner();
    let mut ui = WorkspaceMessagePin::default();
    for wrong in [
        MessageContext {
            anchor: 22,
            rows: vec![saved(visit.chat, 21, "Nearby", Delivery::Queued)],
        },
        MessageContext {
            anchor: 22,
            rows: vec![saved(9, 22, "Foreign", Delivery::Queued)],
        },
        MessageContext {
            anchor: 22,
            rows: vec![
                saved(visit.chat, 22, "Exact", Delivery::Queued),
                saved(visit.chat, 22, "Duplicate", Delivery::Received),
            ],
        },
    ] {
        ui.sync_visit(None);
        marker(&mut ui, visit);
        let req = ui
            .begin_reveal(visit, &5, 22, Foreground::Free, None)
            .unwrap();
        ui.finish_reveal(
            req.stamp,
            Ok(RevealAnswer::Exact {
                state: PinState {
                    version: 5,
                    target: PinTarget::Saved(22),
                },
                context: wrong,
            }),
            Foreground::Free,
        );
        assert!(!ui.covers_chat(visit));
        assert!(ui.retry(visit, Foreground::Free).is_some());
    }
}

#[test]
fn frame_escape_closes_only_real_inspector_and_restores_no_foreign_focus() {
    let ctx = Context::default();
    let visit = owner();
    let focus = FocusBookmark {
        visit,
        widget: Id::new("test-owned-draft"),
    };
    let mut ui = WorkspaceMessagePin::default();
    marker(&mut ui, visit);
    let req = ui
        .begin_reveal(visit, &5, 22, Foreground::Free, Some(focus))
        .unwrap();
    ui.finish_reveal(req.stamp, Ok(exact(visit.chat)), Foreground::Free);
    let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280., 800.));
    let _ = ctx.run(
        RawInput {
            screen_rect: Some(screen),
            ..RawInput::default()
        },
        |ctx| {
            assert!(ui.inspector(ctx, visit, Foreground::Free).is_none());
        },
    );
    let escape = Event::Key {
        key: Key::Escape,
        physical_key: Some(Key::Escape),
        modifiers: Modifiers::NONE,
        pressed: true,
        repeat: false,
    };
    let _ = ctx.run(
        RawInput {
            screen_rect: Some(screen),
            events: vec![escape.clone()],
            ..RawInput::default()
        },
        |ctx| {
            let closed = ui
                .inspector(ctx, visit, Foreground::Free)
                .expect("owner closes its cover");
            assert_eq!(closed.restore_focus.unwrap().widget, focus.widget);
        },
    );
    assert!(!ui.covers_chat(visit));
    let req = ui
        .begin_reveal(visit, &5, 22, Foreground::Free, Some(focus))
        .unwrap();
    ui.finish_reveal(req.stamp, Ok(exact(visit.chat)), Foreground::Free);
    let _ = ctx.run(
        RawInput {
            screen_rect: Some(screen),
            events: vec![escape],
            ..RawInput::default()
        },
        |ctx| {
            assert!(ui.inspector(ctx, visit, Foreground::OtherOwner).is_none());
            assert!(ctx.input(|input| input.key_pressed(Key::Escape)));
        },
    );
    assert!(!ui.covers_chat(visit));
}

#[test]
fn preview_respects_the_bounded_context_and_utf8_text() {
    let visit = owner();
    let mut body = "é".repeat(200);
    body.insert(0, '\n');
    let result = project_exact(
        MessageContext {
            anchor: 22,
            rows: vec![saved(visit.chat, 22, &body, Delivery::Received)],
        },
        visit.chat,
        22,
    )
    .unwrap();
    assert!(!result.0[0].text.contains('\n'));
    assert!(result.1.unwrap().len() <= SUMMARY_BYTES);

    let too_many = MessageContext {
        anchor: 22,
        rows: (1..=22)
            .map(|id| saved(visit.chat, id, "bounded", Delivery::Queued))
            .collect(),
    };
    assert!(project_exact(too_many, visit.chat, 22).is_none());
}
