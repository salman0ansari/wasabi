use super::*;
use crate::{
    Delivery, SearchText, SendText,
    application::LocalApplication,
    drafts::{DraftError, EnqueueDraft},
    forward_text::ForwardText,
    group_info::{GroupDescription, GroupInfoPatch, GroupTitle},
    groups::FixtureActorId,
    inbox_state::Change,
    local_chat_names::RenameLocalChat,
    local_chats::CreateLocalChat,
    queued_text_cancel::CancelQueuedText,
    queued_text_edit::EditQueuedText,
};

const TEXT: &str = "Cabana forward fixture";
const QUERY: &str = "cabana";

fn direct(store: &mut Store, key: u8, label: &str) -> ConversationId {
    store
        .create_local_chat(CreateLocalChat {
            request_key: [key; 16],
            label,
        })
        .unwrap()
        .id
}

fn message(chat: ConversationId, key: &str) -> SendText<'_> {
    SendText {
        conversation: chat,
        request_key: key,
        text: TEXT,
        reply_to: None,
        now_ms: 5,
    }
}

fn fixture() -> (tempfile::TempDir, Store, ForwardSource, [ConversationId; 5]) {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("profile")).unwrap();
    let chat = direct(&mut store, 1, "Source");
    let quote = store
        .enqueue_text(SendText {
            text: "Prior quote",
            ..message(chat, "quote")
        })
        .unwrap();
    let id = store
        .enqueue_text(SendText {
            reply_to: Some(quote),
            ..message(chat, "source")
        })
        .unwrap();
    let source = store.forward_source(chat, id).unwrap();
    let targets = [
        direct(&mut store, 2, "First"),
        direct(&mut store, 3, "Second"),
        direct(&mut store, 4, "Third"),
        direct(&mut store, 5, "Fourth"),
        direct(&mut store, 6, "Fifth"),
    ];
    (temp, store, source, targets)
}

fn request(
    store: &Store,
    source: ForwardSource,
    chats: &[ConversationId],
    key: u8,
) -> ForwardBatch {
    ForwardBatch {
        review: store.prepare_forward_batch(source, chats).unwrap().review,
        request_key: [key; 16],
        now_ms: 50,
    }
}

fn copies(outcome: ForwardBatchOutcome) -> Vec<ForwardBatchCopy> {
    let ForwardBatchOutcome::QueuedLocally { copies } = outcome else {
        panic!("batch did not commit as a fresh local copy");
    };
    copies
}

fn count(store: &Store, sql: &str) -> i64 {
    store.conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn verify_no_copies(store: &Store, targets: &[ConversationId]) {
    for &chat in targets {
        assert!(store.page(chat, None, 5).unwrap().is_empty());
        let found = store
            .search_messages(SearchText {
                query: QUERY,
                conversation: Some(chat),
                before: None,
                limit: 10,
            })
            .unwrap();
        assert!(found.rows.is_empty());
    }
}

#[test]
fn exact_five_are_canonical_queued_and_keep_drafts_quotes_and_reopen_receipt() {
    let (temp, mut store, source, ids) = fixture();
    let prepared = store
        .prepare_forward_batch(source, &[ids[4], ids[2], ids[1], ids[3], ids[0]])
        .unwrap();
    assert_eq!(
        prepared
            .targets
            .iter()
            .map(|target| target.conversation)
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(
        prepared
            .targets
            .iter()
            .map(|target| target.title.as_str())
            .collect::<Vec<_>>(),
        ["First", "Second", "Third", "Fourth", "Fifth"]
    );
    assert_eq!(
        prepared.review,
        store.prepare_forward_batch(source, &ids).unwrap().review
    );
    let draft_a = store
        .save_draft(
            store.draft(source.conversation).unwrap().version,
            "Private source draft",
            None,
        )
        .unwrap();
    let draft_b = store
        .save_draft(
            store.draft(ids[2]).unwrap().version,
            "Private target draft",
            None,
        )
        .unwrap();
    let cmd = ForwardBatch {
        review: prepared.review,
        request_key: [77; 16],
        now_ms: 50,
    };
    assert_eq!(
        store.forward_batch_receipt(cmd).unwrap(),
        ForwardBatchReceipt::Missing
    );
    let copies = copies(store.enqueue_forward_batch(cmd).unwrap());
    assert_eq!(
        copies
            .iter()
            .map(|copy| copy.conversation)
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(
        count(&store, "SELECT count(*) FROM forward_text_enqueues"),
        5
    );
    assert_eq!(count(&store, "SELECT count(*) FROM outbox"), 7);
    for copy in &copies {
        let row = store
            .context_around(copy.conversation, copy.message, 0)
            .unwrap()
            .rows
            .remove(0);
        assert_eq!(row.body, TEXT);
        assert_eq!(row.created_ms, 50);
        assert_eq!(row.reply_to, None);
        assert_eq!(row.delivery, Delivery::Queued);
        assert!(row.forwarded_locally);
        assert!(!row.edited_locally);
        let found = store
            .search_messages(SearchText {
                query: QUERY,
                conversation: Some(copy.conversation),
                before: None,
                limit: 8,
            })
            .unwrap();
        assert_eq!(
            found.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            [copy.message]
        );
    }
    assert!(
        store
            .context_around(source.conversation, source.message, 0)
            .unwrap()
            .rows[0]
            .reply_to
            .is_some()
    );
    assert_eq!(store.draft(source.conversation).unwrap(), draft_a);
    assert_eq!(store.draft(ids[2]).unwrap(), draft_b);

    // Store exposes no physical message deletion. Remove only the synthetic
    // original to prove readback does not open it or current destination metadata.
    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [source.message])
        .unwrap();
    store
        .conn
        .execute("DELETE FROM messages WHERE id=?1", [source.message])
        .unwrap();
    store
        .update_conversation(ids[0], 0, Change::Archive(true))
        .unwrap();
    drop(store);
    let mut cold = Store::open(&temp.path().join("profile")).unwrap();
    let read = ForwardBatchReceipt::Stored { copies };
    let before = count(&cold, "SELECT total_changes()");
    assert_eq!(cold.forward_batch_receipt(cmd).unwrap(), read);
    let ForwardBatchReceipt::Stored { copies } = read else {
        unreachable!()
    };
    assert_eq!(
        cold.enqueue_forward_batch(cmd).unwrap(),
        ForwardBatchOutcome::AlreadyStored { copies }
    );
    assert_eq!(count(&cold, "SELECT total_changes()"), before);
    assert_eq!(cold.draft(source.conversation).unwrap(), draft_a);
    assert_eq!(cold.draft(ids[2]).unwrap(), draft_b);
}

#[test]
fn wrong_size_duplicate_source_foreign_and_unowned_tracked_targets_are_refused() {
    let (_temp, mut store, source, ids) = fixture();
    let tracked = 1000;
    store
        .put_conversation(tracked, "Tracked, not Workspace-owned")
        .unwrap();
    for list in [
        vec![],
        vec![ids[0]],
        vec![ids[0]; 6],
        vec![ids[0], ids[0]],
        vec![ids[0], source.conversation],
        vec![ids[0], 0],
    ] {
        assert!(matches!(
            store.prepare_forward_batch(source, &list),
            Err(Error::Invalid(_))
        ));
    }
    for list in [[tracked, ids[0]], [i64::MAX, ids[0]]] {
        assert!(matches!(
            store.prepare_forward_batch(source, &list),
            Err(Error::MissingReference)
        ));
    }
    let (_other, mut foreign, foreign_source, foreign_ids) = fixture();
    assert_eq!(foreign_ids, ids);
    assert_eq!(foreign_source.conversation, source.conversation);
    let own = request(&store, source, &ids[..2], 2);
    assert!(matches!(
        foreign.prepare_forward_batch(source, &ids[..2]),
        Err(Error::Invalid("forward batch scope"))
    ));
    assert!(matches!(
        foreign.enqueue_forward_batch(own),
        Err(Error::Invalid("forward batch scope"))
    ));
    assert!(matches!(
        foreign.forward_batch_receipt(own),
        Err(Error::Invalid("forward batch scope"))
    ));
    assert!(matches!(
        store.enqueue_forward_batch(ForwardBatch {
            request_key: [0; 16],
            ..own
        }),
        Err(Error::Invalid("forward batch key"))
    ));
    verify_no_copies(&store, &ids);
    verify_no_copies(&foreign, &ids);
}

#[test]
fn archived_then_restored_and_direct_or_group_rename_aba_invalidate_review() {
    let (_temp, mut store, source, direct_ids) = fixture();
    let owner = FixtureActorId::new(1).unwrap();
    let group = store
        .create_allocated_fixture_group("Actual Local Group", owner)
        .unwrap()
        .conversation();
    let ids = [direct_ids[0], group];
    let cmd = request(&store, source, &ids, 10);
    let saved = store
        .update_conversation(ids[0], 0, Change::Archive(true))
        .unwrap();
    assert!(matches!(
        store.enqueue_forward_batch(cmd),
        Err(Error::MissingReference)
    ));
    store
        .update_conversation(ids[0], saved.revision, Change::Archive(false))
        .unwrap();
    assert!(matches!(
        store.enqueue_forward_batch(cmd),
        Err(Error::Conflict)
    ));
    let fresh = request(&store, source, &ids, 11);
    for label in ["Temporarily renamed", "First"] {
        let name = store.local_chat_name(ids[0]).unwrap().unwrap();
        store
            .rename_local_chat(RenameLocalChat {
                expected: name.version,
                label,
            })
            .unwrap();
    }
    assert!(matches!(
        store.enqueue_forward_batch(fresh),
        Err(Error::Conflict)
    ));
    let fresh = request(&store, source, &ids, 12);
    for label in ["Group renamed", "Actual Local Group"] {
        let info = store.fixture_group_info(group, owner).unwrap();
        store
            .set_fixture_group_info(
                owner,
                info.edit.unwrap(),
                GroupInfoPatch {
                    title: GroupTitle::Set(label),
                    description: GroupDescription::Keep,
                },
            )
            .unwrap();
    }
    assert!(matches!(
        store.enqueue_forward_batch(fresh),
        Err(Error::Conflict)
    ));
    assert_eq!(
        store.forward_batch_receipt(fresh).unwrap(),
        ForwardBatchReceipt::Missing
    );
    verify_no_copies(&store, &ids);

    let fresh = request(&store, source, &ids, 13);
    let saved = copies(store.enqueue_forward_batch(fresh).unwrap());
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1].conversation, group);
    assert_eq!(
        store.fixture_group(group, owner).unwrap().label,
        "Actual Local Group"
    );
}

#[test]
fn source_archive_and_restore_require_new_review_but_not_for_exact_old_receipt() {
    let (_temp, mut store, source, ids) = fixture();
    let cmd = request(&store, source, &ids[..2], 80);
    let archived = store
        .update_conversation(source.conversation, 0, Change::Archive(true))
        .unwrap();
    assert!(matches!(
        store.prepare_forward_batch(source, &ids[..2]),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        store.enqueue_forward_batch(cmd),
        Err(Error::MissingReference)
    ));
    let unarchived = store
        .update_conversation(
            source.conversation,
            archived.revision,
            Change::Archive(false),
        )
        .unwrap();
    assert!(matches!(
        store.enqueue_forward_batch(cmd),
        Err(Error::Conflict)
    ));
    assert_eq!(
        store.forward_batch_receipt(cmd).unwrap(),
        ForwardBatchReceipt::Missing
    );
    verify_no_copies(&store, &ids);
    let fresh = request(&store, source, &ids[..2], 81);
    let copies = copies(store.enqueue_forward_batch(fresh).unwrap());
    store
        .update_conversation(
            source.conversation,
            unarchived.revision,
            Change::Archive(true),
        )
        .unwrap();
    assert_eq!(
        store.forward_batch_receipt(fresh).unwrap(),
        ForwardBatchReceipt::Stored { copies }
    );
}

#[test]
fn source_changes_before_first_write_and_late_receipt_failure_leave_no_fragments() {
    let (_temp, mut store, source, ids) = fixture();
    let cmd = request(&store, source, &ids[..3], 42);
    for text in ["Edited later", TEXT] {
        let current = store
            .editable_queued_text(source.conversation, source.message)
            .unwrap()
            .unwrap();
        store
            .edit_queued_text(EditQueuedText {
                expected: current.version,
                text,
                now_ms: 6,
            })
            .unwrap();
    }
    assert!(matches!(
        store.enqueue_forward_batch(cmd),
        Err(Error::Conflict)
    ));
    let source = store
        .forward_source(source.conversation, source.message)
        .unwrap();
    let stable = request(&store, source, &ids[..3], 43);
    // Fail after earlier text/index/outbox/receipt inserts would have run.
    store
        .conn
        .execute_batch(&format!(
            "CREATE TRIGGER late_fixture_failure BEFORE INSERT ON forward_text_enqueues
         WHEN NEW.conversation_id={} BEGIN SELECT RAISE(ABORT,'bounded late test'); END;",
            ids[2],
        ))
        .unwrap();
    assert!(matches!(
        store.enqueue_forward_batch(stable),
        Err(Error::Sql(_))
    ));
    assert_eq!(
        store.forward_batch_receipt(stable).unwrap(),
        ForwardBatchReceipt::Missing
    );
    assert_eq!(count(&store, "SELECT count(*) FROM outbox"), 2);
    assert_eq!(
        count(&store, "SELECT count(*) FROM forward_text_enqueues"),
        0
    );
    verify_no_copies(&store, &ids);
    store
        .conn
        .execute_batch("DROP TRIGGER late_fixture_failure;")
        .unwrap();

    let approval = store
        .prepare_queued_text_cancel(source.conversation, source.message)
        .unwrap()
        .unwrap();
    store
        .cancel_queued_text(CancelQueuedText {
            expected: approval.version,
            now_ms: 7,
        })
        .unwrap();
    assert!(matches!(
        store.enqueue_forward_batch(stable),
        Err(Error::MissingReference)
    ));
    assert_eq!(
        store.forward_batch_receipt(stable).unwrap(),
        ForwardBatchReceipt::Missing
    );
    verify_no_copies(&store, &ids);
}

#[test]
fn reserved_finite_namespace_rejects_all_public_paths_before_and_after_batch() {
    let (_temp, mut store, source, ids) = fixture();
    let cmd = request(&store, source, &ids, 88);
    let dst = store.forward_destination(ids[0]).unwrap();
    let draft = store
        .save_draft(store.draft(ids[0]).unwrap().version, "Keep draft", None)
        .unwrap();
    let keys = slot_keys(cmd.request_key);
    let old = ForwardText {
        source,
        destination: dst,
        request_key: "ordinary-forward",
        now_ms: 6,
    };
    assert!(matches!(
        store.enqueue_forward_text(old).unwrap(),
        crate::forward_text::ForwardOutcome::QueuedLocally { .. }
    ));
    for already_committed in [false, true] {
        if already_committed {
            assert_eq!(copies(store.enqueue_forward_batch(cmd).unwrap()).len(), 5);
        }
        for key in &keys {
            assert!(matches!(
                store.enqueue_text(message(ids[0], key)),
                Err(Error::Invalid("request key"))
            ));
            assert!(matches!(
                store.enqueue_draft(EnqueueDraft {
                    version: draft.version,
                    request_key: key,
                    now_ms: 6
                }),
                Err(DraftError::Store(Error::Invalid("request key")))
            ));
            let reserved = ForwardText {
                request_key: key,
                ..old
            };
            assert!(matches!(
                store.enqueue_forward_text(reserved),
                Err(Error::Invalid("request key"))
            ));
            assert!(matches!(
                store.forward_receipt(reserved),
                Err(Error::Invalid("request key"))
            ));
            #[cfg(target_os = "linux")]
            assert!(matches!(
                store.enqueue_image(crate::image_message::SendImage {
                    conversation: ids[0],
                    request_key: key,
                    caption: TEXT,
                    reply_to: None,
                    now_ms: 6,
                    image: "0".repeat(64).parse().unwrap(),
                }),
                Err(Error::Invalid("request key"))
            ));
        }
    }
    assert!(matches!(
        store.enqueue_forward_text(old).unwrap(),
        crate::forward_text::ForwardOutcome::AlreadyStored { .. }
    ));
    assert_eq!(store.draft(ids[0]).unwrap(), draft);
}

#[test]
fn changed_full_intent_partial_extra_and_preexisting_wrong_receipts_never_fill() {
    let (_temp, mut store, source, ids) = fixture();
    let cmd = request(&store, source, &ids[..3], 7);
    let smaller = request(&store, source, &ids[..2], 7);
    let expanded = request(&store, source, &ids, 7);
    let changed = request(&store, source, &[ids[0], ids[1], ids[4]], 7);
    let saved = copies(store.enqueue_forward_batch(cmd).unwrap());
    for bad in [
        smaller,
        expanded,
        changed,
        ForwardBatch { now_ms: 51, ..cmd },
    ] {
        assert!(matches!(
            store.forward_batch_receipt(bad),
            Err(Error::Conflict)
        ));
        assert!(matches!(
            store.enqueue_forward_batch(bad),
            Err(Error::Conflict)
        ));
    }
    assert!(store.page(ids[3], None, 5).unwrap().is_empty());
    assert!(store.page(ids[4], None, 5).unwrap().is_empty());

    store
        .conn
        .execute(
            "DELETE FROM forward_text_enqueues WHERE message_id=?1",
            [saved[1].message],
        )
        .unwrap();
    assert!(matches!(
        store.forward_batch_receipt(cmd),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        store.enqueue_forward_batch(cmd),
        Err(Error::Conflict)
    ));
    assert_eq!(count(&store, "SELECT count(*) FROM outbox"), 5);

    // Place an old single-forward receipt under an unused fifth slot by
    // deliberately rewriting a synthetic fixture outside supported APIs.
    let wrong_slot = request(&store, source, &ids[..2], 8);
    let reserved = slot_keys(wrong_slot.request_key);
    let legacy = ForwardText {
        source,
        destination: store.forward_destination(ids[4]).unwrap(),
        request_key: "old-legal-request",
        now_ms: 50,
    };
    let crate::forward_text::ForwardOutcome::QueuedLocally { message } =
        store.enqueue_forward_text(legacy).unwrap()
    else {
        panic!("missing fixture");
    };
    store
        .conn
        .execute(
            "UPDATE messages SET request_key=?2 WHERE id=?1",
            params![message, reserved[4]],
        )
        .unwrap();
    assert!(matches!(
        store.forward_batch_receipt(wrong_slot),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        store.enqueue_forward_batch(wrong_slot),
        Err(Error::Conflict)
    ));
    assert_eq!(count(&store, "SELECT count(*) FROM outbox"), 6);
}

#[test]
fn actor_dropped_ack_is_read_back_in_order_and_persists_after_reopen() {
    let (temp, store, source, ids) = fixture();
    drop(store);
    let path = temp.path().join("profile");
    let app = LocalApplication::start(path.clone()).unwrap();
    let prepared = app
        .prepare_forward_batch(source, &[ids[1], ids[0]])
        .unwrap()
        .wait()
        .unwrap();
    let cmd = ForwardBatch {
        review: prepared.review,
        request_key: [90; 16],
        now_ms: 51,
    };
    assert_eq!(
        app.forward_batch_receipt(cmd).unwrap().wait().unwrap(),
        ForwardBatchReceipt::Missing
    );
    drop(app.enqueue_forward_batch(cmd).unwrap());
    let receipt = app.forward_batch_receipt(cmd).unwrap().wait().unwrap();
    let ForwardBatchReceipt::Stored { copies } = &receipt else {
        panic!("accepted worker batch not stored");
    };
    assert_eq!(copies.len(), 2);
    app.close().unwrap();
    let cold = LocalApplication::start(path).unwrap();
    assert_eq!(
        cold.forward_batch_receipt(cmd).unwrap().wait().unwrap(),
        receipt
    );
    cold.close().unwrap();
}
