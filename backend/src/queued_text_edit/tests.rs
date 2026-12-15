use super::*;
use crate::{
    Delivery, InboundReceipt, InboundText, Outcome, Reconciled, SearchText, SearchVisibility,
    SendText, VisibleSearchText,
    application::LocalApplication,
    drafts::EnqueueDraft,
    forward_text::{ForwardOutcome, ForwardReceipt, ForwardText},
    inbox_state::Change,
};
use std::sync::{Arc, Barrier};

fn fixture() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("local")).unwrap();
    store.put_conversation(1, "Fixture first").unwrap();
    store.put_conversation(2, "Fixture second").unwrap();
    (root, store)
}

fn send<'a>(key: &'a str, text: &'a str) -> SendText<'a> {
    SendText {
        conversation: 1,
        request_key: key,
        text,
        reply_to: None,
        now_ms: 7,
    }
}

fn current(store: &Store, id: MessageId) -> EditableQueuedText {
    store.editable_queued_text(1, id).unwrap().unwrap()
}

fn edit(store: &mut Store, expected: QueuedTextVersion, text: &str) -> EditQueuedTextOutcome {
    store
        .edit_queued_text(EditQueuedText {
            expected,
            text,
            now_ms: 90,
        })
        .unwrap()
}

fn fts(store: &Store, query: &str, chat: Option<ConversationId>) -> Vec<MessageId> {
    store
        .search_messages(SearchText {
            query,
            conversation: chat,
            before: None,
            limit: 20,
        })
        .unwrap()
        .rows
        .into_iter()
        .map(|row| row.id)
        .collect()
}

#[test]
fn effective_body_is_used_without_rewriting_original_or_draft_replay_after_reopen() {
    let (root, mut store) = fixture();
    let original = send("normal-origin", "lumensource");
    let id = store.enqueue_text(original).unwrap();
    let quote = store
        .enqueue_text(SendText {
            reply_to: Some(id),
            ..send("normal-quote", "reply")
        })
        .unwrap();
    let draft = store
        .save_draft(store.draft(1).unwrap().version, "forgottenword", Some(id))
        .unwrap();
    let draft_request = EnqueueDraft {
        version: draft.version,
        request_key: "draft-origin",
        now_ms: 7,
    };
    let draft_id = store.enqueue_draft(draft_request).unwrap();
    let replacement_draft = store
        .save_draft(store.draft(1).unwrap().version, "new unsent draft", None)
        .unwrap();
    let mark = store.message_star(1, id).unwrap();
    store.set_message_star(mark.version, true).unwrap();
    let star_before = store.message_star(1, id).unwrap();
    let snapshot = current(&store, id);
    assert!(matches!(
        edit(&mut store, snapshot.version, "acousticlamp"),
        EditQueuedTextOutcome::Applied(_)
    ));
    let draft_snapshot = current(&store, draft_id);
    assert!(matches!(
        edit(&mut store, draft_snapshot.version, "chamomile"),
        EditQueuedTextOutcome::Applied(_)
    ));
    drop(store);
    let mut store = Store::open(&root.path().join("local")).unwrap();
    assert_eq!(store.enqueue_text(original).unwrap(), id);
    assert!(matches!(
        store.enqueue_text(SendText {
            text: "acousticlamp",
            ..original
        }),
        Err(Error::Conflict)
    ));
    assert_eq!(store.enqueue_draft(draft_request).unwrap(), draft_id);
    assert_eq!(store.draft(1).unwrap(), replacement_draft);
    assert_eq!(store.message_star(1, id).unwrap(), star_before);
    assert_eq!(
        store
            .conn
            .query_row("SELECT body FROM messages WHERE id=?1", [id], |row| row
                .get::<_, String>(
                0
            ))
            .unwrap(),
        "lumensource"
    );
    assert_eq!(
        store
            .conn
            .query_row("SELECT body FROM messages WHERE id=?1", [draft_id], |row| {
                row.get::<_, String>(0)
            })
            .unwrap(),
        "forgottenword"
    );

    let rows = store.page(1, None, 10).unwrap();
    assert_eq!(
        rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [draft_id, quote, id]
    );
    assert_eq!(rows[0].body, "chamomile");
    assert!(rows[0].edited_locally);
    assert_eq!(rows[0].reply_to, Some(id));
    assert_eq!(rows[1].reply_to, Some(id));
    assert!(!rows[1].edited_locally);
    assert_eq!(rows[2].created_ms, original.now_ms);
    let exact = store.context_around(1, id, 0).unwrap();
    assert_eq!(exact.rows, [rows[2].clone()]);
    assert_eq!(exact.rows[0].body, "acousticlamp");
    assert!(exact.rows[0].edited_locally);
    assert_eq!(fts(&store, "acousticlamp", Some(1)), [id]);
    assert_eq!(fts(&store, "acousticlamp", None), [id]);
    assert!(fts(&store, "acousticlamp", Some(2)).is_empty());
    assert!(fts(&store, "lumensource", None).is_empty());
    assert!(fts(&store, "forgottenword", Some(1)).is_empty());
    let visible = |store: &Store, query, visibility| {
        store
            .search_visible_messages(VisibleSearchText {
                query,
                visibility,
                conversation: Some(1),
                before: None,
                limit: 10,
            })
            .unwrap()
    };
    assert_eq!(
        visible(&store, "acousticlamp", SearchVisibility::Inbox).rows,
        exact.rows
    );
    assert!(
        visible(&store, "lumensource", SearchVisibility::Inbox)
            .rows
            .is_empty()
    );
    let archive = store.conversation_preferences(1).unwrap();
    store
        .update_conversation(1, archive.revision, Change::Archive(true))
        .unwrap();
    assert!(
        visible(&store, "acousticlamp", SearchVisibility::Inbox)
            .rows
            .is_empty()
    );
    assert_eq!(
        visible(&store, "acousticlamp", SearchVisibility::Archived).rows,
        exact.rows
    );
    let archived_preferences = store.conversation_preferences(1).unwrap();
    let archived_draft = current(&store, draft_id);
    assert!(matches!(
        edit(&mut store, archived_draft.version, "lavender"),
        EditQueuedTextOutcome::Applied(_)
    ));
    assert_eq!(
        store.conversation_preferences(1).unwrap(),
        archived_preferences
    );
    assert_eq!(
        visible(&store, "lavender", SearchVisibility::Archived).rows[0].id,
        draft_id
    );
    assert!(
        visible(&store, "lavender", SearchVisibility::Inbox)
            .rows
            .is_empty()
    );
    // An edit never delays the original ready time or moves its FIFO slot.
    let claimed = store.claim_next(original.now_ms, 5).unwrap().unwrap();
    assert_eq!(claimed.message.id, id);
    assert_eq!(claimed.message.body, "acousticlamp");
    assert!(claimed.message.edited_locally);
    assert_eq!(claimed.message.delivery, Delivery::Leased);
    assert!(store.editable_queued_text(1, id).unwrap().is_none());
    store.finish(claimed.token, Outcome::Confirmed, 8).unwrap();
    assert_eq!(store.claim_next(8, 5).unwrap().unwrap().message.id, quote);
}

#[test]
fn no_op_is_inert_but_stale_equal_body_requires_refresh_and_inputs_are_byte_bounded() {
    let (_root, mut store) = fixture();
    let id = store.enqueue_text(send("cap", "valid original")).unwrap();
    let before = current(&store, id);
    assert_eq!(
        edit(&mut store, before.version, &before.text),
        EditQueuedTextOutcome::Unchanged
    );
    assert_eq!(current(&store, id), before);
    let too_long = "é".repeat(8193);
    for invalid in ["", "  \n \u{2003}", "x\0y", &too_long] {
        assert!(matches!(
            store.edit_queued_text(EditQueuedText {
                expected: before.version,
                text: invalid,
                now_ms: 90,
            }),
            Err(Error::Invalid(_))
        ));
    }
    assert_eq!(current(&store, id), before);
    let at_limit = "é".repeat(8192);
    let EditQueuedTextOutcome::Applied(version) = edit(&mut store, before.version, &at_limit)
    else {
        panic!("valid byte limit")
    };
    let after = current(&store, id);
    assert_eq!(after.version, version);
    assert_eq!(after.text, at_limit);
    assert_eq!(
        edit(&mut store, before.version, &at_limit),
        EditQueuedTextOutcome::Stale {
            current: after.clone()
        }
    );
    assert_eq!(
        edit(&mut store, version, &at_limit),
        EditQueuedTextOutcome::Unchanged
    );
    assert!(!format!("{after:?}").contains('é'));
    assert_eq!(current(&store, id), after);
}

#[test]
fn edit_denies_foreign_wrong_chat_inbound_images_and_all_post_first_claim_states() {
    let (root, mut store) = fixture();
    let id = store
        .enqueue_text(send("sealing", "local original"))
        .unwrap();
    assert!(store.editable_queued_text(2, id).unwrap().is_none());
    assert!(
        store
            .editable_queued_text(1, id + 10_000)
            .unwrap()
            .is_none()
    );
    let expected = current(&store, id);
    let mut foreign = Store::open(&root.path().join("foreign")).unwrap();
    foreign.put_conversation(1, "Numeric alias").unwrap();
    assert_eq!(
        foreign
            .enqueue_text(send("alias", "other profile"))
            .unwrap(),
        id
    );
    assert_eq!(
        edit(&mut foreign, expected.version, "must not cross"),
        EditQueuedTextOutcome::Unavailable
    );
    assert_eq!(current(&foreign, id).text, "other profile");

    let InboundReceipt::Applied(inbound) = store
        .ingest_text(InboundText {
            stream_key: "sample",
            sequence: 1,
            event_key: "entry",
            conversation: 1,
            text: "received",
            reply_to: None,
            created_ms: 8,
        })
        .unwrap()
    else {
        panic!("missing receipt fixture")
    };
    assert!(store.editable_queued_text(1, inbound).unwrap().is_none());
    let image = store
        .enqueue_text(SendText {
            conversation: 2,
            ..send("image-test", "caption")
        })
        .unwrap();
    store.conn.execute(
        "INSERT INTO message_images(message_id,digest,kind,byte_size) VALUES(?1,?2,'image/png',12)",
        params![image, "a".repeat(64)],
    ).unwrap();
    assert!(store.editable_queued_text(2, image).unwrap().is_none());
    let first = store.claim_next(9, 5).unwrap().unwrap();
    assert_eq!(first.message.id, id);
    assert_eq!(
        edit(&mut store, expected.version, "too late"),
        EditQueuedTextOutcome::Unavailable
    );
    store
        .finish(first.token, Outcome::NotSentRetryAt(13), 10)
        .unwrap();
    assert!(store.editable_queued_text(1, id).unwrap().is_none());
    let second = store.claim_next(13, 5).unwrap().unwrap();
    store.finish(second.token, Outcome::Uncertain, 14).unwrap();
    assert!(store.editable_queued_text(1, id).unwrap().is_none());
    store
        .reconcile(id, Reconciled::NonAcceptanceConfirmed, 15)
        .unwrap();
    assert_eq!(
        store.context_around(1, id, 0).unwrap().rows[0].delivery,
        Delivery::Queued
    );
    assert_eq!(
        edit(&mut store, expected.version, "still too late"),
        EditQueuedTextOutcome::Unavailable
    );
    assert!(store.editable_queued_text(1, id).unwrap().is_none());
    assert!(fts(&store, "late", None).is_empty());
}

#[test]
fn forwarded_copy_is_sealed_and_old_intent_stays_stored_while_pre_edit_source_token_rejects_aba() {
    let (_root, mut store) = fixture();
    let id = store.enqueue_text(send("original", "juniper")).unwrap();
    let source = store.forward_source(1, id).unwrap();
    let destination = store.forward_destination(2).unwrap();
    let prior = ForwardText {
        source,
        destination,
        request_key: "accepted",
        now_ms: 8,
    };
    let ForwardOutcome::QueuedLocally { message: accepted } =
        store.enqueue_forward_text(prior).unwrap()
    else {
        panic!("must store once")
    };
    assert!(store.editable_queued_text(2, accepted).unwrap().is_none());
    let stale_not_stored = ForwardText {
        request_key: "never",
        ..prior
    };
    let initial = current(&store, id);
    assert!(matches!(
        edit(&mut store, initial.version, "magnolia"),
        EditQueuedTextOutcome::Applied(_)
    ));
    assert_eq!(
        store.forward_receipt(prior).unwrap(),
        ForwardReceipt::Stored { message: accepted }
    );
    assert_eq!(
        store.enqueue_forward_text(prior).unwrap(),
        ForwardOutcome::AlreadyStored { message: accepted }
    );
    assert_eq!(
        store.forward_receipt(stale_not_stored).unwrap(),
        ForwardReceipt::Missing
    );
    assert!(matches!(
        store.enqueue_forward_text(stale_not_stored),
        Err(Error::Conflict)
    ));
    let edited_source = store.forward_source(1, id).unwrap();
    let ForwardOutcome::QueuedLocally {
        message: edited_copy,
    } = store
        .enqueue_forward_text(ForwardText {
            source: edited_source,
            request_key: "edited",
            ..prior
        })
        .unwrap()
    else {
        panic!("must forward current body")
    };
    assert_eq!(
        store.context_around(2, edited_copy, 0).unwrap().rows[0].body,
        "magnolia"
    );
    let middle = current(&store, id);
    edit(&mut store, middle.version, "juniper");
    assert_ne!(store.forward_source(1, id).unwrap(), source);
    assert!(matches!(
        store.enqueue_forward_text(stale_not_stored),
        Err(Error::Conflict)
    ));
    let accepted_row = &store.context_around(2, accepted, 0).unwrap().rows[0];
    assert_eq!(accepted_row.body, "juniper");
    assert!(!accepted_row.edited_locally);
    assert!(store.context_around(1, id, 0).unwrap().rows[0].edited_locally);
    assert_eq!(
        store.forward_receipt(prior).unwrap(),
        ForwardReceipt::Stored { message: accepted }
    );
    assert_eq!(store.page(2, None, 10).unwrap().len(), 2);
}

#[test]
fn overlay_fault_after_fts_replacement_restores_old_postings_and_revision() {
    let (_root, mut store) = fixture();
    let id = store
        .enqueue_text(send("ftsrollback", "initialbonsai"))
        .unwrap();
    let original = current(&store, id);
    for (fault_verb, before, candidate) in [
        ("INSERT", "initialbonsai", "unwrittena"),
        ("UPDATE", "savedcedar", "unwrittenb"),
    ] {
        let snapshot = current(&store, id);
        store
            .conn
            .execute_batch(&format!(
                "CREATE TEMP TRIGGER edit_fault BEFORE {fault_verb} ON main.message_text_edits
             BEGIN SELECT RAISE(ABORT, 'fixture fault after FTS'); END;"
            ))
            .unwrap();
        assert!(matches!(
            store.edit_queued_text(EditQueuedText {
                expected: snapshot.version,
                text: candidate,
                now_ms: 90,
            }),
            Err(Error::Sql(_))
        ));
        assert_eq!(current(&store, id), snapshot);
        assert_eq!(fts(&store, before, Some(1)), [id]);
        assert!(fts(&store, candidate, None).is_empty());
        store
            .conn
            .execute_batch("DROP TRIGGER edit_fault;")
            .unwrap();
        if fault_verb == "INSERT" {
            edit(&mut store, original.version, "savedcedar");
            assert!(fts(&store, "initialbonsai", None).is_empty());
            assert_eq!(fts(&store, "savedcedar", Some(1)), [id]);
        }
    }
}

#[test]
fn competing_edits_and_first_claim_have_one_transactional_winner() {
    let (root, mut store) = fixture();
    let id = store.enqueue_text(send("cas", "initial")).unwrap();
    let snapshot = current(&store, id);
    let path = root.path().join("local");
    let right = Store::open(&path).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let other_barrier = Arc::clone(&barrier);
    let other_version = snapshot.version;
    let claimant = std::thread::spawn(move || {
        let mut right = right;
        other_barrier.wait();
        edit(&mut right, other_version, "concurrent right")
    });
    barrier.wait();
    let left = edit(&mut store, snapshot.version, "concurrent left");
    let right = claimant.join().unwrap();
    match (left, right) {
        (EditQueuedTextOutcome::Applied(v), EditQueuedTextOutcome::Stale { current }) => {
            assert_eq!(current.version, v);
            assert_eq!(current.text, "concurrent left");
        }
        (EditQueuedTextOutcome::Stale { current }, EditQueuedTextOutcome::Applied(v)) => {
            assert_eq!(current.version, v);
            assert_eq!(current.text, "concurrent right");
        }
        other => panic!("unexpected CAS outcomes: {other:?}"),
    }
    for cycle in 0..8 {
        let row = if cycle == 0 {
            id
        } else {
            store
                .enqueue_text(send(&format!("claim-race-{cycle}"), "first queued body"))
                .unwrap()
        };
        let expected = current(&store, row);
        let mut contender = Store::open(&path).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let before_claim = Arc::clone(&barrier);
        let expected_version = expected.version;
        let thread = std::thread::spawn(move || {
            before_claim.wait();
            edit(&mut contender, expected_version, "claim-race-winner")
        });
        barrier.wait();
        let now = 7 + cycle * 2;
        let claim = store.claim_next(now, 5).unwrap().unwrap();
        assert_eq!(claim.message.id, row);
        match thread.join().unwrap() {
            EditQueuedTextOutcome::Applied(_) => {
                assert_eq!(claim.message.body, "claim-race-winner")
            }
            EditQueuedTextOutcome::Unavailable => assert_eq!(claim.message.body, expected.text),
            outcome => panic!("unexpected claim race outcome: {outcome:?}"),
        }
        assert!(store.editable_queued_text(1, row).unwrap().is_none());
        store
            .finish(claim.token, Outcome::Confirmed, now + 1)
            .unwrap();
    }
}

#[test]
fn ordered_worker_read_sees_accepted_edit_without_treating_result_loss_as_permission_to_replay() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("actor");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "Fixture actor")
        .unwrap()
        .wait()
        .unwrap();
    let id = app
        .stage_text(send("actor-initial", "papertrail"))
        .unwrap()
        .wait()
        .unwrap();
    let before = app
        .editable_queued_text(1, id)
        .unwrap()
        .wait()
        .unwrap()
        .unwrap();
    let rejected_budget = "é".repeat(8193);
    assert!(
        app.edit_queued_text(EditQueuedText {
            expected: before.version,
            text: &rejected_budget,
            now_ms: 8
        })
        .is_err()
    );
    let accepted = app
        .edit_queued_text(EditQueuedText {
            expected: before.version,
            text: "foreword",
            now_ms: 8,
        })
        .unwrap();
    drop(accepted);
    let now = app
        .editable_queued_text(1, id)
        .unwrap()
        .wait()
        .unwrap()
        .unwrap();
    assert_ne!(now.version, before.version);
    assert_eq!(now.text, "foreword");
    app.close().unwrap();
    let store = Store::open(&path).unwrap();
    assert_eq!(current(&store, id), now);
    assert_eq!(fts(&store, "foreword", Some(1)), [id]);
    assert!(fts(&store, "papertrail", None).is_empty());
}

mod migration;
