use super::{Inspector, Scope, State, Target, matches_target, message_time, state_label};
use eframe::egui::{Context, Event, Key, Modifiers, RawInput};
use std::{num::NonZeroU64, path::Path};
use wasabi_backend::{
    SendText, Store, application::LocalApplication, local_chats::CreateLocalChat,
    local_message_info::LocalMessageState,
};

fn fixture(path: &Path) -> (Store, Scope, i64) {
    let mut store = Store::open(path).unwrap();
    let chat = store
        .create_local_chat(CreateLocalChat {
            request_key: [86; 16],
            label: "Fixture local info",
        })
        .unwrap()
        .id;
    let row = store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: "scoped-message-info",
            text: "The inspector must never fetch this body",
            reply_to: None,
            now_ms: 1_705_000_000_127,
        })
        .unwrap();
    let scope = Scope {
        window: NonZeroU64::MIN,
        actor: (1_u128 << 103) | 7,
        selection: 4,
        chat,
    };
    (store, scope, row)
}

#[test]
fn typed_metadata_labels_and_time_do_not_imply_live_status_or_guess_dates() {
    assert_eq!(message_time(0), "1970-01-01T00:00:00Z");
    assert_eq!(message_time(127), "1970-01-01T00:00:00.127Z");
    assert_eq!(message_time(i64::MAX), "Time unavailable");
    assert_eq!(message_time(-1), "Time unavailable");
    assert_eq!(
        state_label(LocalMessageState::IncomingSaved),
        "Incoming · Recorded locally"
    );
    assert_eq!(
        state_label(LocalMessageState::OutgoingQueuedBeforeFirstClaim),
        "Outgoing · Queued locally"
    );
    assert_eq!(
        state_label(LocalMessageState::OutgoingCanceledLocally),
        "Outgoing · Canceled locally"
    );
    assert_eq!(
        state_label(LocalMessageState::OutgoingSaved),
        "Outgoing · Stored locally"
    );
}

#[test]
fn pane_reentry_retires_unobserved_response_before_another_exact_read() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("pane-read");
    let (db, scope, row) = fixture(&path);
    let before = db.page(scope.chat, None, 8).unwrap();
    let ctx = Context::default();
    let app = LocalApplication::start(path).unwrap();
    let mut inspector = Inspector::default();
    let visit = inspector.synchronize(&ctx, Some(scope)).unwrap();
    let target = Target {
        visit,
        message: row,
    };
    assert!(inspector.begin(&app, &ctx, target));
    inspector.synchronize(&ctx, None);
    let current = inspector.synchronize(&ctx, Some(scope)).unwrap();
    assert!(current != visit);
    assert!(inspector.retired.is_some());
    assert!(!inspector.begin(&app, &ctx, target));
    assert!(!inspector.begin(
        &app,
        &ctx,
        Target {
            visit: current,
            message: row
        }
    ));
    let info = app
        .local_message_info(scope.chat, row)
        .unwrap()
        .wait()
        .unwrap();
    assert!(matches_target(&info, target));
    assert!(!matches_target(
        &info,
        Target {
            message: row + 1,
            ..target
        }
    ));
    inspector.drain(&ctx);
    assert!(inspector.retired.is_none());
    assert!(!inspector.begin(&app, &ctx, target));
    assert!(inspector.begin(
        &app,
        &ctx,
        Target {
            visit: current,
            message: row
        }
    ));
    assert_eq!(db.page(scope.chat, None, 8).unwrap(), before);
    app.close().unwrap();
}

#[test]
fn exact_actor_and_window_changes_cancel_before_payload_adoption_and_escape_wins() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("owner-close");
    let (db, scope, row) = fixture(&path);
    let before = db.local_message_info(scope.chat, row).unwrap();
    let app = LocalApplication::start(path).unwrap();
    let ctx = Context::default();
    let mut inspector = Inspector::default();
    let visit = inspector.synchronize(&ctx, Some(scope)).unwrap();
    let target = Target {
        visit,
        message: row,
    };
    assert!(inspector.begin(&app, &ctx, target));
    app.local_message_info(scope.chat, row)
        .unwrap()
        .wait()
        .unwrap();
    let different = [
        Scope { actor: 7, ..scope },
        Scope {
            window: NonZeroU64::new(2).unwrap(),
            ..scope
        },
        Scope {
            selection: 5,
            ..scope
        },
        Scope {
            chat: scope.chat + 1,
            ..scope
        },
    ];
    for stale in different {
        assert!(inspector.synchronize(&ctx, Some(stale)) != Some(visit));
        assert!(!inspector.open());
        assert!(!inspector.begin(&app, &ctx, target));
    }
    inspector.drain(&ctx);
    let returned = inspector.synchronize(&ctx, Some(scope)).unwrap();
    assert!(inspector.begin(
        &app,
        &ctx,
        Target {
            visit: returned,
            message: row
        }
    ));
    app.local_message_info(scope.chat, row)
        .unwrap()
        .wait()
        .unwrap();
    assert!(matches!(
        inspector.panel.as_ref().map(|panel| &panel.state),
        Some(State::Reading(_))
    ));
    let _ = ctx.run(
        RawInput {
            events: vec![Event::Key {
                key: Key::Escape,
                physical_key: Some(Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            ..RawInput::default()
        },
        |ctx| inspector.show(ctx, crate::shell::palette(false)),
    );
    assert!(!inspector.open());
    assert!(inspector.retired.is_some());
    assert_eq!(db.local_message_info(scope.chat, row).unwrap(), before);
    app.close().unwrap();
}
