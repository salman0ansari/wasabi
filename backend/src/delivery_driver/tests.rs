use super::*;
use crate::{ConversationId, SendText};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
};

const BODY: &str = "synthetic private test message";
const TIME: i64 = 10;

fn initialized(dir: &tempfile::TempDir) -> (PathBuf, Store) {
    let path = dir.path().join("delivery");
    let mut store = Store::open(&path).unwrap();
    store.put_conversation(1, "Fixture").unwrap();
    store.put_conversation(2, "Independent").unwrap();
    (path, store)
}

fn enqueue(store: &mut Store, chat: ConversationId, key: &str) -> MessageId {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text: BODY,
            reply_to: None,
            now_ms: TIME,
        })
        .unwrap()
}

fn status(store: &Store, chat: ConversationId, id: MessageId) -> Delivery {
    store
        .page(chat, None, 20)
        .unwrap()
        .into_iter()
        .find(|row| row.id == id)
        .unwrap()
        .delivery
}

fn settled(message: MessageId, delivery: Delivery) -> Tick {
    Tick::Settled { message, delivery }
}

#[test]
fn idle_or_invalid_claim_does_not_consume_the_fixture_ack() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut store) = initialized(&dir);
    let mut sink = FixtureSink::new(&[FixtureStep::Accept]);
    assert_eq!(tick(&mut store, &mut sink, TIME), Ok(Tick::Idle));
    assert_eq!(tick(&mut store, &mut sink, -1), Err(TickError::ClaimFailed));
    assert_eq!(sink.remaining(), 1);

    let id = enqueue(&mut store, 1, "first");
    assert_eq!(status(&store, 1, id), Delivery::Queued);
    assert_eq!(tick(&mut store, &mut sink, TIME - 1), Ok(Tick::Idle));
    assert_eq!(sink.remaining(), 1);
    assert_eq!(
        tick(&mut store, &mut sink, TIME),
        Ok(settled(id, Delivery::Confirmed))
    );
    assert_eq!(sink.remaining(), 0);
    assert_eq!(status(&store, 1, id), Delivery::Confirmed);
}

#[test]
fn explicit_rejection_is_terminal_and_later_row_can_advance() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut store) = initialized(&dir);
    let id = enqueue(&mut store, 1, "first");
    let later = enqueue(&mut store, 1, "second");
    let mut sink = FixtureSink::new(&[FixtureStep::Reject, FixtureStep::Accept]);
    assert_eq!(
        tick(&mut store, &mut sink, TIME),
        Ok(settled(id, Delivery::Rejected))
    );
    assert_eq!(status(&store, 1, later), Delivery::Queued);
    assert_eq!(
        tick(&mut store, &mut sink, TIME),
        Ok(settled(later, Delivery::Confirmed))
    );
    assert_eq!(status(&store, 1, id), Delivery::Rejected);
    assert_eq!(tick(&mut store, &mut sink, TIME), Ok(Tick::Idle));
}

#[test]
fn due_time_and_persisted_retry_budget_survive_reopen_and_preserve_fifo() {
    let dir = tempfile::tempdir().unwrap();
    let (path, mut store) = initialized(&dir);
    let first = enqueue(&mut store, 1, "first");
    let later = enqueue(&mut store, 1, "later");
    let other = enqueue(&mut store, 2, "other");
    let mut sink = FixtureSink::new(&[FixtureStep::NoEffect, FixtureStep::Accept]);
    assert_eq!(
        tick(&mut store, &mut sink, TIME),
        Ok(settled(first, Delivery::RetryScheduled))
    );
    assert_eq!(
        tick(&mut store, &mut sink, TIME),
        Ok(settled(other, Delivery::Confirmed))
    );
    assert_eq!(status(&store, 1, later), Delivery::Queued);
    drop(store);

    let mut store = Store::open(&path).unwrap();
    let mut sink = FixtureSink::new(&[
        FixtureStep::NoEffect,
        FixtureStep::NoEffect,
        FixtureStep::Accept,
    ]);
    assert_eq!(tick(&mut store, &mut sink, TIME + 999), Ok(Tick::Idle));
    assert_eq!(sink.remaining(), 3);
    assert_eq!(
        tick(&mut store, &mut sink, TIME + 1_000),
        Ok(settled(first, Delivery::RetryScheduled))
    );
    assert_eq!(tick(&mut store, &mut sink, TIME + 2_999), Ok(Tick::Idle));
    assert_eq!(
        tick(&mut store, &mut sink, TIME + 3_000),
        Ok(settled(first, Delivery::Rejected))
    );
    assert_eq!(
        tick(&mut store, &mut sink, TIME + 3_000),
        Ok(settled(later, Delivery::Confirmed))
    );
}

#[test]
fn old_attempt_receipt_for_the_same_message_must_not_schedule_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut store) = initialized(&dir);
    let id = enqueue(&mut store, 1, "first");
    let subsequent = enqueue(&mut store, 1, "blocked");
    let mut sink = FixtureSink::new(&[
        FixtureStep::NoEffect,
        FixtureStep::ReplayPrevious,
        FixtureStep::Accept,
    ]);
    assert_eq!(
        tick(&mut store, &mut sink, TIME),
        Ok(settled(id, Delivery::RetryScheduled))
    );
    assert_eq!(
        tick(&mut store, &mut sink, TIME + 1_000),
        Ok(settled(id, Delivery::Uncertain))
    );
    assert_eq!(tick(&mut store, &mut sink, TIME + LEASE_MS), Ok(Tick::Idle));
    assert_eq!(sink.remaining(), 1);
    assert_eq!(status(&store, 1, subsequent), Delivery::Queued);
}

#[test]
fn a_missing_effect_neither_confirms_nor_requeues() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut store) = initialized(&dir);
    let first = enqueue(&mut store, 1, "first");
    let second = enqueue(&mut store, 2, "second");
    let mut sink = FixtureSink::new(&[FixtureStep::Unknown]);
    assert_eq!(
        tick(&mut store, &mut sink, TIME),
        Ok(settled(first, Delivery::Uncertain))
    );
    assert_eq!(
        tick(&mut store, &mut sink, TIME),
        Ok(settled(second, Delivery::Uncertain))
    );
    assert_eq!(tick(&mut store, &mut sink, TIME + LEASE_MS), Ok(Tick::Idle));
}

#[test]
fn interrupt_after_lease_is_uncertain_even_after_reopen() {
    struct Interrupted;
    impl FixtureAdapter for Interrupted {
        fn apply(&mut self, _: LeaseToken) -> Option<Receipt> {
            panic!("fixture interruption after claim");
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (path, mut store) = initialized(&dir);
    let id = enqueue(&mut store, 1, "first");
    assert!(
        catch_unwind(AssertUnwindSafe(|| tick_with(
            &mut store,
            &mut Interrupted,
            TIME
        )))
        .is_err()
    );
    assert_eq!(status(&store, 1, id), Delivery::Leased);
    drop(store);

    let mut store = Store::open(&path).unwrap();
    let mut sink = FixtureSink::new(&[FixtureStep::Accept]);
    assert_eq!(
        tick(&mut store, &mut sink, TIME + LEASE_MS - 1),
        Ok(Tick::Idle)
    );
    assert_eq!(status(&store, 1, id), Delivery::Leased);
    assert_eq!(tick(&mut store, &mut sink, TIME + LEASE_MS), Ok(Tick::Idle));
    assert_eq!(status(&store, 1, id), Delivery::Uncertain);
    assert_eq!(sink.remaining(), 1);
}

#[test]
fn matching_receipt_cannot_settle_an_externally_expired_lease() {
    struct ExpireBeforeAck(Store);
    impl FixtureAdapter for ExpireBeforeAck {
        fn apply(&mut self, token: LeaseToken) -> Option<Receipt> {
            assert_eq!(self.0.expire_leases(TIME + LEASE_MS).unwrap(), 1);
            Some(Receipt {
                token,
                effect: Effect::Accepted,
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (path, mut store) = initialized(&dir);
    let id = enqueue(&mut store, 1, "first");
    let mut sink = ExpireBeforeAck(Store::open(&path).unwrap());
    assert_eq!(
        tick_with(&mut store, &mut sink, TIME),
        Err(TickError::LeaseLost { message: id })
    );
    assert_eq!(status(&store, 1, id), Delivery::Uncertain);
    assert_eq!(
        tick(
            &mut store,
            &mut FixtureSink::new(&[FixtureStep::Accept]),
            TIME + LEASE_MS
        ),
        Ok(Tick::Idle)
    );
}

#[test]
fn finish_error_stays_redacted_and_does_not_replay_a_possibly_applied_effect() {
    let dir = tempfile::tempdir().unwrap();
    let (path, mut store) = initialized(&dir);
    let id = enqueue(&mut store, 1, "first");
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_fixture_confirmation BEFORE UPDATE OF phase ON outbox
         WHEN new.phase=4 BEGIN SELECT RAISE(ABORT, 'fixture error detail'); END;",
        )
        .unwrap();
    let mut sink = FixtureSink::new(&[FixtureStep::Accept, FixtureStep::Accept]);
    let error = tick(&mut store, &mut sink, TIME).unwrap_err();
    assert_eq!(error, TickError::FinishFailed { message: id });
    let diagnostic = format!("{error:?}: {error}");
    assert!(!diagnostic.contains("fixture error detail"));
    assert!(!diagnostic.contains(BODY));
    assert_eq!(status(&store, 1, id), Delivery::Leased);
    drop(store);

    let mut store = Store::open(&path).unwrap();
    assert_eq!(tick(&mut store, &mut sink, TIME + LEASE_MS), Ok(Tick::Idle));
    assert_eq!(status(&store, 1, id), Delivery::Uncertain);
    assert_eq!(sink.remaining(), 1);
}

#[test]
fn accepted_receipt_from_another_profile_cannot_confirm_a_matching_row_id() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let (_, mut first) = initialized(&a);
    let (_, mut second) = initialized(&b);
    let a_id = enqueue(&mut first, 1, "first-profile");
    let b_id = enqueue(&mut second, 1, "second-profile");
    assert_eq!(a_id, b_id);
    let mut sink = FixtureSink::new(&[FixtureStep::Accept, FixtureStep::ReplayPrevious]);
    assert_eq!(
        tick(&mut first, &mut sink, TIME),
        Ok(settled(a_id, Delivery::Confirmed))
    );
    assert_eq!(
        tick(&mut second, &mut sink, TIME),
        Ok(settled(b_id, Delivery::Uncertain))
    );
    assert_eq!(status(&second, 1, b_id), Delivery::Uncertain);
}

#[test]
fn only_explicit_nonacceptance_reconciliation_unblocks_uncertain_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut store) = initialized(&dir);
    let id = enqueue(&mut store, 1, "first");
    let mut sink = FixtureSink::new(&[FixtureStep::Unknown, FixtureStep::Accept]);
    assert_eq!(
        tick(&mut store, &mut sink, TIME),
        Ok(settled(id, Delivery::Uncertain))
    );
    assert_eq!(tick(&mut store, &mut sink, TIME + 1), Ok(Tick::Idle));
    store
        .reconcile(id, crate::Reconciled::NonAcceptanceConfirmed, TIME + 1)
        .unwrap();
    assert_eq!(
        tick(&mut store, &mut sink, TIME + 1),
        Ok(settled(id, Delivery::Confirmed))
    );
}
