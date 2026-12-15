use super::*;
use crate::{
    APPLICATION_ID, INBOUND, INITIAL, InboundReceipt, InboundText, Outcome, Reconciled, SendText,
    private_profile,
};

const NOW: i64 = 5;

fn recipient(value: u32) -> FixtureRecipientId {
    FixtureRecipientId::new(value).unwrap()
}

fn initialized(directory: &tempfile::TempDir) -> Store {
    let mut store = Store::open(&directory.path().join("profile")).unwrap();
    store.put_conversation(1, "Local fixture").unwrap();
    store.put_conversation(2, "Another fixture").unwrap();
    store
}

fn enqueue(store: &mut Store, key: &str) -> FixtureReceiptScope {
    let message = store
        .enqueue_text(SendText {
            conversation: 1,
            request_key: key,
            text: "Synthetic private fixture",
            reply_to: None,
            now_ms: NOW,
        })
        .unwrap();
    FixtureReceiptScope {
        conversation: 1,
        message,
    }
}

fn settle(store: &mut Store, message: MessageId, now_ms: i64, outcome: Outcome) {
    let claim = store.claim_next(now_ms, 30).unwrap().unwrap();
    assert_eq!(claim.message.id, message);
    store.finish(claim.token, outcome, now_ms).unwrap();
}

#[test]
fn only_scoped_confirmed_outgoing_rows_allow_a_roster() {
    use FixtureReceiptError as E;
    let dir = tempfile::tempdir().unwrap();
    let mut store = initialized(&dir);
    let target = enqueue(&mut store, "outgoing");
    let who = recipient(1);
    let before = store.conn.total_changes();
    assert_eq!(store.fixture_receipts(target), Err(E::NotAccepted));
    assert_eq!(
        store.enroll_receipt_roster(target, &[who]),
        Err(E::NotAccepted)
    );
    assert_eq!(
        store.record_fixture_receipt(target, who, FixtureObservation::Read),
        Err(E::NotAccepted)
    );
    assert_eq!(store.conn.total_changes(), before);
    assert_eq!(
        store.fixture_receipts(FixtureReceiptScope {
            conversation: 2,
            ..target
        }),
        Err(E::MissingMessage)
    );
    assert_eq!(
        store.fixture_receipts(FixtureReceiptScope {
            message: 0,
            ..target
        }),
        Err(E::InvalidScope)
    );

    let claim = store.claim_next(NOW, 30).unwrap().unwrap();
    assert_eq!(
        store.enroll_receipt_roster(target, &[who]),
        Err(E::NotAccepted)
    );
    store
        .finish(claim.token, Outcome::NotSentRetryAt(NOW + 1), NOW)
        .unwrap();
    assert_eq!(
        store.enroll_receipt_roster(target, &[who]),
        Err(E::NotAccepted)
    );
    settle(&mut store, target.message, NOW + 1, Outcome::Uncertain);
    assert_eq!(
        store.enroll_receipt_roster(target, &[who]),
        Err(E::NotAccepted)
    );
    store
        .reconcile(target.message, Reconciled::NonAcceptanceConfirmed, NOW + 2)
        .unwrap();
    settle(&mut store, target.message, NOW + 2, Outcome::Confirmed);
    assert_eq!(
        store.enroll_receipt_roster(target, &[who]),
        Ok(FixtureEnrollment::Created)
    );

    let rejected = enqueue(&mut store, "denied");
    settle(&mut store, rejected.message, NOW + 3, Outcome::Rejected);
    assert_eq!(
        store.enroll_receipt_roster(rejected, &[]),
        Err(E::NotAccepted)
    );

    let InboundReceipt::Applied(incoming) = store
        .ingest_text(InboundText {
            stream_key: "synthetic-stream",
            sequence: 1,
            event_key: "synthetic-event",
            conversation: 1,
            text: "Synthetic input",
            reply_to: None,
            created_ms: NOW,
        })
        .unwrap()
    else {
        panic!("expected a new fixture");
    };
    let incoming = FixtureReceiptScope {
        message: incoming,
        conversation: 1,
    };
    assert_eq!(store.fixture_receipts(incoming), Err(E::NotOutgoing));
    assert_eq!(
        store.record_fixture_receipt(incoming, who, FixtureObservation::Read),
        Err(E::NotOutgoing)
    );
    assert_eq!(
        store.enroll_receipt_roster(incoming, &[who]),
        Err(E::NotOutgoing)
    );
}

#[test]
fn missing_roster_known_zero_and_pending_are_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = initialized(&dir);
    let zero = enqueue(&mut store, "known-empty");
    let pending = enqueue(&mut store, "pending");
    settle(&mut store, zero.message, NOW, Outcome::Confirmed);
    settle(&mut store, pending.message, NOW, Outcome::Confirmed);
    assert_eq!(store.fixture_receipts(zero).unwrap().counts(), None);
    assert_eq!(
        store.record_fixture_receipt(zero, recipient(1), FixtureObservation::Delivered),
        Err(FixtureReceiptError::Untracked)
    );
    store.enroll_receipt_roster(zero, &[]).unwrap();
    assert_eq!(
        store.fixture_receipts(zero).unwrap().counts(),
        Some(FixtureReceiptCounts::default())
    );
    assert_eq!(
        store.record_fixture_receipt(zero, recipient(1), FixtureObservation::Delivered),
        Err(FixtureReceiptError::NotEnrolled)
    );
    store
        .enroll_receipt_roster(pending, &[recipient(1)])
        .unwrap();
    assert_eq!(
        store.fixture_receipts(pending).unwrap().counts(),
        Some(FixtureReceiptCounts {
            pending: 1,
            delivered_only: 0,
            read: 0
        })
    );
}

#[test]
fn repeated_and_reordered_observations_do_not_write_or_inflate_counts() {
    use FixtureObservation::{Delivered, Read};
    use FixtureUpdate::{Advanced, Duplicate, Stale};
    let dir = tempfile::tempdir().unwrap();
    let mut store = initialized(&dir);
    let scope = enqueue(&mut store, "three-slots");
    settle(&mut store, scope.message, NOW, Outcome::Confirmed);
    let [first, second, third] = [recipient(7), recipient(11), recipient(u32::MAX)];
    store
        .enroll_receipt_roster(scope, &[third, first, second])
        .unwrap();
    assert_eq!(
        store.record_fixture_receipt(scope, first, Delivered),
        Ok(Advanced)
    );
    assert_eq!(
        store.record_fixture_receipt(scope, second, Read),
        Ok(Advanced)
    );
    let before = store.conn.total_changes();
    assert_eq!(
        store.record_fixture_receipt(scope, first, Delivered),
        Ok(Duplicate)
    );
    assert_eq!(
        store.record_fixture_receipt(scope, second, Read),
        Ok(Duplicate)
    );
    assert_eq!(
        store.record_fixture_receipt(scope, second, Delivered),
        Ok(Stale)
    );
    assert_eq!(
        store.enroll_receipt_roster(scope, &[second, first, third]),
        Ok(FixtureEnrollment::Unchanged)
    );
    assert_eq!(
        store.enroll_receipt_roster(scope, &[second, first]),
        Err(FixtureReceiptError::RosterConflict)
    );
    assert_eq!(
        store.record_fixture_receipt(scope, recipient(8), Delivered),
        Err(FixtureReceiptError::NotEnrolled)
    );
    assert_eq!(
        store.record_fixture_receipt(
            FixtureReceiptScope {
                conversation: 2,
                ..scope
            },
            third,
            Read
        ),
        Err(FixtureReceiptError::MissingMessage)
    );
    assert_eq!(store.conn.total_changes(), before);

    assert_eq!(
        store.fixture_receipts(scope).unwrap(),
        FixtureReceiptView::Tracked(vec![
            FixtureReceipt {
                recipient: first,
                progress: FixtureProgress::Delivered
            },
            FixtureReceipt {
                recipient: second,
                progress: FixtureProgress::Read
            },
            FixtureReceipt {
                recipient: third,
                progress: FixtureProgress::Pending
            },
        ])
    );
    assert_eq!(
        store.fixture_receipts(scope).unwrap().counts(),
        Some(FixtureReceiptCounts {
            pending: 1,
            delivered_only: 1,
            read: 1
        })
    );
    assert_eq!(
        store.record_fixture_receipt(scope, first, Read),
        Ok(Advanced)
    );
    assert_eq!(
        store.fixture_receipts(scope).unwrap().counts(),
        Some(FixtureReceiptCounts {
            pending: 1,
            delivered_only: 0,
            read: 2
        })
    );
    assert_eq!(
        store.page(1, None, 1).unwrap()[0].delivery,
        Delivery::Confirmed
    );
    drop(store);

    let store = Store::open(&dir.path().join("profile")).unwrap();
    assert_eq!(
        store.fixture_receipts(scope).unwrap().counts(),
        Some(FixtureReceiptCounts {
            pending: 1,
            delivered_only: 0,
            read: 2
        })
    );
}

#[test]
fn enrollment_is_bounded_and_all_or_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = initialized(&dir);
    let scope = enqueue(&mut store, "atomic-roster");
    settle(&mut store, scope.message, NOW, Outcome::Confirmed);
    assert!(FixtureRecipientId::new(0).is_none());
    let [first, second] = [recipient(7), recipient(11)];
    assert_eq!(
        store.enroll_receipt_roster(scope, &[first, first]),
        Err(FixtureReceiptError::InvalidRoster)
    );
    let oversized: Vec<_> = (1..=MAX_FIXTURE_RECIPIENTS as u32 + 1)
        .map(recipient)
        .collect();
    assert_eq!(
        store.enroll_receipt_roster(scope, &oversized),
        Err(FixtureReceiptError::InvalidRoster)
    );

    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fixture_enrollment_abort BEFORE INSERT ON fixture_receipt_members
         WHEN NEW.recipient=11 BEGIN SELECT RAISE(ABORT, 'synthetic private diagnostic'); END;",
        )
        .unwrap();
    let error = store
        .enroll_receipt_roster(scope, &[first, second])
        .unwrap_err();
    assert_eq!(error, FixtureReceiptError::Storage);
    assert!(!format!("{error:?}: {error}").contains("synthetic private diagnostic"));
    assert_eq!(
        store.fixture_receipts(scope),
        Ok(FixtureReceiptView::Untracked)
    );
    store
        .conn
        .execute_batch("DROP TRIGGER fixture_enrollment_abort")
        .unwrap();
    store
        .enroll_receipt_roster(scope, &oversized[..MAX_FIXTURE_RECIPIENTS])
        .unwrap();
    assert_eq!(
        store
            .fixture_receipts(scope)
            .unwrap()
            .counts()
            .unwrap()
            .pending,
        MAX_FIXTURE_RECIPIENTS
    );
}

fn old_profile(
    root: &tempfile::TempDir,
    version: i64,
) -> (std::path::PathBuf, FixtureReceiptScope) {
    let path = root.path().join("old-profile");
    let conn = Connection::open(private_profile(&path).unwrap()).unwrap();
    conn.execute_batch(INITIAL).unwrap();
    if version == 2 {
        conn.execute_batch(INBOUND).unwrap();
        conn.execute("INSERT INTO inbound_streams VALUES ('synthetic', 0)", [])
            .unwrap();
    }
    conn.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    conn.pragma_update(None, "user_version", version).unwrap();
    conn.execute_batch(
        "INSERT INTO conversations(id, label) VALUES (1, 'Fixture');
         INSERT INTO messages(id, conversation_id, request_key, body, created_ms)
         VALUES (7, 1, 'fixture-before-migration', 'Synthetic pre-existing text', 5);
         INSERT INTO outbox(message_id, phase, ready_ms) VALUES (7, 4, 5);",
    )
    .unwrap();
    (
        path,
        FixtureReceiptScope {
            conversation: 1,
            message: 7,
        },
    )
}

#[test]
fn old_profiles_upgrade_without_inventing_recipient_delivery() {
    for version in [1, 2] {
        let dir = tempfile::tempdir().unwrap();
        let (path, scope) = old_profile(&dir, version);
        let mut store = Store::open(&path).unwrap();
        let upgraded = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap();
        assert_eq!(upgraded, crate::SCHEMA);
        assert_eq!(
            store.page(1, None, 1).unwrap()[0].delivery,
            Delivery::Confirmed
        );
        assert_eq!(
            store.fixture_receipts(scope),
            Ok(FixtureReceiptView::Untracked)
        );
        let retained: bool = store
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM inbound_streams WHERE stream_key='synthetic')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(retained, version == 2);
        store.enroll_receipt_roster(scope, &[recipient(1)]).unwrap();
        store
            .record_fixture_receipt(scope, recipient(1), FixtureObservation::Read)
            .unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store
                .fixture_receipts(scope)
                .unwrap()
                .counts()
                .unwrap()
                .read,
            1
        );
    }
}

#[test]
fn failed_third_step_rolls_the_entire_v1_upgrade_back() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = old_profile(&dir, 1);
    let db = private_profile(&path).unwrap();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch("CREATE TABLE fixture_receipt_members(existing integer);")
        .unwrap();
    drop(conn);
    assert!(matches!(Store::open(&path), Err(crate::Error::Sql(_))));
    let conn = Connection::open(db).unwrap();
    let version = conn
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .unwrap();
    assert_eq!(version, 1);
    let leaked: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('inbound_streams', 'fixture_receipt_rosters')",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(leaked, 0);
}

#[test]
fn concurrent_connections_cannot_downgrade_a_read_fixture() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = initialized(&dir);
    let target = enqueue(&mut store, "competing-receipts");
    settle(&mut store, target.message, NOW, Outcome::Confirmed);
    let who = recipient(1);
    store.enroll_receipt_roster(target, &[who]).unwrap();

    let path = dir.path().join("profile");
    let mut writer_a = Store::open(&path).unwrap();
    let mut writer_b = Store::open(&path).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let delivered = scope.spawn(|| {
            barrier.wait();
            writer_a.record_fixture_receipt(target, who, FixtureObservation::Delivered)
        });
        let read = scope.spawn(|| {
            barrier.wait();
            writer_b.record_fixture_receipt(target, who, FixtureObservation::Read)
        });
        assert!(matches!(
            delivered.join().unwrap(),
            Ok(FixtureUpdate::Advanced | FixtureUpdate::Stale)
        ));
        assert_eq!(read.join().unwrap(), Ok(FixtureUpdate::Advanced));
    });
    assert_eq!(
        store.fixture_receipts(target).unwrap().counts(),
        Some(FixtureReceiptCounts {
            pending: 0,
            delivered_only: 0,
            read: 1
        })
    );
}
