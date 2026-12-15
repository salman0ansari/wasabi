use super::*;
use crate::{
    SendText,
    image_message::{ImageReference, SendImage},
};
use rusqlite::StatementStatus;
use std::{fs, path::PathBuf};

fn profile() -> (tempfile::TempDir, PathBuf, Store) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("profile");
    let mut store = Store::open(&path).unwrap();
    for chat in [1, 2, 3] {
        store.put_conversation(chat, "Synthetic chat").unwrap();
    }
    (root, path, store)
}

fn reference(store: &Store) -> ImageReference {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[13, 80, 5, 255]).unwrap();
    writer.finish().unwrap();
    store.stage_image(&bytes[..], bytes.len() as u64).unwrap()
}

fn image(store: &mut Store, chat: ConversationId, icon: ImageReference, key: &str) -> MessageId {
    store
        .enqueue_image(SendImage {
            conversation: chat,
            image: icon.id,
            request_key: key,
            caption: "Private fixture caption",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap()
}

fn text(store: &mut Store, chat: ConversationId, key: &str) -> MessageId {
    store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: key,
            text: "Plain fixture text",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap()
}

#[test]
fn sparse_gallery_walks_exclusive_pages_and_continues_across_reopen() {
    let (_root, path, mut store) = profile();
    let icon = reference(&store);
    let oldest = image(&mut store, 1, icon, "oldest");
    for i in 0..SCAN_WINDOW + 3 {
        text(&mut store, 1, &format!("older-{i}"));
        if i % 4 == 0 {
            image(&mut store, 2, icon, &format!("other-image-{i}"));
        }
    }
    let mid = image(&mut store, 1, icon, "middle");
    let newest = image(&mut store, 1, icon, "newest");
    let first_top = text(&mut store, 1, "top-0");
    for i in 1..SCAN_WINDOW {
        text(&mut store, 1, &format!("top-{i}"));
        text(&mut store, 2, &format!("other-text-{i}"));
    }

    let first = store.image_page(1, None, 1).unwrap();
    assert!(first.rows.is_empty());
    assert_eq!(
        first.next_before,
        Some(ImageCursor::new(1, first_top).unwrap())
    );
    let foreign_cursor = store.image_page(2, None, 1).unwrap().next_before;
    assert!(foreign_cursor.is_some());
    assert!(matches!(
        store.image_page(1, foreign_cursor, 1),
        Err(Error::Invalid(_))
    ));

    let appended = image(&mut store, 1, icon, "appended-after-first-page");
    drop(store);
    let reopened = Store::open(&path).unwrap();
    let mut before = first.next_before;
    let mut images = Vec::new();
    let mut empty_pages = 0;
    loop {
        let page = reopened.image_page(1, before, 1).unwrap();
        for entry in &page.rows {
            assert_eq!(entry.image, icon);
            assert!(entry.message < before.unwrap().message());
        }
        if page.rows.is_empty() {
            empty_pages += 1;
        }
        images.extend(page.rows.into_iter().map(|entry| entry.message));
        match page.next_before {
            Some(after) => {
                assert_eq!(after.conversation(), 1);
                assert!(after.message() < before.unwrap().message());
                before = Some(after);
            }
            None => break,
        }
    }
    assert_eq!(empty_pages, 1);
    assert_eq!(images, [newest, mid, oldest]);
    let boundary = reopened
        .image_page(1, Some(ImageCursor::new(1, oldest).unwrap()), 32)
        .unwrap();
    assert!(boundary.rows.is_empty());
    assert_eq!(boundary.next_before, None);
    let fresh = reopened.image_page(1, None, 1).unwrap();
    assert_eq!(fresh.rows[0].message, appended);
    assert!(!format!("{fresh:?}").contains("Private fixture caption"));
    assert!(!format!("{fresh:?}").contains(&icon.id.to_string()));
    let other = reopened.image_page(3, None, 32).unwrap();
    assert!(other.rows.is_empty());
    assert_eq!(other.next_before, None);
}

#[test]
fn dense_gallery_cap_and_exact_tail_have_no_extra_cursor_or_duplicate() {
    let (_root, _, mut store) = profile();
    let icon = reference(&store);
    let ids: Vec<_> = (0..MAX_IMAGE_PAGE * 2)
        .map(|i| image(&mut store, 1, icon, &format!("dense-{i}")))
        .collect();
    let first = store.image_page(1, None, MAX_IMAGE_PAGE).unwrap();
    let second = store
        .image_page(1, first.next_before, MAX_IMAGE_PAGE)
        .unwrap();
    assert_eq!(first.rows.len(), MAX_IMAGE_PAGE);
    assert_eq!(second.rows.len(), MAX_IMAGE_PAGE);
    assert_eq!(
        first.next_before,
        ImageCursor::new(1, ids[MAX_IMAGE_PAGE]).ok()
    );
    assert_eq!(second.next_before, None);
    assert!(
        first
            .rows
            .iter()
            .chain(&second.rows)
            .map(|entry| entry.message)
            .eq(ids.iter().rev().copied())
    );
}

#[test]
fn gallery_scans_a_fixed_window_with_no_global_scan_or_sort() {
    let (_root, _, mut store) = profile();
    for i in 0..(SCAN_WINDOW * 4) {
        text(&mut store, 1, &format!("long-sparse-{i}"));
        text(&mut store, 2, &format!("interleaved-{i}"));
    }
    let query_plan: Vec<String> = store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {QUERY}"))
        .unwrap()
        .query_map(params![1, i64::MAX, (SCAN_WINDOW + 1) as i64], |row| {
            row.get(3)
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        query_plan.iter().any(|part| {
            part.contains("SEARCH m USING COVERING INDEX messages_conversation_timeline")
        }),
        "{query_plan:?}"
    );
    assert!(
        query_plan
            .iter()
            .any(|part| part.contains("SEARCH a USING INTEGER PRIMARY KEY")),
        "{query_plan:?}"
    );
    assert!(!query_plan.iter().any(|part| part.contains("TEMP B-TREE")));

    let mut stmt = store.conn.prepare(QUERY).unwrap();
    let page = scan(&mut stmt, 1, None, MAX_IMAGE_PAGE).unwrap();
    assert!(page.rows.is_empty() && page.next_before.is_some());
    let steps = stmt.get_status(StatementStatus::VmStep);
    eprintln!("sparse gallery SQL: {steps} VM steps, {query_plan:?}");
    assert!((1..=5000).contains(&steps), "SQLite VM steps: {steps}");
    assert_eq!(stmt.get_status(StatementStatus::FullscanStep), 0);
    assert_eq!(stmt.get_status(StatementStatus::Sort), 0);
    let next = store
        .image_page(1, page.next_before, MAX_IMAGE_PAGE)
        .unwrap();
    assert!(next.rows.is_empty());
    assert_ne!(next.next_before, page.next_before);
}

#[test]
fn gallery_never_opens_cache_and_reports_corrupt_metadata_without_affecting_other_chats() {
    let (_root, path, mut store) = profile();
    let cache = path.join("attachments-v1");
    assert!(store.image_page(1, None, 32).unwrap().rows.is_empty());
    assert!(!cache.exists());
    let icon = reference(&store);
    let first = image(&mut store, 1, icon, "subject");
    let other = image(&mut store, 2, icon, "unrelated");
    let expected = store.image_page(1, None, 32).unwrap();

    fs::rename(&cache, path.join("held-cache")).unwrap();
    fs::write(&cache, b"synthetic bad cache root").unwrap();
    assert_eq!(store.image_page(1, None, 32).unwrap(), expected);
    assert!(store.read_image(1, first).is_err());
    assert!(store.read_image(2, first).unwrap().is_none());
    assert_eq!(fs::read(&cache).unwrap(), b"synthetic bad cache root");

    assert!(ImageCursor::new(1, -1).is_err());
    for (chat, before, limit) in [(0, None, 1), (1, None, 0), (1, None, MAX_IMAGE_PAGE + 1)] {
        assert!(matches!(
            store.image_page(chat, before, limit),
            Err(Error::Invalid(_))
        ));
    }
    let cursor = ImageCursor::new(1, first + 1).unwrap();
    for (digest, kind, byte_size) in [
        ("z".repeat(64), "image/png", 32),
        ("0".repeat(2048), "image/png", 32),
        ("0".repeat(64), "image/jpeg", 32),
        ("0".repeat(64), "image/png", 0),
    ] {
        store
            .conn
            .execute_batch("PRAGMA ignore_check_constraints=ON")
            .unwrap();
        store
            .conn
            .execute("DELETE FROM message_images WHERE message_id=?1", [first])
            .unwrap();
        store.conn.execute(
            "INSERT INTO message_images (message_id,digest,kind,byte_size) VALUES (?1,?2,?3,?4)",
            params![first, digest, kind, byte_size],
        ).unwrap();
        store
            .conn
            .execute_batch("PRAGMA ignore_check_constraints=OFF")
            .unwrap();
        // No partial page or cursor on corrupt data. The caller still owns
        // the original position, and other scopes continue to work.
        assert!(matches!(
            store.image_page(1, Some(cursor), 1),
            Err(Error::Sql(_))
        ));
        assert_eq!(cursor.message(), first + 1);
        assert_eq!(store.image_page(2, None, 1).unwrap().rows[0].message, other);
    }
}
