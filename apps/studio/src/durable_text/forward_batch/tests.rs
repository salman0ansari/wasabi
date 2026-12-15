use super::{
    BatchForward, Choice, Entry, Frozen, Intent, MISSING, Recovery, Scope, Selection, Stage,
    Target, exact_copies, exact_review,
};
use eframe::egui::Context;
use std::{num::NonZeroU64, path::Path};
use wasabi_backend::{
    SendText, Store,
    application::LocalApplication,
    forward_text::batch::{ForwardBatchCopy, ForwardBatchTarget},
    inbox_state::Change,
    local_chats::CreateLocalChat,
};

fn choose(id: i64) -> Choice {
    Choice {
        id,
        label: format!("Local fixture {id}"),
    }
}

#[test]
fn chooser_bounds_distinct_others_across_pages_and_reviews_exact_ids() {
    let mut selected = Selection::default();
    selected.toggle(1024, &choose(1024));
    selected.toggle(1024, &choose(0));
    assert!(!selected.ready());
    for row in [1025, 1026, 1027, 1028, 1029, 1030] {
        selected.toggle(1024, &choose(row));
    }
    let ids = vec![1025, 1026, 1027, 1028, 1029];
    assert_eq!(selected.ids(), ids);
    let review: Vec<_> = ids
        .iter()
        .map(|&conversation| ForwardBatchTarget {
            conversation,
            title: "Duplicate local label".into(),
        })
        .collect();
    assert!(exact_review(&review, &ids));
    assert!(!exact_review(&review, &[1025, 1026, 1027, 1028, 1030]));
    let copies: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(index, &conversation)| ForwardBatchCopy {
            conversation,
            message: index as i64 + 9,
        })
        .collect();
    assert!(exact_copies(&copies, &ids));
    assert!(!exact_copies(&copies[..4], &ids));
    let mut duplicate = copies;
    duplicate[1].message = duplicate[0].message;
    assert!(!exact_copies(&duplicate, &ids));
    selected.toggle(1024, &choose(1027));
    assert_eq!(selected.ids(), [1025, 1026, 1028, 1029]);
}

fn setup(path: &Path) -> (Store, Scope, i64, Vec<i64>) {
    let mut db = Store::open(path).unwrap();
    let mut chat = |slot: u8, label: &str| {
        db.create_local_chat(CreateLocalChat {
            request_key: [slot; 16],
            label,
        })
        .unwrap()
        .id
    };
    let source = chat(1, "Origin");
    let a = chat(2, "Duplicate name");
    let b = chat(3, "Duplicate name");
    let row = db
        .enqueue_text(SendText {
            conversation: source,
            request_key: "forward-batch-fixture",
            text: "Only one exact source message",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap();
    let scope = Scope {
        window: NonZeroU64::MIN,
        actor: (1_u128 << 100) | 3,
        selection: 12,
        chat: source,
    };
    (db, scope, row, vec![a, b])
}

#[test]
fn missing_explicit_receipt_on_another_row_cannot_replay_the_old_batch() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("missing");
    let (mut db, scope, row, targets) = setup(&path);
    let source = db.forward_source(scope.chat, row).unwrap();
    let prepared = db.prepare_forward_batch(source, &targets).unwrap();
    let old_prefs = db.conversation_preferences(scope.chat).unwrap();
    db.update_conversation(scope.chat, old_prefs.revision, Change::Archive(true))
        .unwrap();
    let new_chat = targets[0];
    let alternate = db
        .enqueue_text(SendText {
            conversation: new_chat,
            request_key: "other-visible-local-row",
            text: "An unrelated genuine committed row",
            reply_to: None,
            now_ms: 2,
        })
        .unwrap();
    let app = LocalApplication::start(path).unwrap();
    let ctx = Context::default();
    let mut lane = BatchForward::default();
    let visit = lane.synchronize(Some(scope), &ctx).unwrap();
    let origin = Target {
        visit,
        message: row,
        kind: Entry::ReviewNew,
    };
    lane.recovery = Some(Recovery {
        target: origin,
        frozen: Frozen {
            review: prepared.review,
            request_key: [77; 16],
            now_ms: 3,
            targets: targets.clone(),
        },
    });
    let new_scope = Scope {
        chat: new_chat,
        selection: 14,
        ..scope
    };
    let alternate_visit = lane.synchronize(Some(new_scope), &ctx).unwrap();
    let alternate_target = Target {
        visit: alternate_visit,
        message: alternate,
        kind: Entry::CheckPrevious,
    };
    assert!(lane.begin(&app, alternate_target, &ctx));
    assert!(lane.panel.as_ref().unwrap().receipt_origin == origin);
    {
        let panel = lane.panel.as_mut().unwrap();
        assert!(matches!(panel.stage, Stage::Uncertain(_)));
        panel.intent(&app, Intent::Confirm, Some(4));
        assert!(matches!(panel.stage, Stage::Uncertain(_)));
        panel.intent(&app, Intent::Check, None);
    }
    app.conversation_summary(new_chat).unwrap().wait().unwrap();
    let panel = lane.panel.as_mut().unwrap();
    assert!(panel.poll(&app, &ctx).is_none());
    assert!(matches!(panel.stage, Stage::Refused(MISSING)));
    panel.intent(&app, Intent::Confirm, Some(6));
    assert_eq!(db.page(new_chat, None, 10).unwrap().len(), 1);
    assert!(db.page(targets[1], None, 10).unwrap().is_empty());
    lane.close(&ctx);
    assert!(lane.recovery.is_none());
    app.close().unwrap();
}

#[test]
fn a_closing_confirmed_review_drains_one_atomic_write_and_never_retains_a_fake_status() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("closing");
    let (db, scope, row, targets) = setup(&path);
    let source = db.forward_source(scope.chat, row).unwrap();
    let prepared = db.prepare_forward_batch(source, &targets).unwrap();
    let app = LocalApplication::start(path).unwrap();
    let ctx = Context::default();
    let mut lane = BatchForward::default();
    let visit = lane.synchronize(Some(scope), &ctx).unwrap();
    let target = Target {
        visit,
        message: row,
        kind: Entry::ReviewNew,
    };
    assert!(lane.begin(&app, target, &ctx));
    app.conversation_summary(scope.chat)
        .unwrap()
        .wait()
        .unwrap();
    {
        let panel = lane.panel.as_mut().unwrap();
        panel.poll(&app, &ctx);
    }
    app.conversation_summary(scope.chat)
        .unwrap()
        .wait()
        .unwrap();
    {
        let panel = lane.panel.as_mut().unwrap();
        panel.poll(&app, &ctx);
        for id in targets.iter().copied() {
            panel.selected.toggle(scope.chat, &choose(id));
        }
        panel.enter(Stage::Review(prepared));
        panel.intent(&app, Intent::Confirm, Some(3));
        assert!(matches!(panel.stage, Stage::Review(_)));
        panel.armed = true;
        panel.intent(&app, Intent::Confirm, Some(3));
        assert!(matches!(panel.stage, Stage::Saving(..)));
    }
    lane.close(&ctx);
    assert!(!lane.open());
    assert!(!lane.available());
    app.conversation_summary(scope.chat)
        .unwrap()
        .wait()
        .unwrap();
    let rows = lane.drain(&ctx).unwrap();
    assert!(exact_copies(&rows, &targets));
    assert!(lane.recovery.is_none());
    assert!(lane.available());
    for chat in targets {
        let rows = db.page(chat, None, 8).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].forwarded_locally);
        assert_eq!(rows[0].reply_to, None);
    }
    assert_eq!(db.page(scope.chat, None, 8).unwrap().len(), 1);
    app.close().unwrap();
}
