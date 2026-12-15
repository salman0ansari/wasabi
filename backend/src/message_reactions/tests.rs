use std::sync::{Arc, Barrier};

use super::*;
use crate::{
    Delivery, InboundReceipt, InboundText, Outcome, SearchText, SendText,
    application::LocalApplication,
    queued_text_cancel::{CancelQueuedText, CancelQueuedTextOutcome},
    queued_text_edit::{EditQueuedText, EditQueuedTextOutcome},
    receipts::{FixtureEnrollment, FixtureReceiptScope, FixtureRecipientId},
};

const LIKE: Option<LocalReaction> = Some(LocalReaction::Like);

fn fixture() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("fixture")).unwrap();
    store.put_conversation(1, "Synthetic first").unwrap();
    store.put_conversation(2, "Synthetic second").unwrap();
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

fn applied(outcome: ReactionOutcome) -> ReactionState {
    let ReactionOutcome::Applied(state) = outcome else {
        panic!("expected a changed local annotation");
    };
    state
}

fn inbound(store: &mut Store, key: &str) -> MessageId {
    let InboundReceipt::Applied(id) = store
        .ingest_text(InboundText {
            stream_key: key,
            event_key: key,
            sequence: 1,
            conversation: 1,
            text: "fixture incoming",
            reply_to: None,
            created_ms: 7,
        })
        .unwrap()
    else {
        panic!("expected inbound fixture");
    };
    id
}

#[test]
fn explicit_set_clear_retains_tombstone_and_stale_is_not_a_toggle_even_after_reopen() {
    let (root, mut store) = fixture();
    let id = inbound(&mut store, "first-inbound");
    let initial = store.local_message_reaction(1, id).unwrap();
    assert_eq!(initial.reaction, None);
    assert_eq!(initial.version.revision, 0);
    assert_eq!(
        store
            .set_local_message_reaction(initial.version, None)
            .unwrap(),
        ReactionOutcome::Unchanged(initial)
    );
    let liked = applied(
        store
            .set_local_message_reaction(initial.version, LIKE)
            .unwrap(),
    );
    assert_eq!(liked.reaction, LIKE);
    assert_eq!(liked.version.revision, 1);
    assert_eq!(liked.reaction.unwrap().glyph(), "👍");
    assert_eq!(
        store
            .set_local_message_reaction(liked.version, LIKE)
            .unwrap(),
        ReactionOutcome::Unchanged(liked)
    );
    let clear = applied(
        store
            .set_local_message_reaction(liked.version, None)
            .unwrap(),
    );
    assert_eq!(clear.reaction, None);
    assert_eq!(clear.version.revision, 2);
    drop(store);

    let mut store = Store::open(&root.path().join("fixture")).unwrap();
    assert_eq!(store.local_message_reaction(1, id).unwrap(), clear);
    assert_eq!(
        store
            .set_local_message_reaction(initial.version, None)
            .unwrap(),
        ReactionOutcome::Stale(clear)
    );
    let liked_again = applied(
        store
            .set_local_message_reaction(clear.version, LIKE)
            .unwrap(),
    );
    assert_eq!(liked_again.version.revision, 3);
    assert_eq!(
        store
            .set_local_message_reaction(liked.version, LIKE)
            .unwrap(),
        ReactionOutcome::Stale(liked_again)
    );
    let ledger = store
        .conn
        .query_row(
            "SELECT count(*),max(revision) FROM message_local_reactions WHERE message_id=?1",
            [id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .unwrap();
    assert_eq!(ledger, (1, 3));
    assert_eq!(
        store.context_around(1, id, 0).unwrap().rows[0].delivery,
        Delivery::Received
    );
}

#[test]
fn exact_cancelled_row_can_be_annotated_without_mutating_edit_fts_star_or_queue() {
    let (_root, mut store) = fixture();
    let original = send("retained", "initialpine");
    let id = store.enqueue_text(original).unwrap();
    let next = store.enqueue_text(send("next", "later")).unwrap();
    let editable = store.editable_queued_text(1, id).unwrap().unwrap();
    assert!(matches!(
        store
            .edit_queued_text(EditQueuedText {
                expected: editable.version,
                text: "revisedpine",
                now_ms: 8,
            })
            .unwrap(),
        EditQueuedTextOutcome::Applied(_)
    ));
    let token = store.message_star(1, id).unwrap().version;
    store.set_message_star(token, true).unwrap();
    let star = store.message_star(1, id).unwrap();
    let draft = store
        .save_draft(
            store.draft(1).unwrap().version,
            "keep unrelated draft",
            Some(id),
        )
        .unwrap();
    let prepared = store.prepare_queued_text_cancel(1, id).unwrap().unwrap();
    assert_eq!(
        store
            .cancel_queued_text(CancelQueuedText {
                expected: prepared.version,
                now_ms: 9
            })
            .unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    let current = store.local_message_reaction(1, id).unwrap();
    let liked = applied(
        store
            .set_local_message_reaction(current.version, LIKE)
            .unwrap(),
    );
    assert_eq!(store.local_message_reaction(1, id).unwrap(), liked);

    let history = store.context_around(1, id, 0).unwrap();
    assert_eq!(history.rows[0].delivery, Delivery::CanceledLocally);
    assert!(history.rows[0].edited_locally);
    assert_eq!(history.rows[0].body, "revisedpine");
    assert_eq!(store.message_star(1, id).unwrap(), star);
    assert_eq!(store.draft(1).unwrap(), draft);
    let found = store
        .search_messages(SearchText {
            query: "revisedpine",
            conversation: Some(1),
            before: None,
            limit: 5,
        })
        .unwrap();
    assert_eq!(
        found.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [id]
    );
    assert_eq!(store.enqueue_text(original).unwrap(), id);
    assert_eq!(store.claim_next(10, 5).unwrap().unwrap().message.id, next);
}

#[test]
fn receipt_and_message_lifetime_are_separate_from_annotation() {
    let (_root, mut store) = fixture();
    let eligible = store.enqueue_text(send("confirmed", "fixture")).unwrap();
    let claim = store.claim_next(7, 5).unwrap().unwrap();
    store.finish(claim.token, Outcome::Confirmed, 8).unwrap();
    let scope = FixtureReceiptScope {
        conversation: 1,
        message: eligible,
    };
    let roster = [FixtureRecipientId::new(1).unwrap()];
    assert_eq!(
        store.enroll_receipt_roster(scope, &roster),
        Ok(FixtureEnrollment::Created)
    );
    let receipt = store.fixture_receipts(scope).unwrap();
    let current = store.local_message_reaction(1, eligible).unwrap();
    applied(
        store
            .set_local_message_reaction(current.version, LIKE)
            .unwrap(),
    );
    assert_eq!(store.fixture_receipts(scope).unwrap(), receipt);

    let removed = store
        .enqueue_text(send("cascade", "separate synthetic row"))
        .unwrap();
    let second = store.local_message_reaction(1, removed).unwrap();
    let active = applied(
        store
            .set_local_message_reaction(second.version, LIKE)
            .unwrap(),
    );
    let clear = applied(
        store
            .set_local_message_reaction(active.version, None)
            .unwrap(),
    );
    // Isolated SQL fixture for the existing parent-row deletion boundary;
    // the proposed feature does not implement deleting a message.
    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [removed])
        .unwrap();
    store
        .conn
        .execute("DELETE FROM messages WHERE id=?1", [removed])
        .unwrap();
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT count(*) FROM message_local_reactions WHERE message_id=?1",
                [removed],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert!(matches!(
        store.local_message_reaction(1, removed),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        store.set_local_message_reaction(clear.version, LIKE),
        Err(Error::MissingReference)
    ));
}

#[test]
fn wrong_chat_missing_detached_and_same_numeric_other_profile_are_not_authority() {
    let (root, mut store) = fixture();
    let id = store.enqueue_text(send("scope", "first profile")).unwrap();
    let expected = store.local_message_reaction(1, id).unwrap();
    assert!(matches!(
        store.local_message_reaction(2, id),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        store.local_message_reaction(1, 90_000),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        store.local_message_reaction(0, id),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        store.set_local_message_reaction(
            ReactionRevision {
                conversation: 2,
                ..expected.version
            },
            LIKE
        ),
        Err(Error::MissingReference)
    ));

    let mut other = Store::open(&root.path().join("other")).unwrap();
    other.put_conversation(1, "Independent numeric ID").unwrap();
    assert_eq!(
        other.enqueue_text(send("alias", "other profile")).unwrap(),
        id
    );
    assert!(matches!(
        other.set_local_message_reaction(expected.version, LIKE),
        Err(Error::Invalid(_))
    ));
    assert_eq!(other.local_message_reaction(1, id).unwrap().reaction, None);

    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [id])
        .unwrap();
    assert!(matches!(
        store.local_message_reaction(1, id),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        store.set_local_message_reaction(expected.version, LIKE),
        Err(Error::MissingReference)
    ));
}

#[test]
fn malformed_delivery_dual_direction_and_invalid_metadata_do_not_become_default_state() {
    for (phase, marker, attempt) in [(7_i64, None, 0_i64), (0, Some(-1_i64), 0), (0, Some(8), 1)] {
        let (_root, mut store) = fixture();
        let id = store
            .enqueue_text(send("bad-direction", "fixture"))
            .unwrap();
        let token = store.local_message_reaction(1, id).unwrap().version;
        store
            .conn
            .pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE outbox SET phase=?2,canceled_local_ms=?3,attempt=?4 WHERE message_id=?1",
                params![id, phase, marker, attempt],
            )
            .unwrap();
        store
            .conn
            .pragma_update(None, "ignore_check_constraints", false)
            .unwrap();
        assert!(matches!(
            store.local_message_reaction(1, id),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            store.set_local_message_reaction(token, LIKE),
            Err(Error::Invalid(_))
        ));
    }
    for (chat, revision, glyph) in [(2_i64, 1_i64, 1_i64), (1, 0, 1), (1, 1, 6)] {
        let (_root, mut store) = fixture();
        let id = store.enqueue_text(send("bad-metadata", "fixture")).unwrap();
        let ticket = store.local_message_reaction(1, id).unwrap().version;
        store
            .conn
            .pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        store
            .conn
            .pragma_update(None, "foreign_keys", false)
            .unwrap();
        store.conn.execute(
            "INSERT INTO message_local_reactions(message_id,conversation_id,revision,glyph) VALUES(?1,?2,?3,?4)",
            params![id, chat, revision, glyph],
        ).unwrap();
        store
            .conn
            .pragma_update(None, "foreign_keys", true)
            .unwrap();
        store
            .conn
            .pragma_update(None, "ignore_check_constraints", false)
            .unwrap();
        assert!(matches!(
            store.local_message_reaction(1, id),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            store.set_local_message_reaction(ticket, LIKE),
            Err(Error::Invalid(_))
        ));
    }
    let (_root, mut store) = fixture();
    let id = inbound(&mut store, "dual-fixture");
    let expected = store.local_message_reaction(1, id).unwrap().version;
    store
        .conn
        .execute_batch("DROP TRIGGER outbox_excludes_inbound_event")
        .unwrap();
    store
        .conn
        .execute(
            "INSERT INTO outbox(message_id,phase,ready_ms) VALUES(?1,0,7)",
            [id],
        )
        .unwrap();
    assert!(matches!(
        store.local_message_reaction(1, id),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        store.set_local_message_reaction(expected, LIKE),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn competing_explicit_clears_have_one_winner_even_with_the_same_desired_value() {
    let (root, mut store) = fixture();
    let id = store.enqueue_text(send("writers", "fixture")).unwrap();
    let empty = store.local_message_reaction(1, id).unwrap();
    let set = applied(
        store
            .set_local_message_reaction(empty.version, LIKE)
            .unwrap(),
    );
    let expected = set.version;
    let mut other = Store::open(&root.path().join("fixture")).unwrap();
    let gate = Arc::new(Barrier::new(2));
    let ready = Arc::clone(&gate);
    let writer = std::thread::spawn(move || {
        ready.wait();
        other.set_local_message_reaction(expected, None).unwrap()
    });
    gate.wait();
    match (
        store.set_local_message_reaction(expected, None).unwrap(),
        writer.join().unwrap(),
    ) {
        (ReactionOutcome::Applied(a), ReactionOutcome::Stale(b))
        | (ReactionOutcome::Stale(b), ReactionOutcome::Applied(a)) => {
            assert_eq!(a, b);
            assert_eq!(a.version.revision, 2);
            assert_eq!(a.reaction, None);
        }
        other => panic!("unexpected concurrent result: {other:?}"),
    }
}

#[test]
fn actor_readback_after_dropped_reply_observes_one_revision_without_replaying() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("actor");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "Fixture actor")
        .unwrap()
        .wait()
        .unwrap();
    let id = app
        .stage_text(send("actor-held", "fixture"))
        .unwrap()
        .wait()
        .unwrap();
    let before = app.local_message_reaction(1, id).unwrap().wait().unwrap();
    drop(
        app.set_local_message_reaction(before.version, LIKE)
            .unwrap(),
    );
    let observed = app.local_message_reaction(1, id).unwrap().wait().unwrap();
    assert_eq!(observed.reaction, LIKE);
    assert_eq!(observed.version.revision, 1);
    app.close().unwrap();
    let app = LocalApplication::start(path).unwrap();
    assert_eq!(
        app.local_message_reaction(1, id).unwrap().wait().unwrap(),
        observed
    );
    app.close().unwrap();
}

#[test]
fn all_five_existing_glyphs_replace_the_one_selection_without_toggling() {
    let (_root, mut store) = fixture();
    let id = store
        .enqueue_text(send("finite-set", "fixed menu fixture"))
        .unwrap();
    let mut previous = store.local_message_reaction(1, id).unwrap();
    let choices = [
        (LocalReaction::Love, "❤️"),
        (LocalReaction::Like, "👍"),
        (LocalReaction::Laugh, "😂"),
        (LocalReaction::Thanks, "🙏"),
        (LocalReaction::Fire, "🔥"),
    ];
    for (reaction, glyph) in choices {
        assert_eq!(reaction.glyph(), glyph);
        let chosen = applied(
            store
                .set_local_message_reaction(previous.version, Some(reaction))
                .unwrap(),
        );
        assert_eq!(chosen.reaction, Some(reaction));
        assert_eq!(chosen.version.revision, previous.version.revision + 1);
        assert_eq!(store.local_message_reaction(1, id).unwrap(), chosen);
        assert_eq!(
            store
                .set_local_message_reaction(chosen.version, Some(reaction))
                .unwrap(),
            ReactionOutcome::Unchanged(chosen)
        );
        previous = chosen;
    }
    assert_eq!(
        store
            .conn
            .query_row(
                "SELECT count(*) FROM message_local_reactions WHERE message_id=?1",
                [id],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

mod migration;
