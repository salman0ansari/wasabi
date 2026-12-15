use std::{fs, path::Path};

use super::*;
use crate::{
    APPLICATION_ID,
    drafts::EnqueueDraft,
    forward_text::{ForwardOutcome, ForwardReceipt, ForwardText},
    local_chat_names::{LocalChatRenameOutcome, RenameLocalChat},
    local_chats::CreateLocalChat,
};

const PREDECESSOR: [&str; 19] = [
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
];

fn version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn real_v19(path: &Path) -> Store {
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
    tx.pragma_update(None, "user_version", 19).unwrap();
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

fn origin() -> CreateLocalChat<'static> {
    CreateLocalChat {
        request_key: [17; 16],
        label: "  Fixture original  ",
    }
}

#[test]
fn genuine_v19_reopen_preserves_renamed_creation_replay_and_small_local_workflows() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("prior-schema");
    let mut old = real_v19(&path);
    let chat = old.create_local_chat(origin()).unwrap().id;
    let other = old
        .create_local_chat(CreateLocalChat {
            request_key: [18; 16],
            label: "Independent local chat",
        })
        .unwrap()
        .id;
    let initial_name = old.local_chat_name(chat).unwrap().unwrap();
    let LocalChatRenameOutcome::Renamed(renamed) = old
        .rename_local_chat(RenameLocalChat {
            expected: initial_name.version,
            label: "  Fixture renamed  ",
        })
        .unwrap()
    else {
        panic!("prior rename not confirmed");
    };
    assert_eq!(old.create_local_chat(origin()).unwrap(), renamed.chat);
    assert_eq!(renamed.chat.label, "Fixture renamed");
    assert!(matches!(
        old.create_local_chat(CreateLocalChat {
            label: "Fixture renamed",
            ..origin()
        }),
        Err(Error::Conflict)
    ));

    let original = SendText {
        conversation: chat,
        ..send("fixture-edit-and-cancel", "pinebefore")
    };
    let id = old.enqueue_text(original).unwrap();
    let editable = old.editable_queued_text(chat, id).unwrap().unwrap();
    assert!(matches!(
        old.edit_queued_text(EditQueuedText {
            expected: editable.version,
            text: "pineafter",
            now_ms: 8,
        })
        .unwrap(),
        EditQueuedTextOutcome::Applied(_)
    ));
    let forward = ForwardText {
        source: old.forward_source(chat, id).unwrap(),
        destination: old.forward_destination(other).unwrap(),
        request_key: "fixture-forward",
        now_ms: 9,
    };
    let ForwardOutcome::QueuedLocally { message: copy } =
        old.enqueue_forward_text(forward).unwrap()
    else {
        panic!("prior forward not confirmed");
    };
    let approval = old.prepare_queued_text_cancel(chat, id).unwrap().unwrap();
    assert_eq!(
        old.cancel_queued_text(CancelQueuedText {
            expected: approval.version,
            now_ms: 10,
        })
        .unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    let token = old.message_star(chat, id).unwrap().version;
    old.set_message_star(token, true).unwrap();
    let star = old.message_star(chat, id).unwrap();
    let draft = old
        .save_draft(
            old.draft(chat).unwrap().version,
            "draft before upgrade",
            Some(id),
        )
        .unwrap();
    let consume = EnqueueDraft {
        version: draft.version,
        request_key: "fixture-draft-consume",
        now_ms: 11,
    };
    let consumed = old.enqueue_draft(consume).unwrap();
    let unsent = old
        .save_draft(
            old.draft(chat).unwrap().version,
            "leave draft intact",
            Some(id),
        )
        .unwrap();
    let claim = old.claim_next(12, 5).unwrap().unwrap();
    assert_eq!(claim.message.id, copy);
    old.finish(claim.token, Outcome::Confirmed, 13).unwrap();
    let scope = FixtureReceiptScope {
        conversation: other,
        message: copy,
    };
    let roster = [FixtureRecipientId::new(1).unwrap()];
    assert_eq!(
        old.enroll_receipt_roster(scope, &roster),
        Ok(FixtureEnrollment::Created)
    );
    let receipt = old.fixture_receipts(scope).unwrap();
    let profile = old.profile;
    assert_eq!(version(&old.conn), 19);
    assert!(
        old.conn
            .prepare("SELECT * FROM message_local_reactions")
            .is_err()
    );
    drop(old);

    let mut store = Store::open(&path).unwrap();
    assert_eq!(version(&store.conn), crate::SCHEMA);
    assert_eq!(store.profile, profile);
    assert_eq!(store.local_chat_name(chat).unwrap().unwrap(), renamed);
    assert_eq!(
        store.conversation_summary(chat).unwrap().label,
        renamed.chat.label
    );
    assert_eq!(store.create_local_chat(origin()).unwrap(), renamed.chat);
    assert!(matches!(
        store.create_local_chat(CreateLocalChat {
            label: "Fixture renamed",
            ..origin()
        }),
        Err(Error::Conflict)
    ));
    assert_eq!(
        store
            .conn
            .query_row("SELECT count(*) FROM message_local_reactions", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
    for (conversation, row) in [(chat, id), (other, copy), (chat, consumed)] {
        let state = store.local_message_reaction(conversation, row).unwrap();
        assert_eq!(state.version.revision, 0);
        assert_eq!(state.reaction, None);
    }
    let state = store.local_message_reaction(chat, id).unwrap();
    let reacted = applied(
        store
            .set_local_message_reaction(state.version, Some(LocalReaction::Love))
            .unwrap(),
    );
    assert_eq!(store.enqueue_text(original).unwrap(), id);
    assert_eq!(store.enqueue_draft(consume).unwrap(), consumed);
    assert_eq!(store.draft(chat).unwrap(), unsent);
    assert_eq!(store.message_star(chat, id).unwrap(), star);
    assert_eq!(
        store.forward_receipt(forward).unwrap(),
        ForwardReceipt::Stored { message: copy }
    );
    assert_eq!(
        store.enqueue_forward_text(forward).unwrap(),
        ForwardOutcome::AlreadyStored { message: copy }
    );
    assert_eq!(store.fixture_receipts(scope).unwrap(), receipt);
    assert_eq!(
        store.claim_next(14, 5).unwrap().unwrap().message.id,
        consumed
    );
    assert_eq!(
        store
            .conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
    drop(store);

    let store = Store::open(&path).unwrap();
    assert_eq!(store.local_message_reaction(chat, id).unwrap(), reacted);
    let rows = store
        .search_messages(SearchText {
            query: "pineafter",
            conversation: Some(chat),
            before: None,
            limit: 8,
        })
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        (row.id, row.delivery, row.edited_locally),
        (id, Delivery::CanceledLocally, true)
    );
    assert_eq!(row.body, "pineafter");
    assert_eq!(store.draft(chat).unwrap(), unsent);
    assert_eq!(store.fixture_receipts(scope).unwrap(), receipt);
}

#[test]
fn same_name_collision_preserves_exact_v19_bytes_version_title_and_original_ledger() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("collision");
    let mut old = real_v19(&path);
    let local = old.create_local_chat(origin()).unwrap();
    let before = old.local_chat_name(local.id).unwrap().unwrap();
    assert!(matches!(
        old.rename_local_chat(RenameLocalChat {
            expected: before.version,
            label: "Existing title",
        })
        .unwrap(),
        LocalChatRenameOutcome::Renamed(_)
    ));
    old.conn
        .execute_batch(
            "CREATE TABLE message_local_reactions(sentinel TEXT NOT NULL);
         INSERT INTO message_local_reactions VALUES('old fixture sentinel');",
        )
        .unwrap();
    drop(old);

    let file = path.join(crate::NAME);
    let original = fs::read(&file).unwrap();
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    assert_eq!(fs::read(&file).unwrap(), original);
    let inspected = Connection::open(&file).unwrap();
    assert_eq!(version(&inspected), 19);
    let names = inspected
        .query_row(
            "SELECT c.label,n.creation_label,n.name_revision
         FROM conversations c JOIN local_chat_names n ON n.conversation_id=c.id WHERE c.id=?1",
            [local.id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        names,
        ("Existing title".into(), "Fixture original".into(), 1)
    );
    let sentinel = inspected
        .query_row("SELECT sentinel FROM message_local_reactions", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap();
    assert_eq!(sentinel, "old fixture sentinel");
}
