use std::os::unix::fs::PermissionsExt;

use super::{ClosedOutboundApply::*, ClosedOutboundSlot::*, ClosedOutboundState::*, *};
use crate::{
    Message, SearchPage, SearchText, SendText,
    drafts::{Draft, EnqueueDraft},
    forward_text::{ForwardOutcome, ForwardText},
    image_message::SendImage,
    local_chat_names::RenameLocalChat,
    local_chats::CreateLocalChat,
    queued_text_edit::{EditQueuedText, EditQueuedTextOutcome},
};

fn direct(store: &mut Store, key: u8) -> ConversationId {
    store
        .create_local_chat(CreateLocalChat {
            request_key: [key; 16],
            label: "Private synthetic Direct",
        })
        .unwrap()
        .id
}

fn key(index: u64) -> String {
    format!("{:032x}:{index:016x}", 31)
}

fn draft(
    store: &mut Store,
    chat: ConversationId,
    text: &str,
    reply_to: Option<MessageId>,
) -> Draft {
    store
        .save_draft(store.draft(chat).unwrap().version, text, reply_to)
        .unwrap()
}

fn queue(
    store: &mut Store,
    chat: ConversationId,
    slot: ClosedOutboundSlot,
    quote: Option<MessageId>,
    key: &str,
    now_ms: i64,
) -> MessageId {
    let version = draft(store, chat, slot.text(), quote).version;
    store
        .enqueue_draft(EnqueueDraft {
            version,
            request_key: key,
            now_ms,
        })
        .unwrap()
}

fn raw_queue(
    store: &mut Store,
    chat: ConversationId,
    text: &str,
    key: &str,
    time: i64,
) -> MessageId {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text,
            reply_to: None,
            now_ms: time,
        })
        .unwrap()
}

fn bind(
    store: &Store,
    chat: ConversationId,
    slot: ClosedOutboundSlot,
    id: MessageId,
) -> ClosedOutboundIntent {
    let route = store.closed_outbound_route(chat).unwrap();
    store.closed_outbound_row(route, slot, id).unwrap()
}

fn status(message: MessageId, state: ClosedOutboundState) -> ClosedOutboundSnapshot {
    ClosedOutboundSnapshot { message, state }
}

fn changes(store: &Store) -> i64 {
    store
        .conn
        .query_row("SELECT total_changes()", [], |r| r.get(0))
        .unwrap()
}

#[derive(Debug, PartialEq, Eq)]
struct Protected {
    drafts: [Draft; 2],
    pages: [Vec<Message>; 2],
    search: SearchPage,
}

fn protected(store: &Store, a: ConversationId, b: ConversationId) -> Protected {
    let mut pages = [
        store.page(a, None, 4).unwrap(),
        store.page(b, None, 4).unwrap(),
    ];
    let mut search = store
        .search_messages(SearchText {
            query: "outbox",
            conversation: None,
            before: None,
            limit: 10,
        })
        .unwrap();
    // Only the outbox phase differs. Compare all other projected fields,
    // including the body/quote/order in timeline and real FTS results.
    for row in pages.iter_mut().flatten().chain(&mut search.rows) {
        row.delivery = Delivery::Queued;
    }
    Protected {
        drafts: [store.draft(a).unwrap(), store.draft(b).unwrap()],
        pages,
        search,
    }
}

#[test]
fn unknown_head_blocks_its_quoted_follower_while_independent_confirms_and_cold_read_is_inert() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("closed");
    let mut store = Store::open(&path).unwrap();
    let a = direct(&mut store, 1);
    let b = direct(&mut store, 2);
    let head = queue(&mut store, a, Head, None, &key(1), 20);
    let follower = queue(&mut store, a, Follower, Some(head), &key(2), 21);
    let independent = queue(&mut store, b, Independent, None, &key(3), 22);
    let keep_a = draft(&mut store, a, "Never rewrite the current draft", Some(head));
    let keep_b = draft(&mut store, b, "Keep this other draft", None);
    let prefs = store.conversation_preferences(a).unwrap();
    let reading = store.reading_position(a).unwrap();
    let original = protected(&store, a, b);
    assert_eq!(original.drafts, [keep_a, keep_b]);

    let ih = bind(&store, a, Head, head);
    let ifo = bind(&store, a, Follower, follower);
    let ii = bind(&store, b, Independent, independent);
    assert_eq!(ih.conversation(), a);
    assert_eq!(ifo.slot(), Follower);
    assert_eq!(ii.message(), independent);
    assert!(matches!(
        store.apply_closed_outbound(ifo),
        Err(Error::Conflict)
    ));
    for (intent, id) in [(ih, head), (ifo, follower), (ii, independent)] {
        assert_eq!(
            store.closed_outbound_status(intent).unwrap(),
            status(id, Queued)
        );
    }

    assert_eq!(
        store.apply_closed_outbound(ih).unwrap(),
        Applied(status(head, Uncertain))
    );
    assert_eq!(protected(&store, a, b), original);
    let before = changes(&store);
    assert_eq!(store.apply_closed_outbound(ifo).unwrap(), Blocked);
    assert_eq!(changes(&store), before);
    assert_eq!(protected(&store, a, b), original);
    assert_eq!(
        store.closed_outbound_status(ii).unwrap(),
        status(independent, Queued)
    );
    assert_eq!(
        store.apply_closed_outbound(ii).unwrap(),
        Applied(status(independent, FixtureAccepted))
    );
    assert_eq!(protected(&store, a, b), original);
    let old_name = store.local_chat_name(a).unwrap().unwrap();
    store
        .rename_local_chat(RenameLocalChat {
            expected: old_name.version,
            label: "Renamed same saved local Direct",
        })
        .unwrap();
    assert_eq!(store.closed_outbound_route(a).unwrap(), ih.route);
    drop(store);

    let mut cold = Store::open(&path).unwrap();
    let before = changes(&cold);
    for (intent, expected) in [
        (ih, status(head, Uncertain)),
        (ifo, status(follower, Queued)),
        (ii, status(independent, FixtureAccepted)),
    ] {
        assert_eq!(cold.closed_outbound_status(intent).unwrap(), expected);
        assert_eq!(
            bind(
                &cold,
                intent.conversation(),
                intent.slot(),
                intent.message()
            ),
            intent
        );
    }
    assert_eq!(
        cold.apply_closed_outbound(ih).unwrap(),
        AlreadyRecorded(status(head, Uncertain))
    );
    assert_eq!(
        cold.apply_closed_outbound(ii).unwrap(),
        AlreadyRecorded(status(independent, FixtureAccepted))
    );
    assert_eq!(cold.apply_closed_outbound(ifo).unwrap(), Blocked);
    assert_eq!(changes(&cold), before);
    assert_eq!(protected(&cold, a, b), original);
    assert_eq!(cold.conversation_preferences(a).unwrap(), prefs);
    assert_eq!(cold.reading_position(a).unwrap(), reading);
    let primary = cold.page(a, None, 4).unwrap();
    assert_eq!(primary.len(), 2);
    assert_eq!(primary[0].reply_to, Some(head));
    assert_eq!(primary[1].delivery, Delivery::Uncertain);
    assert_eq!(primary[0].delivery, Delivery::Queued);
    assert_eq!(
        cold.page(b, None, 4).unwrap()[0].delivery,
        Delivery::Confirmed
    );
    assert_eq!(
        original
            .search
            .rows
            .iter()
            .map(|hit| hit.id)
            .collect::<Vec<_>>(),
        [independent, follower, head]
    );
}

#[test]
fn false_provenance_including_real_plain_forward_and_png_refuses_even_with_exact_caption() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("fakes")).unwrap();
    let a = direct(&mut store, 3);
    let b = direct(&mut store, 4);
    let route = store.closed_outbound_route(a).unwrap();
    let plain = raw_queue(&mut store, a, Head.text(), &key(1), 31);
    let wrong_key = queue(&mut store, a, Head, None, "not-a-native-draft-key", 32);
    let wrong_quote = queue(&mut store, a, Follower, Some(plain), &key(3), 33);
    let source = raw_queue(&mut store, b, Head.text(), &key(4), 34);
    let forward_request = ForwardText {
        source: store.forward_source(b, source).unwrap(),
        destination: store.forward_destination(a).unwrap(),
        request_key: &key(5),
        now_ms: 35,
    };
    let ForwardOutcome::QueuedLocally { message: copied } =
        store.enqueue_forward_text(forward_request).unwrap()
    else {
        panic!("expected a fresh Forward");
    };
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[10, 64, 90, 255]).unwrap();
    }
    let png = store.stage_image(&png[..], 4096).unwrap();
    let caption = store
        .enqueue_image(SendImage {
            conversation: a,
            request_key: &key(6),
            caption: Head.text(),
            reply_to: None,
            now_ms: 36,
            image: png.id,
        })
        .unwrap();

    let original = queue(&mut store, a, Head, None, &key(7), 37);
    let reviewed = bind(&store, a, Head, original);
    for id in [plain, wrong_key, source, copied, caption] {
        assert!(store.closed_outbound_row(route, Head, id).is_err());
    }
    assert!(
        store
            .closed_outbound_row(route, Follower, wrong_quote)
            .is_err()
    );
    assert!(
        store
            .closed_outbound_row(route, Independent, original)
            .is_err()
    );
    assert!(store.closed_outbound_row(route, Head, 0).is_err());

    // The public enqueue paths cannot make a message both Draft and Forward
    // or PNG. Even a damaged database with fake Draft evidence won't bind.
    for (id, revision) in [(copied, 2), (caption, 4)] {
        store
            .conn
            .execute(
                "INSERT INTO draft_enqueues(message_id,conversation_id,draft_revision)
                 VALUES (?1,?2,?3)",
                params![id, a, revision],
            )
            .unwrap();
        assert!(matches!(
            store.closed_outbound_row(route, Head, id),
            Err(Error::MissingReference)
        ));
    }
    // Canonical re-key after attestation cannot alter the frozen request.
    store
        .conn
        .execute(
            "UPDATE messages SET request_key=?2 WHERE id=?1",
            params![original, key(8)],
        )
        .unwrap();
    assert!(matches!(
        store.closed_outbound_status(reviewed),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        store.apply_closed_outbound(reviewed),
        Err(Error::Conflict)
    ));
    assert_eq!(
        store.page(a, None, 10).unwrap()[0].delivery,
        Delivery::Queued
    );

    // Editing to a different body leaves the original body intact but
    // invalidates this attestation (the exact original key alone is not enough).
    let fresh = bind(&store, a, Head, original);
    let editable = store.editable_queued_text(a, original).unwrap().unwrap();
    assert!(matches!(
        store
            .edit_queued_text(EditQueuedText {
                expected: editable.version,
                text: "Changed before the first lease",
                now_ms: 38,
            })
            .unwrap(),
        EditQueuedTextOutcome::Applied(_)
    ));
    assert!(matches!(
        store.apply_closed_outbound(fresh),
        Err(Error::MissingReference)
    ));
}

#[test]
fn cross_profile_same_numeric_chat_and_held_physical_identity_are_distinct() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("first");
    let mut first = Store::open(&path).unwrap();
    let a = direct(&mut first, 12);
    let id = queue(&mut first, a, Head, None, &key(1), 40);
    let intent = bind(&first, a, Head, id);
    let mut other = Store::open(&root.path().join("other")).unwrap();
    let same_number = direct(&mut other, 12);
    let same_id = queue(&mut other, same_number, Head, None, &key(1), 40);
    assert_eq!((a, id), (same_number, same_id));
    assert!(matches!(
        other.apply_closed_outbound(intent),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        other.closed_outbound_status(intent),
        Err(Error::MissingReference)
    ));

    // Copy the backing database only after closing its sole owner. This
    // synthetic alias has the identical profile token/origin and numeric IDs
    // but a different held directory. Never copy a person's actual profile.
    let profile = first.profile;
    drop(first);
    let copied = root.path().join("cloned");
    std::fs::create_dir(&copied).unwrap();
    std::fs::set_permissions(&copied, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::copy(path.join(crate::NAME), copied.join(crate::NAME)).unwrap();
    let mut clone = Store::open(&copied).unwrap();
    assert_eq!(clone.profile, profile);
    assert_eq!(
        clone
            .closed_outbound_status(bind(&clone, a, Head, id))
            .unwrap(),
        status(id, Queued)
    );
    assert!(matches!(
        clone.apply_closed_outbound(intent),
        Err(Error::MissingReference)
    ));

    let mut first = Store::open(&path).unwrap();
    first
        .conn
        .execute(
            "UPDATE local_chat_creations SET request_key=?2 WHERE conversation_id=?1",
            params![a, [99_u8; 16]],
        )
        .unwrap();
    first
        .conn
        .execute("UPDATE conversations SET label='  ' WHERE id=?1", [a])
        .unwrap();
    assert!(matches!(
        first.apply_closed_outbound(intent),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        first.closed_outbound_status(intent),
        Err(Error::MissingReference)
    ));
    assert_eq!(
        first.page(a, None, 2).unwrap()[0].delivery,
        Delivery::Queued
    );
}

#[test]
fn different_global_winner_no_candidate_and_due_expiry_never_commit_a_refusal() {
    // Test the real production selector in three arrangements, each with
    // an expired lease in an unrelated chat that a normal claim would sweep.
    for (winner, older_same_chat) in [(true, false), (false, true), (false, false)] {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(&root.path().join("claims")).unwrap();
        let a = direct(&mut store, 10);
        let b = direct(&mut store, 11);
        let leased = raw_queue(&mut store, b, "An unrelated lease", "outsider-lease", 1);
        let old_lease = store.claim_next(1, 2).unwrap().unwrap();
        assert_eq!(old_lease.message.id, leased);
        let other = if winner {
            Some(raw_queue(
                &mut store,
                a,
                "Older actual winner",
                "earlier",
                2,
            ))
        } else if older_same_chat {
            Some(raw_queue(
                &mut store,
                a,
                "Not ready but blocks its chat",
                "future",
                1_000_000,
            ))
        } else {
            None
        };
        let id = queue(&mut store, a, Independent, None, &key(1), 30);
        let intent = bind(&store, a, Independent, id);
        assert!(matches!(
            store.apply_closed_outbound(intent),
            Err(Error::Conflict)
        ));
        assert_eq!(
            store.closed_outbound_status(intent).unwrap(),
            status(id, Queued)
        );
        assert_eq!(
            store.page(b, None, 2).unwrap()[0].delivery,
            Delivery::Leased
        );
        if let Some(other) = other {
            let earlier = &store.page(a, None, 3).unwrap()[1];
            assert_eq!(earlier.id, other);
            assert_eq!(earlier.delivery, Delivery::Queued);
        }

        // The untouched earlier lease still accepts the original exact token
        // at a time before its deadline. The diagnostic did not settle it.
        store
            .finish(old_lease.token, crate::Outcome::Confirmed, 2)
            .unwrap();
        if winner {
            let ordinary = store.claim_next(30, 10).unwrap().unwrap();
            assert_eq!(Some(ordinary.message.id), other);
        } else if older_same_chat {
            assert!(store.claim_next(30, 10).unwrap().is_none());
        } else {
            let ordinary = store.claim_next(30, 10).unwrap().unwrap();
            assert_eq!(ordinary.message.id, id);
        }
    }
}

#[test]
fn late_finish_failure_survives_as_lease_then_explicit_fixture_expiry_never_replays() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("finish-fault");
    let mut store = Store::open(&path).unwrap();
    let chat = direct(&mut store, 9);
    let id = queue(&mut store, chat, Independent, None, &key(1), 99);
    let intent = bind(&store, chat, Independent, id);
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_closed_fixture_confirmation BEFORE UPDATE OF phase ON outbox
             WHEN NEW.phase=4 BEGIN SELECT RAISE(ABORT, 'synthetic finish fault'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.apply_closed_outbound(intent),
        Err(Error::Sql(_))
    ));
    assert_eq!(
        store.closed_outbound_status(intent).unwrap(),
        status(id, Leased)
    );
    drop(store);
    let mut cold = Store::open(&path).unwrap();
    assert_eq!(
        cold.closed_outbound_status(intent).unwrap(),
        status(id, Leased)
    );
    assert!(matches!(
        cold.apply_closed_outbound(intent),
        Err(Error::StaleLease)
    ));
    let (_, end) = intent.row.tick().unwrap();
    // Explicitly exercise the preexisting expiry only in this one disposable
    // synthetic test DB. Status and Apply do not resolve any accepted effect.
    assert_eq!(cold.expire_leases(end).unwrap(), 1);
    assert_eq!(
        cold.closed_outbound_status(intent).unwrap(),
        status(id, Uncertain)
    );
    assert_eq!(
        cold.apply_closed_outbound(intent).unwrap(),
        AlreadyRecorded(status(id, Uncertain))
    );
    assert!(cold.claim_next(end + 1, 10).unwrap().is_none());
}

#[test]
fn native_key_shape_and_tick_bounds_are_checked() {
    assert_eq!(native_key(key(1).as_bytes()).unwrap()[23], 1);
    assert!(native_key(key(0).as_bytes()).is_none());
    assert!(native_key(b"0000000000000000000000000000000A:0000000000000001").is_none());
    assert!(native_key(b"000000000000000000000000000000aa-0000000000000001").is_none());
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("limits")).unwrap();
    let id = direct(&mut store, 13);
    let route = store.closed_outbound_route(id).unwrap();
    let message = queue(&mut store, id, Head, None, &key(1), i64::MAX);
    assert!(matches!(
        store.closed_outbound_row(route, Head, message),
        Err(Error::Invalid("closed outbox fixture time"))
    ));
}
