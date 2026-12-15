use std::{fs, num::NonZeroU64, os::unix::fs::MetadataExt, path::Path};

use eframe::egui::Context;
use wasabi_backend::{
    Store,
    application::LocalApplication,
    local_chats::CreateLocalChat,
    local_documents::{DocumentChatStamp, PdfFileProof, PdfReceipt, PreparedPdf},
};

use super::{Action, PdfTray, Pending, Retired, Scope, Stage, checked_copy_path, checked_page};

const PDF: &[u8] =
    b"%PDF-1.4\nxref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 1 >>\nstartxref\n9\n%%EOF\n";

fn fixture(path: &Path) -> (Store, LocalApplication, Scope) {
    let mut store = Store::open(path).unwrap();
    let chat = store
        .create_local_chat(CreateLocalChat {
            request_key: [13; 16],
            label: "Review bounded local attachments",
        })
        .unwrap()
        .id;
    let app = LocalApplication::start(path.to_owned()).unwrap();
    let scope = Scope {
        window: NonZeroU64::MIN,
        actor: (1_u128 << 101) | 17,
        chat,
        selection: 5,
        view_epoch: 3,
    };
    (store, app, scope)
}

fn prepare(app: &LocalApplication, authority: DocumentChatStamp, path: &Path) -> PreparedPdf {
    fs::write(path, PDF).unwrap();
    let (file, proof) = fixture_file(path);
    app.prepare_pdf(authority, file, proof)
        .unwrap()
        .wait()
        .unwrap()
}

fn fixture_file(path: &Path) -> (fs::File, PdfFileProof) {
    let file = fs::File::open(path).unwrap();
    let stat = file.metadata().unwrap();
    let proof = PdfFileProof::new(
        stat.dev(),
        stat.ino(),
        stat.len(),
        stat.mtime(),
        stat.mtime_nsec(),
    )
    .unwrap();
    (file, proof)
}

fn actor_barrier(app: &LocalApplication, scope: Scope) {
    app.pdf_chat(scope.chat).unwrap().wait().unwrap();
}

fn ready(
    tray: &mut PdfTray,
    ctx: &Context,
    app: &LocalApplication,
    scope: Scope,
) -> DocumentChatStamp {
    tray.begin(ctx, app, scope);
    assert!(matches!(tray.panel.as_ref().unwrap().stage, Stage::Chat(_)));
    actor_barrier(app, scope);
    tray.poll(ctx, app, None);
    assert!(matches!(
        tray.panel.as_ref().unwrap().stage,
        Stage::Reading(_)
    ));
    actor_barrier(app, scope);
    tray.poll(ctx, app, None);
    assert!(matches!(tray.panel.as_ref().unwrap().stage, Stage::Shelf));
    tray.panel.as_ref().unwrap().authority.unwrap()
}

#[test]
fn separate_confirm_and_dismissed_accepted_save_keep_exact_pdf_not_a_message() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app, scope) = fixture(&dir.path().join("workspace"));
    let mut tray = PdfTray::default();
    let ctx = Context::default();
    let stamp = ready(&mut tray, &ctx, &app, scope);
    tray.panel.as_mut().unwrap().stage = Stage::Review(prepare(
        &app,
        stamp,
        &dir.path().join("opaque-review-fixture.pdf"),
    ));

    // The exact Review state is readable first, but not armed by its open.
    tray.act(&ctx, &app, None, Action::Save);
    assert!(matches!(
        tray.panel.as_ref().unwrap().stage,
        Stage::Review(_)
    ));
    actor_barrier(&app, scope);
    assert!(store.pdf_page(stamp, None, 3).unwrap().rows.is_empty());

    tray.panel.as_mut().unwrap().armed = true;
    tray.act(&ctx, &app, None, Action::Save);
    assert!(matches!(
        tray.panel.as_ref().unwrap().stage,
        Stage::Saving(..)
    ));
    tray.dismiss(&ctx, false);
    assert!(matches!(tray.retired, Some(Retired::Saving(..))));
    tray.begin(&ctx, &app, scope);
    assert!(tray.panel.is_none(), "only one outstanding tray operation");

    actor_barrier(&app, scope);
    tray.drain(&ctx);
    assert!(tray.retired.is_none() && tray.recovery.is_none());
    let rows = store.pdf_page(stamp, None, 3).unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].conversation, scope.chat);
    assert_eq!(rows[0].byte_size, PDF.len() as u64);
    assert!(store.page(scope.chat, None, 3).unwrap().is_empty());

    let new_selection = Scope {
        selection: 6,
        ..scope
    };
    ready(&mut tray, &ctx, &app, new_selection);
    assert_eq!(
        tray.panel.as_ref().unwrap().page.as_ref().unwrap().rows,
        rows
    );
    app.close().unwrap();
}

#[test]
fn ordered_missing_receipt_can_only_clear_uncertainty_not_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app, scope) = fixture(&dir.path().join("workspace"));
    let mut tray = PdfTray::default();
    let ctx = Context::default();
    let stamp = ready(&mut tray, &ctx, &app, scope);
    let prepared = prepare(&app, stamp, &dir.path().join("missing-receipt-fixture.pdf"));
    let intent = prepared.save_intent([20; 16], 42).unwrap();
    let pending = Pending {
        owner: scope,
        intent,
        bytes: prepared.byte_size(),
        now_ms: 42,
    };
    drop(prepared);
    assert!(pending.can_check(Scope {
        selection: 6,
        ..scope
    }));
    assert!(!pending.can_check(Scope {
        view_epoch: 4,
        ..scope
    }));
    assert!(!pending.can_check(Scope { actor: 17, ..scope }));
    assert!(pending.can_check(Scope {
        chat: scope.chat + 1,
        ..scope
    }));
    tray.recovery = Some(pending);
    tray.panel.as_mut().unwrap().armed = true;
    tray.act(&ctx, &app, None, Action::Check);
    assert!(matches!(
        tray.panel.as_ref().unwrap().stage,
        Stage::Checking(..)
    ));
    actor_barrier(&app, scope);
    tray.poll(&ctx, &app, None);
    assert!(tray.recovery.is_none());
    assert!(matches!(tray.panel.as_ref().unwrap().stage, Stage::Shelf));
    tray.act(&ctx, &app, None, Action::Save);
    actor_barrier(&app, scope);
    assert!(matches!(
        store.pdf_receipt(intent).unwrap(),
        PdfReceipt::Missing
    ));
    assert!(store.pdf_page(stamp, None, 3).unwrap().rows.is_empty());
    app.close().unwrap();
}

#[test]
fn typed_page_rejects_recycled_rows_and_copy_status_wont_expose_foreign_paths() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, app, scope) = fixture(&dir.path().join("workspace"));
    let stamp = store.pdf_chat(scope.chat).unwrap().stamp;
    let path = dir.path().join("typed-page-fixture.pdf");
    fs::write(&path, PDF).unwrap();
    for key in [22, 23] {
        let (file, proof) = fixture_file(&path);
        let pdf = app.prepare_pdf(stamp, file, proof).unwrap().wait().unwrap();
        let intent = pdf.save_intent([key; 16], i64::from(key)).unwrap();
        store.save_pdf(pdf, intent).unwrap();
    }
    let mut page = store.pdf_page(stamp, None, 3).unwrap();
    assert!(checked_page(scope.chat, &page));
    assert!(!checked_page(scope.chat + 1, &page));
    page.rows.reverse();
    assert!(!checked_page(scope.chat, &page));
    page.rows[1] = page.rows[0];
    assert!(!checked_page(scope.chat, &page));
    assert!(checked_copy_path(7, "attachments-v1/pdf-copies/PDF-7.pdf".into()).is_some());
    for path in ["/tmp/foreign.pdf", "attachments-v1/pdf-copies/PDF-8.pdf"] {
        assert!(checked_copy_path(7, path.into()).is_none());
    }
    app.close().unwrap();
}

#[test]
fn previous_exact_save_can_be_checked_from_another_attested_direct_without_projecting_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, app, original) = fixture(&dir.path().join("workspace"));
    let other = store
        .create_local_chat(CreateLocalChat {
            request_key: [33; 16],
            label: "Separate synthetic chat",
        })
        .unwrap()
        .id;
    let stamp = store.pdf_chat(original.chat).unwrap().stamp;
    let prepared = prepare(&app, stamp, &dir.path().join("original-saved-fixture.pdf"));
    let intent = prepared.save_intent([34; 16], 71).unwrap();
    let previous = Pending {
        owner: original,
        intent,
        bytes: prepared.byte_size(),
        now_ms: 71,
    };
    app.save_pdf(prepared, intent).unwrap().wait().unwrap();
    let scope = Scope {
        chat: other,
        selection: original.selection + 1,
        ..original
    };
    let ctx = Context::default();
    let mut tray = PdfTray::default();
    let other_stamp = ready(&mut tray, &ctx, &app, scope);
    tray.recovery = Some(previous);
    tray.panel.as_mut().unwrap().armed = true;
    tray.act(&ctx, &app, None, Action::Check);
    actor_barrier(&app, scope);
    tray.poll(&ctx, &app, None);
    assert!(tray.recovery.is_none());
    let panel = tray.panel.as_ref().unwrap();
    assert!(matches!(panel.stage, Stage::Shelf));
    assert!(panel.page.as_ref().unwrap().rows.is_empty());
    assert_eq!(
        panel.notice,
        Some("Verified the earlier PDF save in the original local chat.")
    );
    assert!(
        store
            .pdf_page(other_stamp, None, 3)
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(store.pdf_page(stamp, None, 3).unwrap().rows.len(), 1);
    app.close().unwrap();
}
