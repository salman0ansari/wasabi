use std::{fs, path::Path};

use super::*;
use crate::{
    APPLICATION_ID, Outcome, SearchText, SendText,
    drafts::EnqueueDraft,
    forward_text::{ForwardOutcome, ForwardReceipt, ForwardText},
    inbox_state::Change,
    message_reactions::{LocalReaction, ReactionOutcome},
    receipts::{FixtureEnrollment, FixtureReceiptScope, FixtureRecipientId},
};

const PREDECESSOR: [&str; 20] = [
    include_str!("../../../migrations/0001-initial.sql"),
    include_str!("../../../migrations/0002-inbound.sql"),
    include_str!("../../../migrations/0003-fixture-receipts.sql"),
    include_str!("../../../migrations/0004-search.sql"),
    include_str!("../../../migrations/0005-inbox-state.sql"),
    include_str!("../../../migrations/0006-group-roster.sql"),
    include_str!("../../../migrations/0007-image-messages.sql"),
    include_str!("../../../migrations/0008-group-polls.sql"),
    include_str!("../../../migrations/0009-drafts.sql"),
    include_str!("../../../migrations/0010-fixture-poll-discovery.sql"),
    include_str!("../../../migrations/0011-desktop-preferences.sql"),
    include_str!("../../../migrations/0012-reading-position.sql"),
    include_str!("../../../migrations/0013-local-chat-creations.sql"),
    include_str!("../../../migrations/0014-message-stars.sql"),
    include_str!("../../../migrations/0015-conversation-favourites.sql"),
    include_str!("../../../migrations/0016-forward-text.sql"),
    include_str!("../../../migrations/0017-queued-text-edits.sql"),
    include_str!("../../../migrations/0018-queued-text-cancel.sql"),
    include_str!("../../../migrations/0019-local-chat-names.sql"),
    include_str!("../../../migrations/0020-message-local-reactions.sql"),
];

fn version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn real_v20(path: &Path) -> Store {
    // Build the actual released old table shapes. Do not relabel a current
    // database or use a fixture that secretly has the pin schema already.
    let file = crate::private_profile(path).unwrap();
    let mut conn = Connection::open(file).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.pragma_update(None, "trusted_schema", false).unwrap();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    for script in PREDECESSOR {
        tx.execute_batch(script).unwrap();
    }
    tx.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    tx.pragma_update(None, "user_version", 20).unwrap();
    tx.commit().unwrap();
    let profile = conn
        .query_row(
            "SELECT token_scope FROM profile WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    Store {
        conn,
        profile,
        #[cfg(target_os = "linux")]
        attachment_profile: None,
    }
}

fn creation_request() -> CreateLocalChat<'static> {
    CreateLocalChat {
        request_key: [51; 16],
        label: "Original local fixture",
    }
}

type OutboxSnapshot = Vec<(i64, i64, i64, i64, Option<i64>)>;

fn outbox_shape(store: &Store) -> OutboxSnapshot {
    let mut stmt = store
        .conn
        .prepare(
            "SELECT message_id,phase,attempt,ready_ms,canceled_local_ms
             FROM outbox ORDER BY message_id",
        )
        .unwrap();
    stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

#[test]
fn genuine_v20_reopen_preserves_reactions_rename_origin_and_saved_local_state() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("v20");
    let mut old = real_v20(&path);
    let chat = old.create_local_chat(creation_request()).unwrap().id;
    let other = explicit_local(&mut old, 52, "Another explicit local chat");
    let initial_name = old.local_chat_name(chat).unwrap().unwrap();
    let LocalChatRenameOutcome::Renamed(name) = old
        .rename_local_chat(RenameLocalChat {
            expected: initial_name.version,
            label: "Renamed local fixture",
        })
        .unwrap()
    else {
        panic!("v20 rename did not settle");
    };
    let ordinary = SendText {
        conversation: chat,
        request_key: "prior-compose",
        text: "orchardoriginal",
        reply_to: None,
        now_ms: 7,
    };
    let id = old.enqueue_text(ordinary).unwrap();
    let edit = old.editable_queued_text(chat, id).unwrap().unwrap();
    assert!(matches!(
        old.edit_queued_text(EditQueuedText {
            expected: edit.version,
            text: "orchardrevised",
            now_ms: 8,
        })
        .unwrap(),
        EditQueuedTextOutcome::Applied(_)
    ));
    let forward = ForwardText {
        source: old.forward_source(chat, id).unwrap(),
        destination: old.forward_destination(other).unwrap(),
        request_key: "prior-forward",
        now_ms: 9,
    };
    let ForwardOutcome::QueuedLocally { message: copy } =
        old.enqueue_forward_text(forward).unwrap()
    else {
        panic!("v20 forward fixture did not settle");
    };
    let cancellation = old.prepare_queued_text_cancel(chat, id).unwrap().unwrap();
    assert_eq!(
        old.cancel_queued_text(CancelQueuedText {
            expected: cancellation.version,
            now_ms: 10,
        })
        .unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    let empty = old.local_message_reaction(chat, id).unwrap();
    let ReactionOutcome::Applied(reaction) = old
        .set_local_message_reaction(empty.version, Some(LocalReaction::Love))
        .unwrap()
    else {
        panic!("v20 reaction on canceled local text did not settle");
    };
    let empty_copy = old.local_message_reaction(other, copy).unwrap();
    let ReactionOutcome::Applied(reacted_copy) = old
        .set_local_message_reaction(empty_copy.version, Some(LocalReaction::Thanks))
        .unwrap()
    else {
        panic!("v20 destination reaction did not settle");
    };
    let ReactionOutcome::Applied(cleared_reaction) = old
        .set_local_message_reaction(reacted_copy.version, None)
        .unwrap()
    else {
        panic!("v20 clear did not retain its own revision");
    };
    let marker = old.message_star(chat, id).unwrap();
    old.set_message_star(marker.version, true).unwrap();
    let star = old.message_star(chat, id).unwrap();
    let draft = old
        .save_draft(old.draft(chat).unwrap().version, "Prior draft", Some(id))
        .unwrap();
    let consume = EnqueueDraft {
        version: draft.version,
        request_key: "prior-draft-enqueue",
        now_ms: 11,
    };
    let consumed = old.enqueue_draft(consume).unwrap();
    let unsent = old
        .save_draft(
            old.draft(chat).unwrap().version,
            "Leave this draft alone",
            Some(id),
        )
        .unwrap();
    let reading = old.reading_position(chat).unwrap();
    let ReadingOutcome::Applied(reading) = old
        .save_reading_position(
            reading.version,
            ReadingPosition::Anchor {
                message: id,
                offset: ReadingOffset::new(-33).unwrap(),
            },
        )
        .unwrap()
    else {
        panic!("v20 reading fixture did not settle");
    };
    let conversation_pin = old.update_conversation(chat, 0, Change::Pin(true)).unwrap();
    let lease = old.claim_next(12, 5).unwrap().unwrap();
    assert_eq!(lease.message.id, copy);
    old.finish(lease.token, Outcome::Confirmed, 13).unwrap();
    let receipt_scope = FixtureReceiptScope {
        conversation: other,
        message: copy,
    };
    let roster = [FixtureRecipientId::new(1).unwrap()];
    assert_eq!(
        old.enroll_receipt_roster(receipt_scope, &roster),
        Ok(FixtureEnrollment::Created)
    );
    let receipts = old.fixture_receipts(receipt_scope).unwrap();
    let raw = outbox_shape(&old);
    let profile = old.profile;
    assert_eq!(version(&old.conn), 20);
    assert!(
        old.conn
            .prepare("SELECT * FROM workspace_message_pins")
            .is_err()
    );
    drop(old);

    let mut upgraded = Store::open(&path).unwrap();
    assert_eq!(version(&upgraded.conn), crate::SCHEMA);
    assert_eq!(upgraded.profile, profile);
    assert_eq!(upgraded.local_chat_name(chat).unwrap().unwrap(), name);
    assert_eq!(
        upgraded.create_local_chat(creation_request()).unwrap(),
        name.chat
    );
    assert!(matches!(
        upgraded.create_local_chat(CreateLocalChat {
            label: "Renamed local fixture",
            ..creation_request()
        }),
        Err(Error::Conflict)
    ));
    assert_eq!(
        upgraded.conversation_summary(chat).unwrap().label,
        name.chat.label
    );
    assert_eq!(upgraded.local_message_reaction(chat, id).unwrap(), reaction);
    assert_eq!(
        upgraded.local_message_reaction(other, copy).unwrap(),
        cleared_reaction
    );
    assert!(matches!(
        upgraded.set_local_message_reaction(empty_copy.version, None).unwrap(),
        ReactionOutcome::Stale(current) if current == cleared_reaction
    ));
    assert_eq!(upgraded.message_star(chat, id).unwrap(), star);
    assert_eq!(upgraded.draft(chat).unwrap(), unsent);
    assert_eq!(upgraded.reading_position(chat).unwrap(), reading);
    assert_eq!(
        upgraded.conversation_preferences(chat).unwrap(),
        conversation_pin
    );
    assert_eq!(upgraded.enqueue_text(ordinary).unwrap(), id);
    assert_eq!(upgraded.enqueue_draft(consume).unwrap(), consumed);
    assert_eq!(upgraded.draft(chat).unwrap(), unsent);
    assert_eq!(
        upgraded.forward_receipt(forward).unwrap(),
        ForwardReceipt::Stored { message: copy }
    );
    assert_eq!(
        upgraded.enqueue_forward_text(forward).unwrap(),
        ForwardOutcome::AlreadyStored { message: copy }
    );
    assert_eq!(upgraded.fixture_receipts(receipt_scope).unwrap(), receipts);
    assert_eq!(outbox_shape(&upgraded), raw);

    assert_eq!(
        upgraded
            .conn
            .query_row("SELECT count(*) FROM workspace_message_pins", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
    let no_pin = state(&upgraded, chat);
    assert_eq!(no_pin.target, PinTarget::None);
    let pin = applied(
        upgraded
            .set_workspace_pin(no_pin.version, Some(id))
            .unwrap(),
    );
    assert_eq!(pin.target, PinTarget::Saved(id));
    assert_eq!(outbox_shape(&upgraded), raw);
    assert_eq!(
        upgraded
            .conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
    drop(upgraded);

    let reopened = Store::open(&path).unwrap();
    let before_read = changes(&reopened);
    let summary = reopened.workspace_pin(chat).unwrap();
    assert_eq!(summary.state, pin);
    assert_eq!(summary.summary.as_deref(), Some("orchardrevised"));
    let WorkspacePinReveal::Exact { state, context } =
        reopened.reveal_workspace_pin(pin.version).unwrap()
    else {
        panic!("reopened pin did not reveal its exact stored target");
    };
    assert_eq!(state, pin);
    assert_eq!(context.anchor, id);
    let row = context.rows.iter().find(|row| row.id == id).unwrap();
    assert_eq!(row.delivery, Delivery::CanceledLocally);
    assert!(row.edited_locally);
    assert_eq!(row.body, "orchardrevised");
    let found = reopened
        .search_messages(SearchText {
            query: "orchardrevised",
            conversation: Some(chat),
            before: None,
            limit: 8,
        })
        .unwrap();
    assert_eq!(
        found.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [id]
    );
    assert_eq!(reopened.local_message_reaction(chat, id).unwrap(), reaction);
    assert_eq!(reopened.reading_position(chat).unwrap(), reading);
    assert_eq!(reopened.draft(chat).unwrap(), unsent);
    assert_eq!(outbox_shape(&reopened), raw);
    assert_eq!(changes(&reopened), before_read);
}

#[test]
fn v21_same_name_collision_preserves_exact_v20_file_and_reaction() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("collision");
    let mut old = real_v20(&path);
    let chat = old.create_local_chat(creation_request()).unwrap().id;
    let id = send(&mut old, chat, "collision-note", "Keep this prior state");
    let empty = old.local_message_reaction(chat, id).unwrap();
    assert!(matches!(
        old.set_local_message_reaction(empty.version, Some(LocalReaction::Like))
            .unwrap(),
        ReactionOutcome::Applied(_)
    ));
    old.conn
        .execute_batch(
            "CREATE TABLE workspace_message_pins(sentinel TEXT NOT NULL);
             INSERT INTO workspace_message_pins VALUES('keep prior fixture');",
        )
        .unwrap();
    drop(old);

    let file = path.join(crate::NAME);
    let before = fs::read(&file).unwrap();
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    assert_eq!(fs::read(&file).unwrap(), before);

    let inspected = Connection::open(&file).unwrap();
    assert_eq!(version(&inspected), 20);
    let sentinel: String = inspected
        .query_row("SELECT sentinel FROM workspace_message_pins", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(sentinel, "keep prior fixture");
    let reaction = inspected
        .query_row(
            "SELECT conversation_id,revision,glyph FROM message_local_reactions
             WHERE message_id=?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(reaction, (chat, 1, 1));
}
