use super::{BadgeRead, LocalReactions, Pane, PaneKey, ViewEpoch, Visible};
use std::num::NonZeroU64;
use wasabi_backend::message_reactions::LocalReaction;

fn key() -> PaneKey {
    PaneKey {
        window: NonZeroU64::MIN,
        actor: 97,
        selection: 8,
        chat: 1024,
        pane: Pane::Ordinary,
    }
}

#[test]
fn clipped_badge_scope_does_not_follow_a_numeric_alias_or_reentered_pane() {
    let mut epoch = ViewEpoch::default();
    let key = key();
    let ordinary = epoch.synchronize(Some(key)).unwrap();
    assert!(epoch.synchronize(Some(key)) == Some(ordinary));
    let mut lane = LocalReactions::default();
    lane.prune(Some(ordinary), true);
    lane.entries
        .insert(9, BadgeRead::Ready(Some(LocalReaction::Like)));
    assert_eq!(lane.badge(ordinary, 9), Some(LocalReaction::Like));

    for different in [
        PaneKey {
            window: NonZeroU64::new(2).unwrap(),
            ..key
        },
        PaneKey { actor: 98, ..key },
        PaneKey {
            selection: 9,
            ..key
        },
        PaneKey { chat: 1025, ..key },
        PaneKey {
            pane: Pane::Earlier,
            ..key
        },
        PaneKey {
            pane: Pane::Context(9),
            ..key
        },
        PaneKey {
            pane: Pane::Archived,
            ..key
        },
    ] {
        let next = epoch.synchronize(Some(different)).unwrap();
        assert!(next != ordinary);
        assert_eq!(lane.badge(next, 9), None);
    }
    assert!(epoch.synchronize(None).is_none());
    let reopened = epoch.synchronize(Some(key)).unwrap();
    assert!(reopened != ordinary);
    lane.prune(Some(reopened), true);
    assert_eq!(lane.badge(ordinary, 9), None);
    assert_eq!(lane.badge(reopened, 9), None);
}

#[test]
fn viewport_sighting_budget_excludes_foreign_invalid_and_duplicate_ids() {
    let visit = ViewEpoch::default().synchronize(Some(key())).unwrap();
    let mut seen = Visible::new(visit);
    seen.add_verified_row(0);
    seen.add_verified_row(u64::MAX);
    for i in 1..=100 {
        seen.add_verified_row(i);
        seen.add_verified_row(i);
    }
    assert_eq!(seen.rows, (1_i64..=32).collect::<Vec<_>>());
}

#[test]
fn retired_foreground_read_blocks_reopening_until_the_worker_reply_is_drained() {
    use eframe::egui::Context;
    use wasabi_backend::{Store, application::LocalApplication, local_chats::CreateLocalChat};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("single-foreground");
    let mut store = Store::open(&path).unwrap();
    let chat = store
        .create_local_chat(CreateLocalChat {
            request_key: [8; 16],
            label: "Exact foreground",
        })
        .unwrap();
    let app = LocalApplication::start(path).unwrap();
    let ctx = Context::default();
    let visit = ViewEpoch::default()
        .synchronize(Some(PaneKey {
            chat: chat.id,
            ..key()
        }))
        .unwrap();
    let mut lane = LocalReactions::default();
    let mut frame = Visible::new(visit);
    frame.add_verified_row(9); // Missing message makes a deterministic, terminal read result.
    lane.project(&app, &ctx, Some(&frame), true);
    assert!(lane.begin(&app, &ctx, visit, 9));
    lane.prune(Some(visit), false);
    assert!(!lane.is_open());
    assert!(!lane.begin(&app, &ctx, visit, 9));
    assert!(
        app.local_message_reaction(chat.id, 9)
            .unwrap()
            .wait()
            .is_err()
    );
    lane.project(&app, &ctx, Some(&frame), true);
    assert!(lane.begin(&app, &ctx, visit, 9));
    app.close().unwrap();
}
