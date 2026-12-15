use std::{
    io::{Seek, SeekFrom, Write},
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, SystemTime},
};

use super::*;
use crate::{
    SearchText, SendText,
    application::{Error as AppError, LocalApplication},
    inbox_state::Change,
    local_chat_names::RenameLocalChat,
    local_chats::CreateLocalChat,
};

mod migration;

fn pdf(note: &str) -> Vec<u8> {
    // Tiny real single-page PDF fixture, with byte-correct xref/trailer.
    let mut data = format!("%PDF-1.4\n% {note}\n").into_bytes();
    let mut locations = Vec::new();
    for (i, body) in [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 12 12] >>",
    ]
    .into_iter()
    .enumerate()
    {
        locations.push(data.len());
        write!(data, "{} 0 obj\n{body}\nendobj\n", i + 1).unwrap();
    }
    let xref = data.len();
    data.extend_from_slice(b"xref\n0 4\n0000000000 65535 f \n");
    for at in locations {
        writeln!(data, "{at:010} 00000 n ").unwrap();
    }
    write!(
        data,
        "trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    )
    .unwrap();
    data
}

fn file(bytes: &[u8]) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(bytes).unwrap();
    file
}

fn proof(file: &File) -> Result<PdfFileProof> {
    let meta = file.metadata()?;
    PdfFileProof::new(
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
    )
}

fn prepare(store: &Store, stamp: DocumentChatStamp, bytes: &[u8]) -> Result<PreparedPdf> {
    let input = file(bytes);
    let held = input.as_file().try_clone()?;
    let observed = proof(&held)?;
    store.prepare_pdf(stamp, held, observed)
}

fn prepare_app(
    app: &LocalApplication,
    stamp: DocumentChatStamp,
    bytes: &[u8],
) -> std::result::Result<PreparedPdf, AppError> {
    let input = file(bytes);
    let held = input.as_file().try_clone().map_err(Error::from)?;
    let observed = proof(&held)?;
    app.prepare_pdf(stamp, held, observed)?.wait()
}

fn direct(store: &mut Store, key: u8, label: &str) -> ConversationId {
    store
        .create_local_chat(CreateLocalChat {
            request_key: [key; 16],
            label,
        })
        .unwrap()
        .id
}

fn open(temp: &Path, name: &str) -> Store {
    Store::open(&temp.join(name)).unwrap()
}

fn counts(store: &Store) -> (i64, i64) {
    store.conn.query_row(
        "SELECT (SELECT count(*) FROM local_pdf_receipts),(SELECT count(*) FROM local_pdf_bytes)",
        [], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap()
}

fn save(store: &mut Store, stamp: DocumentChatStamp, key: u8, bytes: &[u8]) -> SavedDocument {
    let prepared = prepare(store, stamp, bytes).unwrap();
    let intent = prepared.save_intent([key; 16], 42).unwrap();
    let PdfSaveOutcome::Saved(saved) = store.save_pdf(prepared, intent).unwrap() else {
        panic!("fresh PDF did not commit");
    };
    saved
}

#[test]
fn exact_save_is_separate_write_and_cold_byte_verification_reports_real_corruption() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = open(temp.path(), "profile");
    let chat = direct(&mut store, 1, "Explicit chat");
    let text = store
        .enqueue_text(SendText {
            conversation: chat,
            request_key: "unchanged-operation",
            text: "knownseedtext",
            reply_to: None,
            now_ms: 2,
        })
        .unwrap();
    let metadata = store.conversation_summary(chat).unwrap();
    let draft = store
        .save_draft(
            store.draft(chat).unwrap().version,
            "Keep my draft",
            Some(text),
        )
        .unwrap();
    let context = store.context_around(chat, text, 1).unwrap();
    let chat_state = store.pdf_chat(chat).unwrap();
    let bytes = pdf("one");
    let prepared = prepare(&store, chat_state.stamp, &bytes).unwrap();
    assert_eq!(prepared.byte_size(), bytes.len() as u64);
    assert_eq!(counts(&store), (0, 0));
    let cmd = prepared.save_intent([45; 16], 99).unwrap();
    assert_eq!(store.pdf_receipt(cmd).unwrap(), PdfReceipt::Missing);
    let PdfSaveOutcome::Saved(saved) = store.save_pdf(prepared, cmd).unwrap() else {
        panic!("first save not committed");
    };
    assert_eq!(saved.id.get(), 1);
    assert_eq!(saved.saved_ms, 99);
    assert_eq!(saved.byte_size, bytes.len() as u64);
    assert_eq!(store.pdf_receipt(cmd).unwrap(), PdfReceipt::Stored(saved));
    let repeated = prepare(&store, chat_state.stamp, &bytes).unwrap();
    assert_eq!(
        store.save_pdf(repeated, cmd).unwrap(),
        PdfSaveOutcome::AlreadyStored(saved)
    );
    let changed_time = prepare(&store, chat_state.stamp, &bytes).unwrap();
    let changed = changed_time.save_intent([45; 16], 100).unwrap();
    assert!(matches!(store.pdf_receipt(changed), Err(Error::Conflict)));
    assert!(matches!(
        store.save_pdf(changed_time, changed),
        Err(Error::Conflict)
    ));
    assert_eq!(counts(&store), (1, 1));
    drop(store);

    let reopened = open(temp.path(), "profile");
    let stamp = reopened.pdf_chat(chat).unwrap().stamp;
    assert_eq!(reopened.pdf_page(stamp, None, 3).unwrap().rows, [saved]);
    assert_eq!(
        reopened.pdf_receipt(cmd).unwrap(),
        PdfReceipt::Stored(saved)
    );
    assert_eq!(
        reopened.verified_pdf(saved.reference).unwrap().as_ref(),
        bytes.as_slice()
    );
    assert_eq!(reopened.conversation_summary(chat).unwrap(), metadata);
    assert_eq!(reopened.draft(chat).unwrap(), draft);
    assert_eq!(reopened.context_around(chat, text, 1).unwrap(), context);
    assert_eq!(
        reopened
            .search_messages(SearchText {
                query: "knownseedtext",
                conversation: Some(chat),
                before: None,
                limit: 8,
            })
            .unwrap()
            .rows
            .len(),
        1
    );
    assert!(
        reopened
            .search_messages(SearchText {
                query: "PDF",
                conversation: Some(chat),
                before: None,
                limit: 8,
            })
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(!temp.path().join("profile/attachments-v1").exists());

    // Simulate same-size damage outside supported mutations. A metadata
    // receipt stays stored; cold verification cannot return different bytes.
    reopened
        .conn
        .execute_batch("DROP TRIGGER local_pdf_bytes_no_update")
        .unwrap();
    let wrong = pdf("two");
    assert_eq!(bytes.len(), wrong.len());
    reopened
        .conn
        .execute(
            "UPDATE local_pdf_bytes SET data=?2 WHERE document_id=?1",
            params![saved.id.get(), wrong],
        )
        .unwrap();
    assert_eq!(
        reopened.pdf_receipt(cmd).unwrap(),
        PdfReceipt::Stored(saved)
    );
    assert!(matches!(
        reopened.verified_pdf(saved.reference),
        Err(Error::Invalid("stored local PDF bytes"))
    ));
}

#[test]
fn cursor_owner_direct_incarnation_and_rename_archive_epochs_are_exact() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = open(temp.path(), "first");
    let chat = direct(&mut store, 10, "Original");
    let other = direct(&mut store, 11, "Other chat");
    let plain = 7;
    store.put_conversation(plain, "Tracked only").unwrap();
    let owner = crate::groups::FixtureActorId::new(1).unwrap();
    let group = store
        .create_allocated_fixture_group("Synthetic group", owner)
        .unwrap()
        .conversation();
    for unavailable in [plain, group, i64::MAX] {
        assert!(matches!(
            store.pdf_chat(unavailable),
            Err(Error::MissingReference)
        ));
    }
    let bytes = pdf("page");
    let stamp = store.pdf_chat(chat).unwrap().stamp;
    let other_stamp = store.pdf_chat(other).unwrap().stamp;
    let old = save(&mut store, stamp, 1, &bytes);
    let _other_pdf = save(&mut store, other_stamp, 2, &bytes);
    let newer = save(&mut store, stamp, 3, &bytes);
    let latest = save(&mut store, stamp, 4, &bytes);
    let page = store.pdf_page(stamp, None, 1).unwrap();
    assert_eq!(page.rows, [latest]);
    assert!(matches!(
        store.pdf_page(other_stamp, page.next, 3),
        Err(Error::Invalid("local PDF page scope or limit"))
    ));
    let second = store.pdf_page(stamp, page.next, 4).unwrap();
    assert_eq!(second.rows, [newer, old]);
    assert!(second.next.is_none());

    let mut foreign = open(temp.path(), "foreign");
    let alias = direct(&mut foreign, 10, "Original");
    assert_eq!(alias, chat);
    let foreign_stamp = foreign.pdf_chat(alias).unwrap().stamp;
    let prepared = prepare(&store, stamp, &bytes).unwrap();
    let tagged = prepared.save_intent([7; 16], 41).unwrap();
    assert!(matches!(
        foreign.pdf_receipt(tagged),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        foreign.save_pdf(prepared, tagged),
        Err(Error::MissingReference)
    ));
    assert!(matches!(
        foreign.pdf_page(foreign_stamp, page.next, 2),
        Err(Error::Invalid(_))
    ));
    assert_eq!(counts(&foreign), (0, 0));

    let prepared = prepare(&store, stamp, &bytes).unwrap();
    let intent = prepared.save_intent([8; 16], 42).unwrap();
    for label in ["Changed", "Original"] {
        let title = store.local_chat_name(chat).unwrap().unwrap();
        store
            .rename_local_chat(RenameLocalChat {
                expected: title.version,
                label,
            })
            .unwrap();
    }
    assert!(matches!(
        store.save_pdf(prepared, intent),
        Err(Error::Conflict)
    ));
    assert_eq!(store.pdf_receipt(intent).unwrap(), PdfReceipt::Missing);
    assert!(matches!(
        store.verified_pdf(latest.reference),
        Err(Error::Conflict)
    ));
    let fresh = store.pdf_chat(chat).unwrap().stamp;
    let archive_pending = prepare(&store, fresh, &bytes).unwrap();
    let archive_intent = archive_pending.save_intent([9; 16], 48).unwrap();
    let archived = store
        .update_conversation(chat, 0, Change::Archive(true))
        .unwrap();
    assert!(matches!(store.pdf_chat(chat), Err(Error::MissingReference)));
    assert!(matches!(
        store.pdf_page(fresh, None, 3),
        Err(Error::MissingReference)
    ));
    store
        .update_conversation(chat, archived.revision, Change::Archive(false))
        .unwrap();
    assert!(matches!(
        store.save_pdf(archive_pending, archive_intent),
        Err(Error::Conflict)
    ));
    assert_eq!(
        store.pdf_receipt(archive_intent).unwrap(),
        PdfReceipt::Missing
    );
    let refreshed = store.pdf_chat(chat).unwrap().stamp;
    let current = store.pdf_page(refreshed, None, 3).unwrap();
    assert_eq!(
        current.rows.iter().map(|doc| doc.id).collect::<Vec<_>>(),
        [latest.id, newer.id, old.id]
    );
    assert_eq!(counts(&store), (4, 4));
}

#[test]
fn malformed_input_fault_and_storage_budgets_never_leave_half_receipts() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = open(temp.path(), "quota");
    let chat = direct(&mut store, 1, "Direct");
    let stamp = store.pdf_chat(chat).unwrap().stamp;
    let bytes = pdf("stable");
    assert!(format::envelope(&bytes));
    let mut prefixed = b"unsupported prefix".to_vec();
    prefixed.extend_from_slice(&bytes);
    let mut false_offset = bytes.clone();
    let suffix = b"startxref\n";
    let start = false_offset
        .windows(suffix.len())
        .rposition(|part| part == suffix)
        .unwrap()
        + suffix.len();
    false_offset[start] = b'9';
    for wrong in [
        b"not PDF".as_slice(),
        &prefixed,
        &false_offset,
        &bytes[..bytes.len() - 4],
    ] {
        assert!(matches!(
            prepare(&store, stamp, wrong),
            Err(Error::Invalid(_))
        ));
    }
    assert!(matches!(
        PdfFileProof::new(0, 0, MAX_PDF_BYTES as u64 + 1, 0, 0),
        Err(Error::Invalid("local PDF file proof or size"))
    ));
    assert_eq!(counts(&store), (0, 0));

    store
        .conn
        .execute_batch(
            "CREATE TRIGGER fail_pdf_payload BEFORE INSERT ON local_pdf_bytes
         BEGIN SELECT RAISE(ABORT, 'synthetic second-half fault'); END;",
        )
        .unwrap();
    let prepared = prepare(&store, stamp, &bytes).unwrap();
    let cmd = prepared.save_intent([1; 16], 12).unwrap();
    assert!(matches!(store.save_pdf(prepared, cmd), Err(Error::Sql(_))));
    assert_eq!(store.pdf_receipt(cmd).unwrap(), PdfReceipt::Missing);
    assert_eq!(counts(&store), (0, 0));
    store
        .conn
        .execute_batch("DROP TRIGGER fail_pdf_payload")
        .unwrap();

    // Request-size and count limits are independent. Exercise the large
    // logical byte boundary without creating >128 MiB of test fixture files.
    assert!(check_quota(&store.conn, MAX_PDF_TOTAL_BYTES).is_ok());
    assert!(matches!(
        check_quota(&store.conn, MAX_PDF_TOTAL_BYTES + 1),
        Err(Error::Invalid("local PDF storage limit"))
    ));
    let first = save(&mut store, stamp, 1, &bytes);
    assert!(check_quota(&store.conn, MAX_PDF_TOTAL_BYTES - first.byte_size).is_ok());
    assert!(matches!(
        check_quota(&store.conn, MAX_PDF_TOTAL_BYTES - first.byte_size + 1),
        Err(Error::Invalid("local PDF storage limit"))
    ));
    for key in 2..=MAX_PDF_RECORDS as u8 {
        save(&mut store, stamp, key, &bytes);
    }
    let beyond = prepare(&store, stamp, &bytes).unwrap();
    let key = beyond.save_intent([65; 16], 42).unwrap();
    assert!(matches!(
        store.save_pdf(beyond, key),
        Err(Error::Invalid("local PDF storage limit"))
    ));
    let replay = prepare(&store, stamp, &bytes).unwrap();
    let key = replay.save_intent([1; 16], 42).unwrap();
    assert_eq!(
        store.save_pdf(replay, key).unwrap(),
        PdfSaveOutcome::AlreadyStored(first)
    );
    assert_eq!(
        counts(&store),
        (MAX_PDF_RECORDS as i64, MAX_PDF_RECORDS as i64)
    );
}

#[test]
fn media_actor_retains_single_prepared_slot_and_ordered_receipt_after_lost_ack() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("actor");
    let app = LocalApplication::start(path.clone()).unwrap();
    let same_profile_other_worker = LocalApplication::start(path.clone()).unwrap();
    let chat = app
        .create_local_chat(CreateLocalChat {
            request_key: [10; 16],
            label: "Actor Direct",
        })
        .unwrap()
        .wait()
        .unwrap()
        .id;
    let stamp = app.pdf_chat(chat).unwrap().wait().unwrap().stamp;
    let bytes = pdf("actor");
    let prepared = prepare_app(&app, stamp, &bytes).unwrap();
    assert!(matches!(
        prepare_app(&app, stamp, &bytes),
        Err(AppError::ImageBusy)
    ));
    let frozen = prepared.save_intent([11; 16], 49).unwrap();
    assert!(matches!(
        same_profile_other_worker.save_pdf(prepared, frozen),
        Err(AppError::Local(Error::MissingReference))
    ));
    assert_eq!(
        app.pdf_receipt(frozen).unwrap().wait().unwrap(),
        PdfReceipt::Missing
    );

    let prepared = prepare_app(&app, stamp, &bytes).unwrap();
    drop(app.save_pdf(prepared, frozen).unwrap());
    let PdfReceipt::Stored(saved) = app.pdf_receipt(frozen).unwrap().wait().unwrap() else {
        panic!("accepted Save did not appear on the ordered actor");
    };
    app.verify_pdf(saved.reference).unwrap().wait().unwrap();
    app.close().unwrap();
    same_profile_other_worker.close().unwrap();

    let cold = LocalApplication::start(path).unwrap();
    assert_eq!(
        cold.pdf_receipt(frozen).unwrap().wait().unwrap(),
        PdfReceipt::Stored(saved)
    );
    let now = cold.pdf_chat(chat).unwrap().wait().unwrap().stamp;
    assert_eq!(
        cold.pdf_page(now, None, 15).unwrap().wait().unwrap().rows,
        [saved]
    );
    cold.verify_pdf(saved.reference).unwrap().wait().unwrap();
    cold.close().unwrap();
}

#[test]
fn same_inode_same_length_modified_after_opener_proof_is_refused_before_store() {
    let temp = tempfile::tempdir().unwrap();
    let app = LocalApplication::start(temp.path().join("custody")).unwrap();
    let chat = app
        .create_local_chat(CreateLocalChat {
            request_key: [20; 16],
            label: "Custody",
        })
        .unwrap()
        .wait()
        .unwrap()
        .id;
    let stamp = app.pdf_chat(chat).unwrap().wait().unwrap().stamp;
    let good = pdf("one");
    let replaced = pdf("two");
    assert_eq!(good.len(), replaced.len());
    let mut input = file(&good);
    let when = |seconds| {
        std::fs::FileTimes::new()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
    };
    input.as_file().set_times(when(10)).unwrap();
    let observed = proof(input.as_file()).unwrap();
    input.as_file_mut().seek(SeekFrom::Start(0)).unwrap();
    input.as_file_mut().write_all(&replaced).unwrap();
    input.as_file().set_times(when(20)).unwrap();
    assert!(matches!(
        app.prepare_pdf(stamp, input.as_file().try_clone().unwrap(), observed)
            .unwrap()
            .wait(),
        Err(AppError::Local(Error::Invalid("local PDF source changed")))
    ));
    assert!(
        app.pdf_page(stamp, None, 2)
            .unwrap()
            .wait()
            .unwrap()
            .rows
            .is_empty()
    );
    app.close().unwrap();
}
