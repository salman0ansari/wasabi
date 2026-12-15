// Future child tests of workspace_message_pins. No registration in this bundle.
// All filesystem and SQL calls below are inert source until a later test gate.

use super::*;
use crate::{
    Delivery, InboundReceipt, InboundText, SearchText, SendText,
    groups::FixtureActorId,
    local_chat_names::{LocalChatRenameOutcome, RenameLocalChat},
    local_chats::CreateLocalChat,
    queued_text_cancel::{CancelQueuedText, CancelQueuedTextOutcome},
    queued_text_edit::{EditQueuedText, EditQueuedTextOutcome},
    reading_positions::{ReadingOffset, ReadingOutcome, ReadingPosition},
};

fn fixture() -> (tempfile::TempDir, Store) {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(&temp.path().join("pin-fixture")).unwrap();
    (temp, store)
}

fn explicit_local(store: &mut Store, key: u8, label: &str) -> ConversationId {
    store
        .create_local_chat(CreateLocalChat {
            request_key: [key; 16],
            label,
        })
        .unwrap()
        .id
}

fn send(store: &mut Store, chat: ConversationId, key: &str, text: &str) -> MessageId {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text,
            reply_to: None,
            now_ms: 7,
        })
        .unwrap()
}

fn state(store: &Store, chat: ConversationId) -> WorkspacePinState {
    store.workspace_pin(chat).unwrap().state
}

fn applied(outcome: SetWorkspacePinOutcome) -> WorkspacePinState {
    let SetWorkspacePinOutcome::Applied(state) = outcome else {
        panic!("expected user-approved marker mutation");
    };
    state
}

fn changes(store: &Store) -> i64 {
    store
        .conn
        .query_row("SELECT total_changes()", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn only_dynamically_created_local_direct_chats_have_pin_authority() {
    let (_temp, mut store) = fixture();
    store.put_conversation(1, "Bootstrap fixture").unwrap();
    store.put_conversation(8_000, "Tracked high id").unwrap();
    let group = store
        .create_allocated_fixture_group("Created local group", FixtureActorId::new(1).unwrap())
        .unwrap()
        .conversation();
    let local = explicit_local(&mut store, 1, "Created local direct");
    assert!(local > group && group > 8_000);
    for ineligible in [1, 8_000, group, local + 1] {
        assert!(matches!(
            store.workspace_pin(ineligible),
            Err(Error::MissingReference)
        ));
    }

    let row = send(&mut store, local, "dynamic", "Pinned note");
    let first = state(&store, local);
    let pinned = applied(store.set_workspace_pin(first.version, Some(row)).unwrap());
    let before_name = store.local_chat_name(local).unwrap().unwrap();
    assert!(matches!(
        store
            .rename_local_chat(RenameLocalChat {
                expected: before_name.version,
                label: "Renamed direct",
            })
            .unwrap(),
        LocalChatRenameOutcome::Renamed(_)
    ));
    let after = store.workspace_pin(local).unwrap();
    assert_eq!(after.state, pinned);
    assert_eq!(after.summary.as_deref(), Some("Pinned note"));
    assert!(matches!(
        store.reveal_workspace_pin(pinned.version).unwrap(),
        WorkspacePinReveal::Exact { .. }
    ));

    // Untrusted fixture mutation: authority is checked again rather than
    // trusting a previous UI menu or the fact this is an allocated ID.
    store
        .conn
        .execute(
            "UPDATE conversations SET label=' noncanonical ' WHERE id=?1",
            [local],
        )
        .unwrap();
    assert!(matches!(store.workspace_pin(local), Err(Error::Invalid(_))));
    assert!(matches!(
        store.set_workspace_pin(pinned.version, None),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn old_origin_and_another_profile_cannot_reuse_the_same_numeric_chat() {
    let (temp, mut store) = fixture();
    let original = explicit_local(&mut store, 3, "Prior origin");
    let prior = state(&store, original);
    assert_eq!(prior.target, PinTarget::None);

    // There is deliberately no product chat-delete path. Simulate a prior
    // origin disappearing only in an isolated fixture, respecting FK order
    // after disabling the explicit old-name deletion guard in this fixture.
    store
        .conn
        .execute_batch("DROP TRIGGER local_chat_name_origin_no_delete")
        .unwrap();
    store
        .conn
        .execute(
            "DELETE FROM local_chat_names WHERE conversation_id=?1",
            [original],
        )
        .unwrap();
    store
        .conn
        .execute(
            "DELETE FROM local_chat_creations WHERE conversation_id=?1",
            [original],
        )
        .unwrap();
    store
        .conn
        .execute("DELETE FROM conversations WHERE id=?1", [original])
        .unwrap();
    let replacement = explicit_local(&mut store, 4, "Replacement origin");
    assert_eq!(replacement, original);
    let current = state(&store, replacement);
    assert_eq!(prior.version.revision, current.version.revision);
    assert_eq!(prior.version.compare(current.version), None);
    let rejects_prior_origin = |store: &mut Store| {
        assert!(matches!(
            store.set_workspace_pin(prior.version, None),
            Err(Error::Invalid("workspace message-pin owner changed"))
        ));
        assert!(matches!(
            store.reveal_workspace_pin(prior.version),
            Err(Error::Invalid("workspace message-pin owner changed"))
        ));
    };
    rejects_prior_origin(&mut store);
    // Poison each independent part of replacement state in turn. The new
    // owner sees invalid data, but an old origin fails before either read.
    for (poison, restore) in [
        (
            "UPDATE conversations SET label=' malformed ' WHERE id=?1",
            "UPDATE conversations SET label='Replacement origin' WHERE id=?1",
        ),
        (
            "INSERT INTO workspace_message_pins(conversation_id,message_id,revision) VALUES(?1,NULL,0)",
            "DELETE FROM workspace_message_pins WHERE conversation_id=?1",
        ),
    ] {
        store
            .conn
            .pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        store.conn.execute(poison, [replacement]).unwrap();
        store
            .conn
            .pragma_update(None, "ignore_check_constraints", false)
            .unwrap();
        assert!(matches!(
            store.workspace_pin(replacement),
            Err(Error::Invalid(_))
        ));
        rejects_prior_origin(&mut store);
        store.conn.execute(restore, [replacement]).unwrap();
    }
    assert_eq!(state(&store, replacement), current);

    let mut other = Store::open(&temp.path().join("private-other")).unwrap();
    assert_eq!(
        explicit_local(&mut other, 4, "Same key in different profile"),
        replacement
    );
    let alias = state(&other, replacement);
    assert_eq!(current.version.compare(alias.version), None);
    assert!(matches!(
        other.set_workspace_pin(current.version, None),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        other.reveal_workspace_pin(current.version),
        Err(Error::Invalid(_))
    ));
    assert_eq!(state(&other, replacement), alias);
}

#[test]
fn replacement_stale_clear_and_retained_empty_revision_are_exact() {
    let (temp, mut store) = fixture();
    let chat = explicit_local(&mut store, 5, "First direct");
    let other_chat = explicit_local(&mut store, 6, "Second direct");
    let a = send(&mut store, chat, "first", "First candidate");
    let b = send(&mut store, chat, "second", "Replacement candidate");
    let off_scope = send(&mut store, other_chat, "foreign-target", "Unrelated body");
    let empty = state(&store, chat);
    assert_eq!(
        store.set_workspace_pin(empty.version, None).unwrap(),
        SetWorkspacePinOutcome::Unchanged(empty)
    );
    let first = applied(store.set_workspace_pin(empty.version, Some(a)).unwrap());
    assert_eq!(first.target, PinTarget::Saved(a));
    assert!(matches!(
        store.set_workspace_pin(first.version, Some(off_scope)),
        Err(Error::MissingReference)
    ));
    assert_eq!(state(&store, chat), first);
    assert_eq!(state(&store, other_chat).target, PinTarget::None);

    let mut second_handle = Store::open(&temp.path().join("pin-fixture")).unwrap();
    let replaced = applied(
        second_handle
            .set_workspace_pin(first.version, Some(b))
            .unwrap(),
    );
    assert_eq!(
        first.version.compare(replaced.version),
        Some(Ordering::Less)
    );
    assert_eq!(
        store.set_workspace_pin(first.version, Some(b)).unwrap(),
        SetWorkspacePinOutcome::Stale(replaced)
    );
    assert_eq!(
        store.reveal_workspace_pin(first.version).unwrap(),
        WorkspacePinReveal::Stale(replaced)
    );
    assert_eq!(
        store.set_workspace_pin(replaced.version, Some(b)).unwrap(),
        SetWorkspacePinOutcome::Unchanged(replaced)
    );
    let clear = applied(store.set_workspace_pin(replaced.version, None).unwrap());
    assert_eq!(clear.target, PinTarget::None);
    assert!(clear.version.revision > replaced.version.revision);
    let retained = store
        .conn
        .query_row(
            "SELECT message_id,revision FROM workspace_message_pins WHERE conversation_id=?1",
            [chat],
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, i64>(1)?)),
        )
        .unwrap();
    assert_eq!(retained, (None, clear.version.revision));
    assert_eq!(
        second_handle
            .set_workspace_pin(empty.version, None)
            .unwrap(),
        SetWorkspacePinOutcome::Stale(clear)
    );
    let repinned = applied(
        second_handle
            .set_workspace_pin(clear.version, Some(a))
            .unwrap(),
    );
    assert_eq!(repinned.target, first.target);
    assert_eq!(
        store.reveal_workspace_pin(first.version).unwrap(),
        WorkspacePinReveal::Stale(repinned)
    );
}

#[test]
fn none_is_not_detached_and_reads_keep_dangling_revision_without_a_nearby_target() {
    let (_temp, mut store) = fixture();
    let chat = explicit_local(&mut store, 7, "Detached test");
    let id = send(&mut store, chat, "will-detach", "Do not redisplay");
    let nearby = send(&mut store, chat, "still-there", "Unrelated neighbor");
    let empty = store.workspace_pin(chat).unwrap();
    assert_eq!(empty.state.target, PinTarget::None);
    assert_eq!(empty.summary, None);
    assert_eq!(
        store.reveal_workspace_pin(empty.state.version).unwrap(),
        WorkspacePinReveal::Unavailable(empty.state)
    );

    let pinned = applied(
        store
            .set_workspace_pin(empty.state.version, Some(id))
            .unwrap(),
    );
    store
        .conn
        .execute("DELETE FROM outbox WHERE message_id=?1", [id])
        .unwrap();
    let old = changes(&store);
    let detached = store.workspace_pin(chat).unwrap();
    assert_eq!(detached.state.target, PinTarget::Unavailable);
    assert_eq!(detached.state.version, pinned.version);
    assert_eq!(detached.summary, None);
    assert_eq!(
        store.reveal_workspace_pin(pinned.version).unwrap(),
        WorkspacePinReveal::Unavailable(detached.state)
    );
    assert_eq!(changes(&store), old);
    assert!(matches!(
        store.set_workspace_pin(pinned.version, Some(id)),
        Err(Error::MissingReference)
    ));

    // The absence of a message FK is intentional; deleting the unreferenced
    // source cannot delete the independent marker or shift the anchor.
    store
        .conn
        .execute("DELETE FROM messages WHERE id=?1", [id])
        .unwrap();
    assert_eq!(store.workspace_pin(chat).unwrap(), detached);
    assert_eq!(
        store.context_around(chat, nearby, 0).unwrap().anchor,
        nearby
    );
    let clear = applied(
        store
            .set_workspace_pin(detached.state.version, None)
            .unwrap(),
    );
    assert_eq!(clear.target, PinTarget::None);
    assert_eq!(pinned.version.compare(clear.version), Some(Ordering::Less));
    assert_eq!(
        store.reveal_workspace_pin(pinned.version).unwrap(),
        WorkspacePinReveal::Stale(clear)
    );
}

#[test]
fn valid_canceled_edited_text_pin_preserves_outbox_draft_star_index_and_reading() {
    let (_temp, mut store) = fixture();
    let chat = explicit_local(&mut store, 8, "Canceled local history");
    let id = send(&mut store, chat, "original", "pinoriginal");
    let following = send(&mut store, chat, "following", "queued after pin");
    let revision = store
        .editable_queued_text(chat, id)
        .unwrap()
        .unwrap()
        .version;
    assert!(matches!(
        store
            .edit_queued_text(EditQueuedText {
                expected: revision,
                text: "pinrevised",
                now_ms: 8
            })
            .unwrap(),
        EditQueuedTextOutcome::Applied(_)
    ));
    let candidate = store.prepare_queued_text_cancel(chat, id).unwrap().unwrap();
    assert_eq!(
        store
            .cancel_queued_text(CancelQueuedText {
                expected: candidate.version,
                now_ms: 9
            })
            .unwrap(),
        CancelQueuedTextOutcome::CanceledLocally
    );
    let star = store.message_star(chat, id).unwrap();
    store.set_message_star(star.version, true).unwrap();
    let star = store.message_star(chat, id).unwrap();
    let draft = store
        .save_draft(
            store.draft(chat).unwrap().version,
            "Unsent quoted local draft",
            Some(id),
        )
        .unwrap();
    let before = store.reading_position(chat).unwrap();
    let ReadingOutcome::Applied(reading) = store
        .save_reading_position(
            before.version,
            ReadingPosition::Anchor {
                message: id,
                offset: ReadingOffset::new(-19).unwrap(),
            },
        )
        .unwrap()
    else {
        panic!("fixture reading position not saved");
    };
    let prefs = store.conversation_preferences(chat).unwrap();
    let raw = |store: &Store| {
        store
            .conn
            .query_row(
                "SELECT phase,attempt,ready_ms,canceled_local_ms FROM outbox WHERE message_id=?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                    ))
                },
            )
            .unwrap()
    };
    let raw_before = raw(&store);
    let no_pin = state(&store, chat);
    let pinned = applied(store.set_workspace_pin(no_pin.version, Some(id)).unwrap());
    let after_mutation = changes(&store);
    assert_eq!(
        store.workspace_pin(chat).unwrap().summary.as_deref(),
        Some("pinrevised")
    );
    let WorkspacePinReveal::Exact { state, context } =
        store.reveal_workspace_pin(pinned.version).unwrap()
    else {
        panic!("valid local cancel still has an exact saved row");
    };
    assert_eq!(state, pinned);
    let row = context.rows.iter().find(|row| row.id == id).unwrap();
    assert_eq!(row.delivery, Delivery::CanceledLocally);
    assert!(row.edited_locally);
    assert_eq!(row.body, "pinrevised");
    assert_eq!(changes(&store), after_mutation);
    assert_eq!(raw(&store), raw_before);
    assert_eq!(store.message_star(chat, id).unwrap(), star);
    assert_eq!(store.draft(chat).unwrap(), draft);
    assert_eq!(store.reading_position(chat).unwrap(), reading);
    assert_eq!(store.conversation_preferences(chat).unwrap(), prefs);
    let search = store
        .search_messages(SearchText {
            query: "pinrevised",
            conversation: Some(chat),
            before: None,
            limit: 5,
        })
        .unwrap();
    assert_eq!(
        search.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
        [id]
    );
    assert_eq!(
        store.claim_next(10, 5).unwrap().unwrap().message.id,
        following
    );
}

#[test]
fn bounded_exact_reveal_returns_scoped_sorted_rows_without_writes_or_unread_changes() {
    let (_temp, mut store) = fixture();
    let chat = explicit_local(&mut store, 9, "Exact reveal");
    let other = explicit_local(&mut store, 10, "Interleaved other chat");
    let mut rows = Vec::new();
    for n in 0..27 {
        let body = if n == 13 {
            format!("Pinned\n{}", "🙂".repeat(64))
        } else {
            format!("Saved row {n}")
        };
        rows.push(send(&mut store, chat, &format!("ours-{n}"), &body));
        send(&mut store, other, &format!("other-{n}"), "Other chat row");
    }
    let InboundReceipt::Applied(_) = store
        .ingest_text(InboundText {
            stream_key: "pin-fixture-in",
            event_key: "pin-fixture-unread",
            sequence: 1,
            conversation: chat,
            text: "Keep unread",
            reply_to: None,
            created_ms: 11,
        })
        .unwrap()
    else {
        panic!("expected fixture unread event");
    };
    let prefs = store.conversation_summary(chat).unwrap();
    assert_eq!(prefs.unread, 1);
    let reading = store.reading_position(chat).unwrap();
    let empty = state(&store, chat);
    let selected = applied(
        store
            .set_workspace_pin(empty.version, Some(rows[13]))
            .unwrap(),
    );
    let before = changes(&store);
    let banner = store.workspace_pin(chat).unwrap();
    let snippet = banner.summary.unwrap();
    assert!(snippet.len() <= 160);
    assert!(snippet.starts_with("Pinned "));
    assert!(snippet.ends_with('…'));
    assert!(!snippet.contains('\n'));
    let WorkspacePinReveal::Exact { state, context } =
        store.reveal_workspace_pin(selected.version).unwrap()
    else {
        panic!("expected exact bounded message context");
    };
    assert_eq!(state, selected);
    assert_eq!(context.anchor, rows[13]);
    assert_eq!(context.rows.len(), 17);
    assert!(context.rows.iter().all(|row| row.conversation == chat));
    assert_eq!(
        context
            .rows
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>()
            .as_slice(),
        &rows[5..22]
    );
    assert_eq!(store.conversation_summary(chat).unwrap(), prefs);
    assert_eq!(store.reading_position(chat).unwrap(), reading);
    assert_eq!(changes(&store), before);
}

mod migration;
