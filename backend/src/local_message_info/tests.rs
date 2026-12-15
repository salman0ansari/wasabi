use super::*;
use crate::{
    InboundReceipt, InboundText, Outcome, Reconciled, SearchText, SendText,
    forward_text::{ForwardOutcome, ForwardReceipt, ForwardText},
    inbox_state::Change,
    queued_text_cancel::{CancelQueuedText, CancelQueuedTextOutcome},
    queued_text_edit::{EditQueuedText, EditQueuedTextOutcome},
    reading_positions::{ReadingOffset, ReadingOutcome, ReadingPosition},
};

fn outbound(chat: ConversationId, key: &str, time: i64) -> SendText<'_> {
    SendText {
        conversation: chat,
        request_key: key,
        text: "Original synthetic text",
        reply_to: None,
        now_ms: time,
    }
}

fn inbound(chat: ConversationId, quote: Option<MessageId>) -> InboundText<'static> {
    InboundText {
        stream_key: "fixture-stream",
        sequence: 1,
        event_key: "fixture-inbound-event",
        conversation: chat,
        text: "Private synthetic inbound",
        reply_to: quote,
        created_ms: 1_750_000_000_000,
    }
}

fn received(store: &mut Store, request: InboundText<'_>) -> MessageId {
    let InboundReceipt::Applied(id) = store.ingest_text(request).unwrap() else {
        panic!("new local inbound fixture was not stored");
    };
    id
}

fn fixture() -> (tempfile::TempDir, Store) {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("profile")).unwrap();
    store.put_conversation(1, "First synthetic chat").unwrap();
    store.put_conversation(2, "Second synthetic chat").unwrap();
    (temp, store)
}

fn changes(store: &Store) -> i64 {
    store
        .conn
        .query_row("SELECT total_changes()", [], |r| r.get(0))
        .unwrap()
}

fn missing(store: &Store, chat: ConversationId, row: MessageId) {
    assert!(matches!(
        store.local_message_info(chat, row),
        Err(Error::MissingReference)
    ));
}

#[test]
fn exact_old_metadata_survives_reopen_and_info_has_no_storage_or_transport_effect() {
    let (temp, mut store) = fixture();
    let first = store
        .enqueue_text(outbound(1, "original-quote", 5))
        .unwrap();
    let canceled_request = SendText {
        reply_to: Some(first),
        ..outbound(1, "canceled-durable", 6)
    };
    let canceled = store.enqueue_text(canceled_request).unwrap();
    let edit = store.editable_queued_text(1, canceled).unwrap().unwrap();
    assert!(matches!(
        store
            .edit_queued_text(EditQueuedText {
                expected: edit.version,
                text: "uniqueeditedfixture",
                now_ms: 7,
            })
            .unwrap(),
        EditQueuedTextOutcome::Applied(_)
    ));
    let input = inbound(1, Some(first));
    let incoming = received(&mut store, input);
    let forward_request = ForwardText {
        source: store.forward_source(1, incoming).unwrap(),
        destination: store.forward_destination(2).unwrap(),
        request_key: "copied-fixture",
        now_ms: 8,
    };
    let ForwardOutcome::QueuedLocally { message: copied } =
        store.enqueue_forward_text(forward_request).unwrap()
    else {
        panic!("forward fixture was not saved");
    };
    let approval = store
        .prepare_queued_text_cancel(1, canceled)
        .unwrap()
        .unwrap();
    assert_eq!(
        store
            .cancel_queued_text(CancelQueuedText {
                expected: approval.version,
                now_ms: 9
            })
            .unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    for seq in 0..205 {
        store
            .enqueue_text(outbound(1, &format!("tail-{seq}"), 10 + seq))
            .unwrap();
    }
    assert!(
        store
            .page(1, None, 200)
            .unwrap()
            .iter()
            .all(|row| row.id != canceled)
    );
    let draft = store
        .save_draft(
            store.draft(1).unwrap().version,
            "Keep this unsent",
            Some(first),
        )
        .unwrap();
    let ReadingOutcome::Applied(reading) = store
        .save_reading_position(
            store.reading_position(1).unwrap().version,
            ReadingPosition::Anchor {
                message: incoming,
                offset: ReadingOffset::new(-8).unwrap(),
            },
        )
        .unwrap()
    else {
        panic!("reading fixture state was not saved");
    };
    let marked = store
        .update_conversation(1, 0, Change::MarkUnread(true))
        .unwrap();
    let prefs = store
        .update_conversation(1, marked.revision, Change::Archive(true))
        .unwrap();
    let before_context = store.context_around(1, canceled, 1).unwrap();
    drop(store);
    let mut cold = Store::open(&temp.path().join("profile")).unwrap();
    let before = changes(&cold);

    assert_eq!(
        cold.local_message_info(1, canceled).unwrap(),
        LocalMessageInfo {
            conversation: 1,
            message: canceled,
            created_ms: 6,
            state: LocalMessageState::OutgoingCanceledLocally,
            content: LocalMessageContent::Text,
            has_quote: true,
            edited_locally: true,
            forwarded_locally: false,
        }
    );
    let saved_inbound = cold.local_message_info(1, incoming).unwrap();
    assert_eq!(saved_inbound.created_ms, input.created_ms);
    assert_eq!(saved_inbound.state, LocalMessageState::IncomingSaved);
    assert_eq!(saved_inbound.content, LocalMessageContent::Text);
    assert!(saved_inbound.has_quote);
    assert!(!saved_inbound.forwarded_locally);
    let forward = cold.local_message_info(2, copied).unwrap();
    assert_eq!(
        forward.state,
        LocalMessageState::OutgoingQueuedBeforeFirstClaim
    );
    assert!(forward.forwarded_locally);
    assert!(!forward.has_quote);
    assert!(!forward.edited_locally);
    missing(&cold, 2, incoming);
    missing(&cold, 1, copied);
    missing(&cold, 1, i64::MAX);
    assert!(matches!(
        cold.local_message_info(0, incoming),
        Err(Error::Invalid("local message info scope"))
    ));

    let found = cold
        .search_messages(SearchText {
            query: "uniqueeditedfixture",
            conversation: Some(1),
            before: None,
            limit: 4,
        })
        .unwrap();
    assert_eq!(
        found.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [canceled]
    );
    assert_eq!(cold.context_around(1, canceled, 1).unwrap(), before_context);
    assert_eq!(cold.conversation_preferences(1).unwrap(), prefs);
    assert_eq!(cold.reading_position(1).unwrap(), reading);
    assert_eq!(cold.draft(1).unwrap(), draft);
    assert_eq!(
        cold.forward_receipt(forward_request).unwrap(),
        ForwardReceipt::Stored { message: copied }
    );
    assert_eq!(cold.inbound_cursor(input.stream_key).unwrap(), 1);
    assert_eq!(changes(&cold), before);
    assert!(!temp.path().join("profile/attachments-v1").exists());

    // The existing exact receipts still refer to the original rows.
    assert_eq!(cold.enqueue_text(canceled_request).unwrap(), canceled);
    assert_eq!(
        cold.ingest_text(input).unwrap(),
        InboundReceipt::Replayed(incoming)
    );
    assert_eq!(cold.claim_next(30, 5).unwrap().unwrap().message.id, first);
}

#[test]
fn previously_claimed_even_if_raw_queued_never_reports_first_claim_or_delivery() {
    let (_temp, mut store) = fixture();
    let id = store.enqueue_text(outbound(1, "preclaim", 5)).unwrap();
    let state = |store: &Store| store.local_message_info(1, id).unwrap().state;
    assert_eq!(
        state(&store),
        LocalMessageState::OutgoingQueuedBeforeFirstClaim
    );
    let claimed = store.claim_next(5, 3).unwrap().unwrap();
    assert_eq!(state(&store), LocalMessageState::OutgoingSaved);
    store.finish(claimed.token, Outcome::Uncertain, 6).unwrap();
    assert_eq!(state(&store), LocalMessageState::OutgoingSaved);
    store
        .reconcile(id, Reconciled::NonAcceptanceConfirmed, 7)
        .unwrap();
    assert_eq!(
        store.page(1, None, 2).unwrap()[0].delivery,
        crate::Delivery::Queued
    );
    assert_eq!(state(&store), LocalMessageState::OutgoingSaved);
    let claimed_again = store.claim_next(7, 3).unwrap().unwrap();
    store
        .finish(claimed_again.token, Outcome::Confirmed, 8)
        .unwrap();
    assert_eq!(state(&store), LocalMessageState::OutgoingSaved);
}

#[test]
fn corrupt_typed_metadata_and_dual_or_detached_rows_fail_closed() {
    let (_temp, mut store) = fixture();
    let dangling = store.enqueue_text(outbound(1, "dangling", 5)).unwrap();
    let foreign_quote = store.enqueue_text(outbound(2, "foreign-quote", 5)).unwrap();
    let bad_quote = store.enqueue_text(outbound(1, "bad-quote", 5)).unwrap();
    let bad_edit = store.enqueue_text(outbound(1, "bad-edit", 5)).unwrap();
    let bad_forward = store.enqueue_text(outbound(1, "bad-forward", 5)).unwrap();
    let bad_size = store.enqueue_text(outbound(1, "bad-size", 5)).unwrap();
    let bad_digest = store.enqueue_text(outbound(1, "bad-digest", 5)).unwrap();
    let bad_cancel = store.enqueue_text(outbound(1, "bad-cancel", 5)).unwrap();
    let invalid_phase = store.enqueue_text(outbound(1, "invalid-phase", 5)).unwrap();
    let bad_clock = store.enqueue_text(outbound(1, "bad-clock", 5)).unwrap();
    let dual = received(&mut store, inbound(1, None));
    store
        .conn
        .execute_batch(
            "PRAGMA foreign_keys=OFF; PRAGMA ignore_check_constraints=ON;
         DROP TRIGGER outbox_excludes_inbound_event;",
        )
        .unwrap();
    for (sql, id) in [
        ("DELETE FROM outbox WHERE message_id=?1", dangling),
        (
            "INSERT INTO message_text_edits VALUES(?1,2,1,'wrong conversation',5)",
            bad_edit,
        ),
        (
            "INSERT INTO forward_text_enqueues VALUES(?1,1,zeroblob(31))",
            bad_forward,
        ),
        (
            "INSERT INTO message_images VALUES(?1,lower(hex(zeroblob(32))),'image/png',16777217)",
            bad_size,
        ),
        (
            "INSERT INTO message_images VALUES(?1,substr(lower(hex(zeroblob(32))),1,63)||char(0),'image/png',2)",
            bad_digest,
        ),
        (
            "UPDATE outbox SET attempt=1,phase=1,leased_ms=5,deadline_ms=8,canceled_local_ms=5 WHERE message_id=?1",
            bad_cancel,
        ),
        (
            "UPDATE outbox SET phase=7 WHERE message_id=?1",
            invalid_phase,
        ),
        ("UPDATE messages SET created_ms=-1 WHERE id=?1", bad_clock),
        (
            "INSERT INTO outbox(message_id,phase,ready_ms) VALUES(?1,0,5)",
            dual,
        ),
    ] {
        assert_eq!(store.conn.execute(sql, [id]).unwrap(), 1);
        missing(&store, 1, id);
    }
    store
        .conn
        .execute(
            "UPDATE messages SET reply_message_id=?2 WHERE id=?1",
            params![bad_quote, foreign_quote],
        )
        .unwrap();
    missing(&store, 1, bad_quote);
    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [dual])
        .unwrap();
    assert_eq!(
        store.local_message_info(1, dual).unwrap().state,
        LocalMessageState::IncomingSaved
    );
    store
        .conn
        .execute("DELETE FROM inbound_streams", [])
        .unwrap();
    missing(&store, 1, dual);
}

#[cfg(target_os = "linux")]
#[test]
fn genuine_png_reference_does_not_touch_or_claim_to_validate_cache() {
    use crate::image_message::SendImage;
    let (temp, mut store) = fixture();
    let first = store.enqueue_text(outbound(1, "prior-quote", 3)).unwrap();
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[11, 22, 33, 255]).unwrap();
    writer.finish().unwrap();
    let reference = store.stage_image(&bytes[..], bytes.len() as u64).unwrap();
    let id = store
        .enqueue_image(SendImage {
            conversation: 1,
            request_key: "attached",
            caption: "Synthetic saved caption",
            reply_to: Some(first),
            now_ms: 4,
            image: reference.id,
        })
        .unwrap();
    let before = store.local_message_info(1, id).unwrap();
    assert_eq!(
        before.content,
        LocalMessageContent::PngReference {
            byte_size: bytes.len() as u64
        }
    );
    assert!(before.has_quote);
    assert_eq!(
        before.state,
        LocalMessageState::OutgoingQueuedBeforeFirstClaim
    );

    let profile = temp.path().join("profile");
    let cache = profile.join("attachments-v1");
    std::fs::rename(&cache, temp.path().join("owned-displaced-cache")).unwrap();
    drop(store);
    let cold = Store::open(&profile).unwrap();
    let writes = changes(&cold);
    assert_eq!(cold.local_message_info(1, id).unwrap(), before);
    missing(&cold, 2, id);
    assert_eq!(changes(&cold), writes);
    assert!(!cache.exists());
}
