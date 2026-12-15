use super::*;
use crate::{
    Delivery, SearchText,
    delivery_driver::{self, FixtureSink, FixtureStep, Tick},
};
use rusqlite::Connection;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::{Arc, Barrier},
    thread,
};

const MEDIA: &str = "attachments-v1";
const CAPTION: &str = "Local attachment puzzle";

fn profile() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(&root.path().join("profile")).unwrap();
    store.put_conversation(1, "Fictitious chat").unwrap();
    store.put_conversation(2, "Other fictitious chat").unwrap();
    (root, store)
}

fn png(red: u8) -> Vec<u8> {
    let mut data = Vec::new();
    let mut enc = png::Encoder::new(&mut data, 2, 1);
    enc.set_color(png::ColorType::Rgba);
    let mut row = enc.write_header().unwrap();
    row.write_image_data(&[red, 80, 5, 255, 10, 22, 140, 180])
        .unwrap();
    row.finish().unwrap();
    data
}

fn staged(store: &Store, red: u8) -> ImageReference {
    let data = png(red);
    store.stage_image(&data[..], data.len() as u64).unwrap()
}

fn image(id: AttachmentId, request_key: &str) -> SendImage<'_> {
    SendImage {
        conversation: 1,
        request_key,
        caption: CAPTION,
        reply_to: None,
        now_ms: 1,
        image: id,
    }
}

fn text(key: &str, chat: ConversationId) -> SendText<'_> {
    SendText {
        conversation: chat,
        request_key: key,
        text: CAPTION,
        reply_to: None,
        now_ms: 1,
    }
}

fn file_path(root: &Path, id: AttachmentId) -> PathBuf {
    root.join(MEDIA).join(id.to_string())
}

fn count(store: &Store, query: &str) -> i64 {
    store.conn.query_row(query, [], |r| r.get(0)).unwrap()
}

#[test]
fn text_only_open_and_absent_media_lookups_do_not_create_a_cache_directory() {
    let (root, mut store) = profile();
    let path = root.path().join("profile").join(MEDIA);
    let id = store.enqueue_text(text("ordinary-text", 1)).unwrap();
    assert!(store.page(1, None, 3).unwrap()[0].image.is_none());
    assert!(store.read_image(1, id).unwrap().is_none());
    assert!(store.read_image(2, 991).unwrap().is_none());
    let unknown: AttachmentId = "0".repeat(64).parse().unwrap();
    assert!(matches!(
        store.enqueue_image(image(unknown, "absent-data")),
        Err(Error::Attachment(attachments::Error::NotFound))
    ));
    assert!(matches!(
        store.stage_image(&png(0)[..], 0),
        Err(Error::Attachment(attachments::Error::InvalidLimit))
    ));
    assert!(!path.exists());
    assert_eq!(count(&store, "SELECT COUNT(*) FROM message_images"), 0);
}

#[test]
fn typed_image_metadata_page_search_and_context_reopen_with_exact_bytes() {
    let (root, mut store) = profile();
    let path = root.path().join("profile");
    let before = store
        .enqueue_text(SendText {
            text: "Earlier synthetic text",
            ..text("before-image", 1)
        })
        .unwrap();
    let reference = staged(&store, 204);
    assert_eq!(reference.kind, Kind::Png);
    assert_eq!(reference.byte_size, png(204).len() as u64);
    let command = SendImage {
        reply_to: Some(before),
        ..image(reference.id, "durable-picture")
    };
    let id = store.enqueue_image(command).unwrap();
    drop(store);

    let mut reopened = Store::open(&path).unwrap();
    let retry = SendImage {
        now_ms: 50,
        ..command
    };
    assert_eq!(reopened.enqueue_image(retry).unwrap(), id);
    let page = reopened.page(1, None, 10).unwrap();
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].id, id);
    assert_eq!(page[0].reply_to, Some(before));
    assert_eq!(page[0].image, Some(reference));
    assert_eq!(page[0].body, CAPTION);
    assert_eq!(page[0].delivery, Delivery::Queued);
    assert_eq!(page[0].created_ms, 1);
    assert!(page[1].image.is_none());
    assert_eq!(
        reopened.context_around(1, id, 1).unwrap().rows[1].image,
        Some(reference)
    );
    assert_eq!(
        reopened
            .search_messages(SearchText {
                query: "puzzle",
                conversation: Some(1),
                before: None,
                limit: 20,
            })
            .unwrap()
            .rows,
        vec![page[0].clone()]
    );
    assert_eq!(reopened.image_reference(1, id).unwrap(), Some(reference));
    assert_eq!(reopened.read_image(1, id).unwrap().unwrap(), png(204));
    assert!(reopened.image_reference(2, id).unwrap().is_none());
    assert!(reopened.read_image(2, id).unwrap().is_none());
    assert!(!format!("{:?}", page[0]).contains(CAPTION));
    assert!(!format!("{reference:?}").contains(&reference.id.to_string()));
}

#[test]
fn same_request_key_compares_caption_quote_conversation_digest_and_payload_type() {
    let (_root, mut store) = profile();
    let first = staged(&store, 14);
    let second = staged(&store, 241);
    let quoted = store
        .enqueue_text(text("reference-in-first-chat", 1))
        .unwrap();
    let foreign = store
        .enqueue_text(text("reference-in-other-chat", 2))
        .unwrap();
    let good = image(first.id, "image-key");
    assert!(matches!(
        store.enqueue_image(SendImage {
            reply_to: Some(foreign),
            ..good
        }),
        Err(Error::MissingReference)
    ));
    for caption in ["", "  \t", "in\0valid"] {
        assert!(matches!(
            store.enqueue_image(SendImage { caption, ..good }),
            Err(Error::Invalid(_))
        ));
    }
    let id = store.enqueue_image(good).unwrap();
    assert_eq!(store.enqueue_image(good).unwrap(), id);
    for changed in [
        SendImage {
            caption: "different caption",
            ..good
        },
        SendImage {
            image: second.id,
            ..good
        },
        SendImage {
            reply_to: Some(quoted),
            ..good
        },
        SendImage {
            conversation: 2,
            ..good
        },
    ] {
        assert!(matches!(store.enqueue_image(changed), Err(Error::Conflict)));
    }
    assert!(matches!(
        store.enqueue_text(text("image-key", 1)),
        Err(Error::Conflict)
    ));
    let text_id = store.enqueue_text(text("has-text", 1)).unwrap();
    assert!(matches!(
        store.enqueue_image(image(first.id, "has-text")),
        Err(Error::Conflict)
    ));
    assert_eq!(store.enqueue_text(text("has-text", 1)).unwrap(), text_id);
    let another = store
        .enqueue_image(image(first.id, "same-bytes-new-request"))
        .unwrap();
    assert_ne!(another, id);
    assert_eq!(store.image_reference(1, another).unwrap(), Some(first));
}

#[test]
fn image_ids_cannot_attach_from_another_profiles_cache() {
    let (_a, store_a) = profile();
    let (b, mut store_b) = profile();
    let image_a = staged(&store_a, 4);
    let command = image(image_a.id, "foreign-hash");
    assert!(matches!(
        store_b.enqueue_image(command),
        Err(Error::Attachment(attachments::Error::NotFound))
    ));
    assert!(!b.path().join("profile").join(MEDIA).exists());
    assert!(store_b.page(1, None, 3).unwrap().is_empty());

    let image_b = staged(&store_b, 4);
    assert_eq!(image_b, image_a);
    let local_id = store_b.enqueue_image(command).unwrap();
    assert_eq!(store_b.read_image(1, local_id).unwrap().unwrap(), png(4));
    assert!(store_a.page(1, None, 3).unwrap().is_empty());
}

#[test]
fn cache_root_symlink_does_not_harm_text_and_profile_handles_do_not_follow_path_replacement() {
    let (a, mut store_a) = profile();
    let (b, store_b) = profile();
    let path_a = a.path().join("profile");
    let path_b = b.path().join("profile");
    let foreign = staged(&store_b, 77);
    symlink(path_b.join(MEDIA), path_a.join(MEDIA)).unwrap();
    assert!(matches!(
        store_a.stage_image(&png(22)[..], 4096),
        Err(Error::Attachment(attachments::Error::UnsafeEntry))
    ));
    assert!(matches!(
        store_a.enqueue_image(image(foreign.id, "bad-cache")),
        Err(Error::Attachment(attachments::Error::UnsafeEntry))
    ));
    store_a
        .enqueue_text(text("still-able-to-store-text", 1))
        .unwrap();
    fs::remove_file(path_a.join(MEDIA)).unwrap();

    // This simulates a pathname changing *after* open. Test only cache
    // staging here, not SQLite operations on a renamed running profile.
    let moved = a.path().join("moved-profile");
    fs::rename(&path_a, &moved).unwrap();
    symlink(&path_b, &path_a).unwrap();
    let bound_to_a = staged(&store_a, 229);
    assert!(file_path(&moved, bound_to_a.id).exists());
    assert!(!file_path(&path_b, bound_to_a.id).exists());
}

#[test]
fn failure_at_binding_rolls_back_timeline_index_and_outbox_without_deleting_stage() {
    let (root, mut store) = profile();
    let path = root.path().join("profile");
    let reference = staged(&store, 16);
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER fixture_fail_binding BEFORE INSERT ON message_images
         BEGIN SELECT RAISE(ABORT, 'synthetic bind failure'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.enqueue_image(image(reference.id, "rolled-back")),
        Err(Error::Sql(_))
    ));
    drop(store);

    let mut reopened = Store::open(&path).unwrap();
    for table in ["messages", "outbox", "message_images", "message_fts"] {
        assert_eq!(
            count(&reopened, &format!("SELECT COUNT(*) FROM {table}")),
            0
        );
    }
    assert_eq!(fs::read(file_path(&path, reference.id)).unwrap(), png(16));
    reopened
        .conn
        .execute_batch("DROP TRIGGER fixture_fail_binding;")
        .unwrap();
    let id = reopened
        .enqueue_image(image(reference.id, "rolled-back"))
        .unwrap();
    assert_eq!(reopened.image_reference(1, id).unwrap(), Some(reference));
    assert_eq!(count(&reopened, "SELECT COUNT(*) FROM outbox"), 1);
}

#[test]
fn corrupt_or_missing_bytes_do_not_get_served_or_invalidate_exact_idempotence() {
    let (root, mut store) = profile();
    let path = root.path().join("profile");
    let reference = staged(&store, 222);
    let id = store
        .enqueue_image(image(reference.id, "immutable-message"))
        .unwrap();
    let object = file_path(&path, reference.id);
    let mut corrupted = png(222);
    corrupted[43] ^= 1;
    fs::set_permissions(&object, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&object, corrupted).unwrap();
    fs::set_permissions(&object, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(
        store.read_image(1, id),
        Err(Error::Attachment(attachments::Error::Corrupt))
    ));
    assert!(matches!(
        store.enqueue_image(image(reference.id, "fresh-with-bad-data")),
        Err(Error::Attachment(attachments::Error::Corrupt))
    ));
    fs::remove_file(object).unwrap();
    drop(store);

    let mut reopened = Store::open(&path).unwrap();
    assert_eq!(
        reopened
            .enqueue_image(image(reference.id, "immutable-message"))
            .unwrap(),
        id
    );
    assert!(matches!(
        reopened.read_image(1, id),
        Err(Error::Attachment(attachments::Error::NotFound))
    ));
    assert_eq!(reopened.image_reference(1, id).unwrap(), Some(reference));
    assert_eq!(reopened.page(1, None, 9).unwrap().len(), 1);
}

#[test]
fn image_is_never_claimed_as_text_and_holds_fifo_only_in_its_chat() {
    let (_root, mut store) = profile();
    let id = staged(&store, 8).id;
    let image = store.enqueue_image(image(id, "held-image")).unwrap();
    let blocked = store
        .enqueue_text(text("blocked-caption-follower", 1))
        .unwrap();
    let unrelated = store.enqueue_text(text("ready-other-chat", 2)).unwrap();
    let mut fixtures = FixtureSink::new(&[FixtureStep::Accept; 2]);
    assert_eq!(
        delivery_driver::tick(&mut store, &mut fixtures, 10).unwrap(),
        Tick::Settled {
            message: unrelated,
            delivery: Delivery::Confirmed,
        }
    );
    assert_eq!(
        delivery_driver::tick(&mut store, &mut fixtures, 11).unwrap(),
        Tick::Idle
    );
    assert_eq!(fixtures.remaining(), 1);
    let shown = store.page(1, None, 10).unwrap();
    assert_eq!(shown[0].id, blocked);
    assert_eq!(shown[1].id, image);
    assert!(shown.iter().all(|m| m.delivery == Delivery::Queued));
    assert!(shown[0].image.is_none());
    assert_eq!(shown[1].image.unwrap().id, id);
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM outbox WHERE phase=0 AND attempt=0"
        ),
        2
    );
}

#[test]
fn competing_connections_get_one_shared_id_or_one_cross_type_conflict() {
    let (root, store) = profile();
    let path = root.path().join("profile");
    let reference = staged(&store, 89);
    let serialized = Arc::new(Barrier::new(6));
    let ids = thread::scope(|scope| {
        let calls = (0..6)
            .map(|_| {
                let barrier = Arc::clone(&serialized);
                let path = &path;
                scope.spawn(move || {
                    let mut writer = Store::open(path).unwrap();
                    barrier.wait();
                    writer.enqueue_image(image(reference.id, "race")).unwrap()
                })
            })
            .collect::<Vec<_>>();
        calls
            .into_iter()
            .map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(ids.iter().all(|id| *id == ids[0]));
    let barrier = Barrier::new(2);
    let (first, second) = thread::scope(|s| {
        let c1 = s.spawn(|| {
            let mut writer = Store::open(&path).unwrap();
            barrier.wait();
            writer.enqueue_image(image(reference.id, "race-types"))
        });
        let c2 = s.spawn(|| {
            let mut writer = Store::open(&path).unwrap();
            barrier.wait();
            writer.enqueue_text(text("race-types", 1))
        });
        (c1.join().unwrap(), c2.join().unwrap())
    });
    assert!(matches!(
        (first, second),
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    assert_eq!(count(&store, "SELECT COUNT(*) FROM messages"), 2);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM outbox"), 2);
}

fn seed_schema_six(path: &Path) -> Connection {
    let database = crate::private_profile(path).unwrap();
    let mut old = Connection::open(&database).unwrap();
    for sql in [
        crate::INITIAL,
        crate::INBOUND,
        crate::FIXTURE_RECEIPTS,
        crate::search::MIGRATION,
        crate::inbox_state::MIGRATION,
        crate::FIXTURE_GROUPS,
    ] {
        old.execute_batch(sql).unwrap();
    }
    old.pragma_update(None, "application_id", crate::APPLICATION_ID)
        .unwrap();
    old.pragma_update(None, "user_version", 6).unwrap();
    old.execute_batch(
        "INSERT INTO conversations(id,label) VALUES(1,'Synthetic schema six');
         INSERT INTO messages(id,conversation_id,request_key,body,created_ms) VALUES (37,1,'existing','old text',1);
         INSERT INTO outbox(message_id,phase,ready_ms) VALUES(37,0,1);",
    ).unwrap();
    let tx = old.transaction().unwrap();
    crate::search::index_text(&tx, 37, 1, "old text").unwrap();
    tx.commit().unwrap();
    old
}

#[test]
fn schema_six_text_survives_upgrade_as_text_and_binding_constraints_hold() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    drop(seed_schema_six(&path));
    let mut store = Store::open(&path).unwrap();
    let page = store.page(1, None, 10).unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, 37);
    assert_eq!(page[0].body, "old text");
    assert!(page[0].image.is_none());
    assert_eq!(
        store
            .conn
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        crate::SCHEMA
    );
    let item = staged(&store, 9);
    let id = store.enqueue_image(image(item.id, "new-v7")).unwrap();
    assert!(
        store
            .conn
            .execute(
                "UPDATE message_images SET digest=?1 WHERE message_id=?2",
                params![item.id.to_string(), id]
            )
            .is_err()
    );
    assert!(
        store
            .conn
            .execute(
                "INSERT INTO message_images VALUES(999,?1,'image/png',1)",
                [item.id.to_string()]
            )
            .is_err()
    );
    assert_eq!(store.image_reference(1, id).unwrap(), Some(item));
}

#[test]
fn conflicting_schema_seven_migration_keeps_schema_six_and_its_data() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let old = seed_schema_six(&path);
    old.execute_batch(
        "CREATE TABLE message_images(older_fixture TEXT);
        INSERT INTO message_images VALUES('preserve this');",
    )
    .unwrap();
    drop(old);
    assert!(matches!(Store::open(&path), Err(Error::Sql(_))));
    let old = Connection::open(path.join(crate::NAME)).unwrap();
    assert_eq!(
        old.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        6
    );
    assert_eq!(
        old.query_row("SELECT body FROM messages WHERE id=37", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "old text"
    );
    assert_eq!(
        old.query_row("SELECT older_fixture FROM message_images", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "preserve this"
    );
    assert!(!path.join(MEDIA).exists());
}
