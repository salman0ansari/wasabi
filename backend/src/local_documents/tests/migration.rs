use super::*;

const V22: [&str; 22] = [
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
    include_str!("../../../migrations/0022-fixture-group-info.sql"),
];

fn old(path: &Path) -> Store {
    let file = crate::private_profile(path).unwrap();
    let mut conn = Connection::open(file).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.pragma_update(None, "trusted_schema", false).unwrap();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    for migration in V22 {
        tx.execute_batch(migration).unwrap();
    }
    tx.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    tx.pragma_update(None, "user_version", 22).unwrap();
    tx.commit().unwrap();
    let profile = conn
        .query_row(
            "SELECT token_scope FROM profile WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    Store {
        conn,
        profile,
        attachment_profile: None,
    }
}

fn version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
}

#[test]
fn genuine_v22_upgrades_without_changing_direct_roster_or_prior_outbox() {
    use crate::{
        group_info::{GroupDescription, GroupInfoPatch, GroupTitle},
        groups::FixtureActorId,
        message_reactions::{LocalReaction, ReactionOutcome},
    };

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("v22");
    let mut original = old(&path);
    let original_creation = || CreateLocalChat {
        request_key: [11; 16],
        label: "Original",
    };
    let chat = original.create_local_chat(original_creation()).unwrap().id;
    let title = original.local_chat_name(chat).unwrap().unwrap();
    original
        .rename_local_chat(RenameLocalChat {
            expected: title.version,
            label: "Current",
        })
        .unwrap();
    let state = original.local_chat_name(chat).unwrap().unwrap();
    let slot = FixtureActorId::new(1).unwrap();
    let group = original
        .create_allocated_fixture_group("Fixture", slot)
        .unwrap()
        .conversation();
    let group_token = original
        .fixture_group_info(group, slot)
        .unwrap()
        .edit
        .unwrap();
    original
        .set_fixture_group_info(
            slot,
            group_token,
            GroupInfoPatch {
                title: GroupTitle::Set("Group title"),
                description: GroupDescription::Set("Existing private group note"),
            },
        )
        .unwrap();
    let group_saved = original.fixture_group_info(group, slot).unwrap();
    let outgoing = original
        .enqueue_text(SendText {
            conversation: chat,
            request_key: "priorv22text",
            text: "textsince22",
            reply_to: None,
            now_ms: 3,
        })
        .unwrap();
    let reaction = original.local_message_reaction(chat, outgoing).unwrap();
    let ReactionOutcome::Applied(reaction) = original
        .set_local_message_reaction(reaction.version, Some(LocalReaction::Like))
        .unwrap()
    else {
        panic!("existing v22 local reaction didn't settle");
    };
    let before = original.context_around(chat, outgoing, 2).unwrap();
    let draft = original
        .save_draft(
            original.draft(chat).unwrap().version,
            "Existing draft",
            Some(outgoing),
        )
        .unwrap();
    assert_eq!(version(&original.conn), 22);
    assert!(
        original
            .conn
            .prepare("SELECT * FROM local_pdf_receipts")
            .is_err()
    );
    drop(original);

    let mut upgraded = Store::open(&path).unwrap();
    assert_eq!(version(&upgraded.conn), crate::SCHEMA);
    assert_eq!(counts(&upgraded), (0, 0));
    assert_eq!(
        upgraded.create_local_chat(original_creation()).unwrap(),
        state.chat
    );
    assert_eq!(upgraded.local_chat_name(chat).unwrap().unwrap(), state);
    assert_eq!(
        upgraded.fixture_group_info(group, slot).unwrap(),
        group_saved
    );
    assert_eq!(upgraded.draft(chat).unwrap(), draft);
    assert_eq!(
        upgraded.local_message_reaction(chat, outgoing).unwrap(),
        reaction
    );
    assert_eq!(upgraded.context_around(chat, outgoing, 2).unwrap(), before);
    let stamp = upgraded.pdf_chat(chat).unwrap().stamp;
    let bytes = pdf("new after upgrade");
    let saved = save(&mut upgraded, stamp, 12, &bytes);
    assert_eq!(
        upgraded.verified_pdf(saved.reference).unwrap().as_ref(),
        bytes.as_slice()
    );
    let lease = upgraded.claim_next(3, 5).unwrap().unwrap();
    assert_eq!(lease.message.id, outgoing);
    upgraded
        .finish(lease.token, crate::Outcome::Confirmed, 4)
        .unwrap();
    assert!(upgraded.claim_next(4, 5).unwrap().is_none());
    assert_eq!(
        upgraded
            .conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r
                .get::<_, i64>(
                0
            ))
            .unwrap(),
        0
    );
}

#[test]
fn late_v23_trigger_collision_leaves_exact_v22_bytes_and_version() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("old-collision");
    let mut store = old(&path);
    let chat = direct(&mut store, 1, "V22 chat");
    store.conn.execute_batch(
        "CREATE TRIGGER local_pdf_bytes_no_update BEFORE UPDATE ON messages BEGIN SELECT 1; END;",
    ).unwrap();
    drop(store);
    let file = path.join(crate::NAME);
    let before = std::fs::read(&file).unwrap();
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    assert_eq!(std::fs::read(&file).unwrap(), before);
    let raw = Connection::open(&file).unwrap();
    assert_eq!(version(&raw), 22);
    assert!(raw.prepare("SELECT * FROM local_pdf_receipts").is_err());
    let title: String = raw
        .query_row("SELECT label FROM conversations WHERE id=?1", [chat], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(title, "V22 chat");
}
