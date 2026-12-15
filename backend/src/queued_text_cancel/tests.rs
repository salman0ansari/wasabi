use std::sync::{Arc, Barrier};

use super::*;
use crate::{
    Delivery, InboundReceipt, InboundText, Outcome, Reconciled, SearchText, SearchVisibility,
    SendText, VisibleSearchText,
    application::LocalApplication,
    drafts::EnqueueDraft,
    forward_text::{ForwardOutcome, ForwardReceipt, ForwardText},
    inbox_state::Change,
    queued_text_edit::{EditQueuedText, EditQueuedTextOutcome},
};

fn fixture() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("profile")).unwrap();
    store.put_conversation(1, "Synthetic first").unwrap();
    store.put_conversation(2, "Synthetic second").unwrap();
    (root, store)
}

fn send<'a>(chat: ConversationId, key: &'a str, text: &'a str) -> SendText<'a> {
    SendText {
        conversation: chat,
        request_key: key,
        text,
        reply_to: None,
        now_ms: 7,
    }
}

fn prepare(store: &Store, chat: ConversationId, id: MessageId) -> CancelableQueuedText {
    store.prepare_queued_text_cancel(chat, id).unwrap().unwrap()
}

fn intent(expected: CancelQueuedTextVersion) -> CancelQueuedText {
    CancelQueuedText {
        expected,
        now_ms: 9,
    }
}

#[test]
fn edited_row_stays_visible_in_every_projection_and_immutable_replay_stays_terminal() {
    use CancelQueuedTextOutcome as Result;
    use CancelQueuedTextReadback as Readback;

    let (root, mut store) = fixture();
    let quote = store.enqueue_text(send(1, "quote", "vanilla")).unwrap();
    let original = SendText {
        reply_to: Some(quote),
        ..send(1, "standalone", "chestnut")
    };
    let id = store.enqueue_text(original).unwrap();
    let before = prepare(&store, 1, id);
    assert_eq!(
        store.read_queued_text_cancel(before.version).unwrap(),
        Readback::StillEligible
    );
    let editable = store.editable_queued_text(1, id).unwrap().unwrap();
    let EditQueuedTextOutcome::Applied(edited_version) = store
        .edit_queued_text(EditQueuedText {
            expected: editable.version,
            text: "cardamom",
            now_ms: 8,
        })
        .unwrap()
    else {
        panic!("fixture edit not applied");
    };

    let marker = store.message_star(1, id).unwrap();
    store.set_message_star(marker.version, true).unwrap();
    let star = store.message_star(1, id).unwrap();
    let preference = store.conversation_preferences(1).unwrap();
    store
        .update_conversation(1, preference.revision, Change::Archive(true))
        .unwrap();
    let archived = store.conversation_preferences(1).unwrap();

    assert_eq!(
        store.cancel_queued_text(intent(before.version)).unwrap(),
        Result::Stale
    );
    assert_eq!(
        store.read_queued_text_cancel(before.version).unwrap(),
        Readback::Stale
    );
    let current = prepare(&store, 1, id);
    assert_eq!(current.text, "cardamom");
    assert!(!format!("{current:?}").contains("cardamom"));
    assert_eq!(
        store.cancel_queued_text(intent(current.version)).unwrap(),
        Result::CanceledLocally
    );
    assert!(store.prepare_queued_text_cancel(1, id).unwrap().is_none());
    assert!(store.editable_queued_text(1, id).unwrap().is_none());
    assert_eq!(
        store
            .edit_queued_text(EditQueuedText {
                expected: edited_version,
                text: "must not edit a terminal row",
                now_ms: 10,
            })
            .unwrap(),
        EditQueuedTextOutcome::Unavailable
    );
    drop(store);

    let mut store = Store::open(&root.path().join("profile")).unwrap();
    assert_eq!(
        store.read_queued_text_cancel(current.version).unwrap(),
        Readback::CanceledLocally
    );
    assert_eq!(
        store
            .cancel_queued_text(CancelQueuedText {
                now_ms: 20,
                ..intent(current.version)
            })
            .unwrap(),
        Result::AlreadyCanceledLocally
    );
    assert_eq!(store.enqueue_text(original).unwrap(), id);
    assert!(matches!(
        store.enqueue_text(SendText {
            text: "cardamom",
            ..original
        }),
        Err(Error::Conflict)
    ));
    let raw = store
        .conn
        .query_row(
            "SELECT m.body,o.phase,o.attempt,o.ready_ms,o.canceled_local_ms
             FROM messages m JOIN outbox o ON o.message_id=m.id WHERE m.id=?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(raw, ("chestnut".into(), 0, 0, 7, 9));
    assert_eq!(store.message_star(1, id).unwrap(), star);
    assert_eq!(store.conversation_preferences(1).unwrap(), archived);

    let page = store.page(1, None, 20).unwrap();
    assert_eq!(page.len(), 2);
    let row = &page[0];
    assert_eq!(row.delivery, Delivery::CanceledLocally);
    assert_eq!(row.body, "cardamom");
    assert_eq!(row.reply_to, Some(quote));
    assert_eq!(row.created_ms, original.now_ms);
    assert!(row.edited_locally);
    assert_eq!(
        store.context_around(1, id, 0).unwrap().rows.as_slice(),
        std::slice::from_ref(row)
    );
    assert_eq!(
        store
            .search_messages(SearchText {
                query: "cardamom",
                conversation: Some(1),
                before: None,
                limit: 10,
            })
            .unwrap()
            .rows
            .as_slice(),
        std::slice::from_ref(row)
    );
    let visible = |visibility| {
        store
            .search_visible_messages(VisibleSearchText {
                query: "cardamom",
                visibility,
                conversation: Some(1),
                before: None,
                limit: 10,
            })
            .unwrap()
            .rows
    };
    assert!(visible(SearchVisibility::Inbox).is_empty());
    assert_eq!(
        visible(SearchVisibility::Archived).as_slice(),
        std::slice::from_ref(row)
    );
    assert!(
        store
            .search_messages(SearchText {
                query: "chestnut",
                conversation: Some(1),
                before: None,
                limit: 10,
            })
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn draft_replay_and_committed_forward_survive_but_no_new_forward_mints_or_commits() {
    let (root, mut store) = fixture();
    let saved = store
        .save_draft(store.draft(1).unwrap().version, "olive", None)
        .unwrap();
    let cmd = EnqueueDraft {
        version: saved.version,
        request_key: "draft-origin",
        now_ms: 7,
    };
    let id = store.enqueue_draft(cmd).unwrap();
    let new_draft = store
        .save_draft(store.draft(1).unwrap().version, "newer unsent", None)
        .unwrap();
    let dest_draft = store
        .save_draft(store.draft(2).unwrap().version, "independent unsent", None)
        .unwrap();

    let forward = ForwardText {
        source: store.forward_source(1, id).unwrap(),
        destination: store.forward_destination(2).unwrap(),
        request_key: "prior-forward",
        now_ms: 8,
    };
    let ForwardOutcome::QueuedLocally { message: copy } =
        store.enqueue_forward_text(forward).unwrap()
    else {
        panic!("fixture forward not written");
    };
    assert!(store.prepare_queued_text_cancel(2, copy).unwrap().is_none());
    let uncommitted = ForwardText {
        request_key: "not-yet-forwarded",
        ..forward
    };

    let approved = prepare(&store, 1, id).version;
    assert_eq!(
        store.cancel_queued_text(intent(approved)).unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    drop(store);
    let mut store = Store::open(&root.path().join("profile")).unwrap();

    assert_eq!(store.enqueue_draft(cmd).unwrap(), id);
    assert!(matches!(
        store.enqueue_text(send(1, "draft-origin", "olive")),
        Err(Error::Conflict)
    ));
    assert_eq!(store.draft(1).unwrap(), new_draft);
    assert_eq!(store.draft(2).unwrap(), dest_draft);
    assert_eq!(
        store.forward_receipt(forward).unwrap(),
        ForwardReceipt::Stored { message: copy }
    );
    assert_eq!(
        store.enqueue_forward_text(forward).unwrap(),
        ForwardOutcome::AlreadyStored { message: copy }
    );
    assert_eq!(
        store.forward_receipt(uncommitted).unwrap(),
        ForwardReceipt::Missing
    );
    assert!(matches!(
        store.enqueue_forward_text(uncommitted),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        store.forward_source(1, id),
        Err(Error::MissingReference)
    ));
    assert_eq!(
        store.page(1, None, 10).unwrap()[0].delivery,
        Delivery::CanceledLocally
    );
    let copies = store.page(2, None, 10).unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].id, copy);
    assert_eq!(copies[0].delivery, Delivery::Queued);
    assert!(copies[0].forwarded_locally);
}

#[test]
fn cancel_head_advances_same_chat_without_unblocking_any_other_unresolved_predecessor() {
    let (_root, mut store) = fixture();
    let canceled = store
        .enqueue_text(send(1, "terminal", "terminal local"))
        .unwrap();
    let uncertain = store
        .enqueue_text(send(2, "unresolved", "earlier second"))
        .unwrap();
    let next = store.enqueue_text(send(1, "next", "next first")).unwrap();
    let blocked = store
        .enqueue_text(send(2, "still-blocked", "later second"))
        .unwrap();
    let approved = prepare(&store, 1, canceled).version;
    assert_eq!(
        store.cancel_queued_text(intent(approved)).unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    let other = store.claim_next(9, 5).unwrap().unwrap();
    assert_eq!(other.message.id, uncertain);
    store.finish(other.token, Outcome::Uncertain, 10).unwrap();
    let candidate = store.claim_next(10, 5).unwrap().unwrap();
    assert_eq!(candidate.message.id, next);
    store
        .finish(candidate.token, Outcome::Confirmed, 11)
        .unwrap();
    assert!(store.claim_next(11, 5).unwrap().is_none());
    assert_eq!(store.page(2, None, 10).unwrap()[0].id, blocked);
    store
        .reconcile(uncertain, Reconciled::NonAcceptanceConfirmed, 12)
        .unwrap();
    assert_eq!(
        store.claim_next(12, 5).unwrap().unwrap().message.id,
        uncertain
    );
}

#[test]
fn scope_and_first_attempt_checks_refuse_aliases_inbound_images_and_reconciled_queue() {
    let (root, mut store) = fixture();
    let id = store.enqueue_text(send(1, "own", "scope private")).unwrap();
    let approved = prepare(&store, 1, id).version;
    assert!(store.prepare_queued_text_cancel(2, id).unwrap().is_none());
    assert!(matches!(
        store.prepare_queued_text_cancel(0, id),
        Err(Error::Invalid(_))
    ));
    let forged_other_chat = CancelQueuedTextVersion {
        conversation: 2,
        ..approved
    };
    assert_eq!(
        store.cancel_queued_text(intent(forged_other_chat)).unwrap(),
        CancelQueuedTextOutcome::Unavailable
    );
    let mut alias = Store::open(&root.path().join("other-profile")).unwrap();
    alias
        .put_conversation(1, "Independent numeric alias")
        .unwrap();
    assert_eq!(
        alias.enqueue_text(send(1, "alias", "other text")).unwrap(),
        id
    );
    assert_eq!(
        alias.cancel_queued_text(intent(approved)).unwrap(),
        CancelQueuedTextOutcome::Unavailable
    );
    assert_eq!(
        alias.read_queued_text_cancel(approved).unwrap(),
        CancelQueuedTextReadback::Unavailable
    );
    assert_eq!(prepare(&alias, 1, id).text, "other text");

    let InboundReceipt::Applied(received) = store
        .ingest_text(InboundText {
            stream_key: "fixture-stream",
            sequence: 1,
            event_key: "inbound",
            conversation: 1,
            text: "received only",
            reply_to: None,
            created_ms: 8,
        })
        .unwrap()
    else {
        panic!("fixture inbound not applied");
    };
    assert!(
        store
            .prepare_queued_text_cancel(1, received)
            .unwrap()
            .is_none()
    );
    let image = store.enqueue_text(send(2, "test-png", "caption")).unwrap();
    // Isolated SQL metadata fixture, not a real image file or media worker.
    store.conn.execute(
        "INSERT INTO message_images(message_id,digest,kind,byte_size) VALUES(?1,?2,'image/png',12)",
        params![image, "a".repeat(64)],
    ).unwrap();
    assert!(
        store
            .prepare_queued_text_cancel(2, image)
            .unwrap()
            .is_none()
    );

    let lease = store.claim_next(8, 5).unwrap().unwrap();
    assert_eq!(lease.message.id, id);
    assert_eq!(
        store.cancel_queued_text(intent(approved)).unwrap(),
        CancelQueuedTextOutcome::Unavailable
    );
    store.finish(lease.token, Outcome::Uncertain, 9).unwrap();
    store
        .reconcile(id, Reconciled::NonAcceptanceConfirmed, 10)
        .unwrap();
    assert_eq!(
        store.context_around(1, id, 0).unwrap().rows[0].delivery,
        Delivery::Queued
    );
    assert_eq!(
        store.cancel_queued_text(intent(approved)).unwrap(),
        CancelQueuedTextOutcome::Unavailable
    );
    assert_eq!(
        store.read_queued_text_cancel(approved).unwrap(),
        CancelQueuedTextReadback::Unavailable
    );
}

#[test]
fn cancel_and_first_claim_exclude_each_other_on_two_real_writer_connections() {
    let (root, mut store) = fixture();
    let id = store
        .enqueue_text(send(1, "claim-race", "one writer"))
        .unwrap();
    let approved = prepare(&store, 1, id).version;
    let mut claimant = Store::open(&root.path().join("profile")).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let other_barrier = Arc::clone(&barrier);
    let contender = std::thread::spawn(move || {
        other_barrier.wait();
        claimant
            .claim_next(9, 5)
            .unwrap()
            .map(|lease| lease.message.id)
    });
    barrier.wait();
    let canceled = store.cancel_queued_text(intent(approved)).unwrap();
    match (canceled, contender.join().unwrap()) {
        (CancelQueuedTextOutcome::CanceledLocally, None) => assert_eq!(
            store.read_queued_text_cancel(approved).unwrap(),
            CancelQueuedTextReadback::CanceledLocally
        ),
        (CancelQueuedTextOutcome::Unavailable, Some(claimed)) => assert_eq!(claimed, id),
        outcomes => panic!("inconsistent claim/cancel state: {outcomes:?}"),
    }
}

#[test]
fn concurrent_edit_and_cancel_require_a_fresh_decision_if_edit_wins() {
    let (root, mut store) = fixture();
    let id = store
        .enqueue_text(send(1, "edit-race", "original"))
        .unwrap();
    let approved = prepare(&store, 1, id).version;
    let editable = store.editable_queued_text(1, id).unwrap().unwrap();
    let mut editor = Store::open(&root.path().join("profile")).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let other_barrier = Arc::clone(&barrier);
    let contender = std::thread::spawn(move || {
        other_barrier.wait();
        editor
            .edit_queued_text(EditQueuedText {
                expected: editable.version,
                text: "different reviewed text",
                now_ms: 9,
            })
            .unwrap()
    });
    barrier.wait();
    let canceled = store.cancel_queued_text(intent(approved)).unwrap();
    match (canceled, contender.join().unwrap()) {
        (CancelQueuedTextOutcome::CanceledLocally, EditQueuedTextOutcome::Unavailable) => {
            assert_eq!(store.page(1, None, 10).unwrap()[0].body, "original");
        }
        (CancelQueuedTextOutcome::Stale, EditQueuedTextOutcome::Applied(_)) => {
            assert_eq!(prepare(&store, 1, id).text, "different reviewed text");
            assert_eq!(
                store.page(1, None, 10).unwrap()[0].delivery,
                Delivery::Queued
            );
        }
        outcomes => panic!("inconsistent edit/cancel state: {outcomes:?}"),
    }
}

#[test]
fn fault_rolls_back_marker_and_completed_marker_refuses_raw_resurrection() {
    let (_root, mut store) = fixture();
    let id = store.enqueue_text(send(1, "fault", "no loss")).unwrap();
    let approved = prepare(&store, 1, id).version;
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER injected_abort AFTER UPDATE OF canceled_local_ms ON main.outbox
         BEGIN SELECT RAISE(ABORT, 'cancellation test fault'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.cancel_queued_text(intent(approved)),
        Err(Error::Sql(_))
    ));
    assert_eq!(
        store.read_queued_text_cancel(approved).unwrap(),
        CancelQueuedTextReadback::StillEligible
    );
    store
        .conn
        .execute_batch("DROP TRIGGER injected_abort")
        .unwrap();
    assert_eq!(
        store.cancel_queued_text(intent(approved)).unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    for sql in [
        "UPDATE outbox SET canceled_local_ms=NULL WHERE message_id=?1",
        "UPDATE outbox SET canceled_local_ms=100 WHERE message_id=?1",
        "UPDATE outbox SET attempt=1 WHERE message_id=?1",
        "UPDATE outbox SET phase=1, leased_ms=10, deadline_ms=15 WHERE message_id=?1",
    ] {
        assert!(store.conn.execute(sql, [id]).is_err());
    }
    assert_eq!(
        store.read_queued_text_cancel(approved).unwrap(),
        CancelQueuedTextReadback::CanceledLocally
    );
}

#[test]
fn dropped_actor_ack_is_read_back_in_order_and_persists_after_worker_restart() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("actor");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "Synthetic actor")
        .unwrap()
        .wait()
        .unwrap();
    let original = send(1, "actor-cancel", "written once");
    let id = app.stage_text(original).unwrap().wait().unwrap();
    let approved = app
        .prepare_queued_text_cancel(1, id)
        .unwrap()
        .wait()
        .unwrap()
        .unwrap()
        .version;
    assert!(
        app.cancel_queued_text(CancelQueuedText {
            expected: approved,
            now_ms: -1
        })
        .is_err()
    );
    assert_eq!(
        app.read_queued_text_cancel(approved)
            .unwrap()
            .wait()
            .unwrap(),
        CancelQueuedTextReadback::StillEligible
    );
    drop(app.cancel_queued_text(intent(approved)).unwrap());
    assert_eq!(
        app.read_queued_text_cancel(approved)
            .unwrap()
            .wait()
            .unwrap(),
        CancelQueuedTextReadback::CanceledLocally
    );
    app.close().unwrap();

    let reopened = LocalApplication::start(path).unwrap();
    assert_eq!(reopened.stage_text(original).unwrap().wait().unwrap(), id);
    let row = reopened
        .page(1, None, 10)
        .unwrap()
        .wait()
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(row.delivery, Delivery::CanceledLocally);
    assert_eq!(row.body, "written once");
    reopened.close().unwrap();
}

fn assert_corrupt_delivery_not_projected(store: &Store, id: MessageId) {
    assert!(matches!(store.page(1, None, 10), Err(Error::Sql(_))));
    assert!(matches!(store.context_around(1, id, 0), Err(Error::Sql(_))));
    assert!(matches!(
        store.search_messages(SearchText {
            query: "caraway",
            conversation: Some(1),
            before: None,
            limit: 10,
        }),
        Err(Error::Sql(_))
    ));
    assert!(matches!(
        store.search_visible_messages(VisibleSearchText {
            query: "caraway",
            visibility: SearchVisibility::Inbox,
            conversation: Some(1),
            before: None,
            limit: 10,
        }),
        Err(Error::Sql(_))
    ));
}

#[test]
fn corrupt_phase_or_marker_never_looks_canceled_received_or_ordinary_in_message_reads() {
    for (phase, marker, attempt, lease, deadline) in [
        (7_i64, None, 0_i64, None, None),
        (6, None, 0, None, None),
        (0, Some(-1_i64), 0, None, None),
        (0, Some(9), 1, None, None),
        (5, Some(9), 0, None, None),
        (0, Some(9), 0, Some(7_i64), None),
        (0, Some(9), 0, None, Some(12_i64)),
    ] {
        let (_root, mut store) = fixture();
        let id = store.enqueue_text(send(1, "bad-state", "caraway")).unwrap();
        let approved = prepare(&store, 1, id).version;
        // Isolate deliberately invalid data to a fresh synthetic profile.
        store
            .conn
            .pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        store.conn.execute(
            "UPDATE outbox SET phase=?2,canceled_local_ms=?3,attempt=?4,leased_ms=?5,deadline_ms=?6
             WHERE message_id=?1",
            params![id, phase, marker, attempt, lease, deadline],
        ).unwrap();
        store
            .conn
            .pragma_update(None, "ignore_check_constraints", false)
            .unwrap();
        assert_corrupt_delivery_not_projected(&store, id);
        assert!(matches!(
            store.read_queued_text_cancel(approved),
            Ok(CancelQueuedTextReadback::Unavailable) | Err(Error::Sql(_))
        ));
        assert!(matches!(
            store.cancel_queued_text(intent(approved)),
            Ok(CancelQueuedTextOutcome::Unavailable) | Err(Error::Sql(_))
        ));
    }

    // A clean-looking marker cannot override a corrupt dual direction.
    let (_root, mut store) = fixture();
    let InboundReceipt::Applied(inbound) = store
        .ingest_text(InboundText {
            stream_key: "fixture-stream",
            sequence: 1,
            event_key: "fixture-incoming",
            conversation: 1,
            text: "caraway",
            reply_to: None,
            created_ms: 7,
        })
        .unwrap()
    else {
        panic!("fixture inbound not applied");
    };
    assert_eq!(
        store.page(1, None, 10).unwrap()[0].delivery,
        Delivery::Received
    );
    store
        .conn
        .execute_batch("DROP TRIGGER outbox_excludes_inbound_event")
        .unwrap();
    store
        .conn
        .execute(
            "INSERT INTO outbox(message_id,phase,ready_ms,canceled_local_ms) VALUES(?1,0,7,9)",
            [inbound],
        )
        .unwrap();
    assert_corrupt_delivery_not_projected(&store, inbound);
}

#[test]
fn malformed_marker_keeps_same_chat_blocked_without_claiming_or_stalling_other_chats() {
    let (_root, mut store) = fixture();
    let malformed = store.enqueue_text(send(1, "bad-head", "bad head")).unwrap();
    let _blocked = store
        .enqueue_text(send(1, "must-wait", "still waiting"))
        .unwrap();
    let independent = store
        .enqueue_text(send(2, "independent", "independent"))
        .unwrap();
    store
        .conn
        .pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE outbox SET phase=5,canceled_local_ms=9 WHERE message_id=?1",
            [malformed],
        )
        .unwrap();
    store
        .conn
        .pragma_update(None, "ignore_check_constraints", false)
        .unwrap();

    let lease = store.claim_next(9, 5).unwrap().unwrap();
    assert_eq!(lease.message.id, independent);
    store.finish(lease.token, Outcome::Confirmed, 10).unwrap();
    assert!(store.claim_next(10, 5).unwrap().is_none());
}

mod migration;

fn inject_marker_for_corruption_fixture(store: &Store, id: MessageId) {
    store
        .conn
        .pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE outbox SET canceled_local_ms=9 WHERE message_id=?1",
            [id],
        )
        .unwrap();
    store
        .conn
        .pragma_update(None, "ignore_check_constraints", false)
        .unwrap();
}

#[test]
fn malformed_expired_lease_is_never_mutated_and_does_not_stall_another_chat() {
    let (_root, mut store) = fixture();
    let marked = store
        .enqueue_text(send(1, "lease-fault", "must stay held"))
        .unwrap();
    let blocked = store
        .enqueue_text(send(1, "same-chat", "do not release"))
        .unwrap();
    let independent = store
        .enqueue_text(send(2, "independent", "eligible"))
        .unwrap();
    let lease = store.claim_next(8, 5).unwrap().unwrap();
    assert_eq!(lease.message.id, marked);
    inject_marker_for_corruption_fixture(&store, marked);
    assert!(matches!(
        store.finish(lease.token, Outcome::Confirmed, 9),
        Err(Error::StaleLease)
    ));
    assert_eq!(store.expire_leases(13).unwrap(), 0);
    let good = store.claim_next(13, 5).unwrap().unwrap();
    assert_eq!(good.message.id, independent);
    store.finish(good.token, Outcome::Confirmed, 14).unwrap();
    assert!(store.claim_next(14, 5).unwrap().is_none());
    let raw = store.conn.query_row(
        "SELECT phase,attempt,leased_ms,deadline_ms,canceled_local_ms FROM outbox WHERE message_id=?1",
        [marked],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?)),
    ).unwrap();
    assert_eq!(raw, (1, 1, 8, 13, 9));
    assert_eq!(
        store.context_around(1, blocked, 0).unwrap().rows[0].delivery,
        Delivery::Queued
    );
}

#[test]
fn marked_phase_cannot_reconcile_or_enable_fixture_receipt_enrollment() {
    use crate::receipts::{
        FixtureEnrollment, FixtureReceiptError, FixtureReceiptScope, FixtureRecipientId,
    };

    let (_root, mut store) = fixture();
    let uncertain = store
        .enqueue_text(send(1, "corrupt-uncertain", "review separately"))
        .unwrap();
    let confirmed = store
        .enqueue_text(send(2, "clean-confirmed", "valid fixture receipt"))
        .unwrap();
    let fake = store
        .enqueue_text(send(2, "corrupt-confirmed", "not a valid receipt source"))
        .unwrap();
    let first = store.claim_next(8, 5).unwrap().unwrap();
    assert_eq!(first.message.id, uncertain);
    store.finish(first.token, Outcome::Uncertain, 9).unwrap();
    let next = store.claim_next(9, 5).unwrap().unwrap();
    assert_eq!(next.message.id, confirmed);
    store.finish(next.token, Outcome::Confirmed, 10).unwrap();
    let last = store.claim_next(10, 5).unwrap().unwrap();
    assert_eq!(last.message.id, fake);
    store.finish(last.token, Outcome::Confirmed, 11).unwrap();

    let roster = [FixtureRecipientId::new(1).unwrap()];
    let good = FixtureReceiptScope {
        conversation: 2,
        message: confirmed,
    };
    let bad = FixtureReceiptScope {
        conversation: 2,
        message: fake,
    };
    assert_eq!(
        store.enroll_receipt_roster(good, &roster),
        Ok(FixtureEnrollment::Created)
    );
    let existing = store.fixture_receipts(good).unwrap();

    inject_marker_for_corruption_fixture(&store, uncertain);
    inject_marker_for_corruption_fixture(&store, fake);
    assert!(matches!(
        store.reconcile(uncertain, Reconciled::NonAcceptanceConfirmed, 12),
        Err(Error::NotUncertain)
    ));
    assert_eq!(
        store.enroll_receipt_roster(bad, &roster),
        Err(FixtureReceiptError::NotAccepted)
    );
    assert_eq!(store.fixture_receipts(good).unwrap(), existing);
}
