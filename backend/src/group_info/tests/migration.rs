use std::{fs, path::Path};

use super::*;
use crate::{
    APPLICATION_ID, Delivery, Outcome, SearchText, SendText,
    local_chat_names::{LocalChatRenameOutcome, RenameLocalChat},
    local_chats::CreateLocalChat,
    message_reactions::{LocalReaction, ReactionOutcome},
    queued_text_cancel::{CancelQueuedText, CancelQueuedTextOutcome},
    reading_positions::{ReadingOffset, ReadingOutcome, ReadingPosition},
    receipts::{FixtureEnrollment, FixtureReceiptScope, FixtureRecipientId},
    workspace_message_pins::PinTarget,
};

const PREDECESSOR: [&str; 21] = [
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
    include_str!("../../../migrations/0021-workspace-message-pins.sql"),
];

fn real_v21(path: &Path) -> Store {
    let file = crate::private_profile(path).unwrap();
    let mut conn = Connection::open(file).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.pragma_update(None, "trusted_schema", false).unwrap();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    for migration in PREDECESSOR {
        tx.execute_batch(migration).unwrap();
    }
    tx.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    tx.pragma_update(None, "user_version", 21).unwrap();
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

fn version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

#[test]
fn genuine_v21_backfills_only_groups_and_keeps_prior_local_state() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("v21");
    let mut old = real_v21(&path);
    let owner = slot(1);
    let member = slot(2);
    let fixed = 6;
    let fixed_title = "  Fixed old\nGroup ";
    let fixed_roster = old.create_fixture_group(fixed, fixed_title, owner).unwrap();
    old.put_conversation(7_001, "Not an allocated group")
        .unwrap();
    let allocated = old
        .create_allocated_fixture_group("Allocated old group", owner)
        .unwrap()
        .conversation();
    change(&mut old, allocated, owner, FixtureGroupChange::Add(member));
    let allocated_roster = old.fixture_group(allocated, owner).unwrap().revision;
    let scope = poll(&mut old, allocated, owner);
    let ballot = old.fixture_poll(scope, member, 13).unwrap();
    let choice = FixtureOptionId::new(2).unwrap();
    old.cast_fixture_poll_vote(member, ballot.revision, &[choice], 14)
        .unwrap();
    let saved_ballot = old.fixture_poll(scope, member, 14).unwrap();

    const ORIGINAL_KEY: [u8; 16] = [72; 16];
    let original = || CreateLocalChat {
        request_key: ORIGINAL_KEY,
        label: "Explicit original",
    };
    let direct = old.create_local_chat(original()).unwrap().id;
    let direct_name = old.local_chat_name(direct).unwrap().unwrap();
    let LocalChatRenameOutcome::Renamed(name) = old
        .rename_local_chat(RenameLocalChat {
            expected: direct_name.version,
            label: "Explicit renamed",
        })
        .unwrap()
    else {
        panic!("prior direct name did not change");
    };
    let group_send = SendText {
        conversation: allocated,
        request_key: "v21-canceled",
        text: "vintageorchard",
        reply_to: None,
        now_ms: 15,
    };
    let canceled = old.enqueue_text(group_send).unwrap();
    let approval = old
        .prepare_queued_text_cancel(allocated, canceled)
        .unwrap()
        .unwrap();
    assert_eq!(
        old.cancel_queued_text(CancelQueuedText {
            expected: approval.version,
            now_ms: 16,
        })
        .unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    let baseline_reaction = old.local_message_reaction(allocated, canceled).unwrap();
    let ReactionOutcome::Applied(reaction) = old
        .set_local_message_reaction(baseline_reaction.version, Some(LocalReaction::Love))
        .unwrap()
    else {
        panic!("prior reaction did not settle");
    };
    let draft = old
        .save_draft(
            old.draft(allocated).unwrap().version,
            "Keep draft",
            Some(canceled),
        )
        .unwrap();
    let ReadingOutcome::Applied(reading) = old
        .save_reading_position(
            old.reading_position(allocated).unwrap().version,
            ReadingPosition::Anchor {
                message: canceled,
                offset: ReadingOffset::new(-9).unwrap(),
            },
        )
        .unwrap()
    else {
        panic!("prior reading state did not settle");
    };

    let queued = old
        .enqueue_text(SendText {
            conversation: direct,
            request_key: "v21-direct",
            text: "Confirmed old local fixture",
            now_ms: 17,
            ..group_send
        })
        .unwrap();
    let pin = old.workspace_pin(direct).unwrap().state;
    old.set_workspace_pin(pin.version, Some(queued)).unwrap();
    let before_pin = old.workspace_pin(direct).unwrap();
    assert_eq!(before_pin.state.target, PinTarget::Saved(queued));
    let lease = old.claim_next(18, 5).unwrap().unwrap();
    assert_eq!(lease.message.id, queued);
    old.finish(lease.token, Outcome::Confirmed, 19).unwrap();
    let receipt_scope = FixtureReceiptScope {
        conversation: direct,
        message: queued,
    };
    assert_eq!(
        old.enroll_receipt_roster(receipt_scope, &[FixtureRecipientId::new(1).unwrap()]),
        Ok(FixtureEnrollment::Created)
    );
    let receipts = old.fixture_receipts(receipt_scope).unwrap();
    let before_context = old.context_around(allocated, canceled, 2).unwrap();
    assert_eq!(before_context.rows[0].delivery, Delivery::CanceledLocally);
    let profile = old.profile;
    assert_eq!(version(&old.conn), 21);
    assert!(
        old.conn
            .prepare("SELECT * FROM fixture_group_info")
            .is_err()
    );
    drop(old);

    let mut upgraded = Store::open(&path).unwrap();
    assert_eq!(version(&upgraded.conn), crate::SCHEMA);
    assert_eq!(upgraded.profile, profile);
    let ids = {
        let mut select = upgraded
            .conn
            .prepare("SELECT conversation_id FROM fixture_group_info ORDER BY conversation_id")
            .unwrap();
        select
            .query_map([], |row| row.get::<_, ConversationId>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert_eq!(ids, [fixed, allocated]);
    let fixed_info = info(&upgraded, fixed, owner);
    assert_eq!(fixed_info.title, fixed_title);
    assert_eq!(fixed_info.description, None);
    let allocated_info = info(&upgraded, allocated, owner);
    assert_eq!(allocated_info.title, "Allocated old group");
    assert_eq!(allocated_info.description, None);
    let saved = applied(upgraded.set_fixture_group_info(
        owner,
        allocated_info.edit.unwrap(),
        GroupInfoPatch {
            title: GroupTitle::Set("Renamed allocated group"),
            description: GroupDescription::Set("Private note"),
        },
    ));
    let new_group = upgraded
        .create_allocated_fixture_group("Created after migration", owner)
        .unwrap()
        .conversation();
    assert_eq!(
        info(&upgraded, new_group, owner).title,
        "Created after migration"
    );
    assert_ne!(
        info(&upgraded, new_group, owner).stamp.incarnation,
        allocated_info.stamp.incarnation
    );
    drop(upgraded);

    let mut reopened = Store::open(&path).unwrap();
    assert_eq!(info(&reopened, allocated, owner), saved);
    assert_eq!(
        reopened.fixture_group(fixed, owner).unwrap().revision,
        fixed_roster
    );
    assert_eq!(
        reopened.fixture_group(allocated, owner).unwrap().revision,
        allocated_roster
    );
    assert_eq!(
        reopened.fixture_poll(scope, member, 14).unwrap(),
        saved_ballot
    );
    assert_eq!(reopened.local_chat_name(direct).unwrap().unwrap(), name);
    assert_eq!(reopened.create_local_chat(original()).unwrap(), name.chat);
    assert!(matches!(
        reopened.create_local_chat(CreateLocalChat {
            request_key: ORIGINAL_KEY,
            label: "Explicit renamed",
        }),
        Err(Error::Conflict)
    ));
    assert_eq!(reopened.enqueue_text(group_send).unwrap(), canceled);
    assert_eq!(
        reopened.context_around(allocated, canceled, 2).unwrap(),
        before_context
    );
    assert_eq!(
        reopened
            .local_message_reaction(allocated, canceled)
            .unwrap(),
        reaction
    );
    assert_eq!(reopened.draft(allocated).unwrap(), draft);
    assert_eq!(reopened.reading_position(allocated).unwrap(), reading);
    assert_eq!(reopened.fixture_receipts(receipt_scope).unwrap(), receipts);
    assert_eq!(reopened.workspace_pin(direct).unwrap(), before_pin);
    assert!(reopened.claim_next(20, 5).unwrap().is_none());
    let search = reopened
        .search_messages(SearchText {
            query: "vintageorchard",
            conversation: Some(allocated),
            before: None,
            limit: 4,
        })
        .unwrap();
    assert_eq!(
        search.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [canceled]
    );
    assert_eq!(
        reopened
            .conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
}

#[test]
fn late_trigger_name_collision_rolls_back_actual_v21_database_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("v21-collision");
    let mut old = real_v21(&path);
    let owner = slot(1);
    old.create_fixture_group(7, "Existing fixture", owner)
        .unwrap();
    old.conn
        .execute_batch(
            "CREATE TRIGGER fixture_group_info_after_insert AFTER INSERT ON fixture_groups
         BEGIN SELECT 1; END;",
        )
        .unwrap();
    drop(old);
    let file = path.join(crate::NAME);
    let before = fs::read(&file).unwrap();

    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    assert_eq!(fs::read(&file).unwrap(), before);
    let untouched = Connection::open(&file).unwrap();
    assert_eq!(version(&untouched), 21);
    assert!(
        untouched
            .prepare("SELECT * FROM fixture_group_info")
            .is_err()
    );
    let title: String = untouched
        .query_row("SELECT label FROM conversations WHERE id=7", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(title, "Existing fixture");
}
