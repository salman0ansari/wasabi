use super::*;
use crate::Delivery;
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const LIMIT: u64 = 8192;
const MEDIA: &str = "attachments-v1";

fn app() -> (tempfile::TempDir, PathBuf, LocalApplication) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile");
    let app = LocalApplication::start(path.clone()).unwrap();
    app.track_conversation(1, "Synthetic image chat")
        .unwrap()
        .wait()
        .unwrap();
    app.track_conversation(2, "Other synthetic chat")
        .unwrap()
        .wait()
        .unwrap();
    (dir, path, app)
}

fn png(red: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(&[red, 50, 2, 255, 55, 90, 188, 160])
        .unwrap();
    writer.finish().unwrap();
    bytes
}

fn prepare_fixture(app: &LocalApplication, red: u8) -> PreparedImage {
    app.prepare_png(ImageInput::Fixture(png(red)), LIMIT)
        .unwrap()
        .wait()
        .unwrap()
}

fn intent(key: &str) -> ImageIntent<'_> {
    ImageIntent {
        conversation: 1,
        request_key: key,
        caption: "Offline fixture image",
        reply_to: None,
        now_ms: 1,
    }
}

fn object(path: &Path, prepared: &PreparedImage) -> PathBuf {
    path.join(MEDIA).join(prepared.reference().id.to_string())
}

fn tamper(path: &Path, prepared: &PreparedImage, mut png: Vec<u8>) {
    let file = object(path, prepared);
    png[43] ^= 1;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&file, png).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
}

fn poll_until<T>(ticket: &mut ImageTicket<T>) -> Result<T> {
    let start = Instant::now();
    loop {
        if let Some(out) = ticket.poll() {
            return out;
        }
        assert!(start.elapsed() < Duration::from_secs(4));
        thread::yield_now();
    }
}

fn hold(app: &LocalApplication) -> (SyncSender<()>, ImageTicket<()>) {
    let worker = app.images().unwrap();
    let (resume, release) = sync_channel(1);
    let (reached, running) = sync_channel(1);
    let ticket = worker
        .submit(worker.reserve().unwrap(), |reply| {
            Job::Hold(release, reached, reply)
        })
        .unwrap();
    running.recv_timeout(Duration::from_secs(3)).unwrap();
    (resume, ticket)
}

#[test]
fn caller_owned_regular_file_is_rewound_and_prepared_without_queueing() {
    let (dir, path, app) = app();
    let fixture = dir.path().join("input.png");
    fs::write(&fixture, png(219)).unwrap();
    let mut file = File::open(&fixture).unwrap();
    file.seek(SeekFrom::End(0)).unwrap();
    fs::remove_file(fixture).unwrap();

    let mut ticket = app.prepare_png(ImageInput::File(file), LIMIT).unwrap();
    let prepared = poll_until(&mut ticket).unwrap();
    assert!(ticket.poll().is_none());
    assert_eq!(prepared.thumbnail().dimensions(), (2, 1));
    assert_eq!(
        prepared.thumbnail().rgba(),
        &[219, 50, 2, 255, 55, 90, 188, 160]
    );
    assert_eq!(fs::read(object(&path, &prepared)).unwrap(), png(219));
    assert!(app.page(1, None, 3).unwrap().wait().unwrap().is_empty());
}

#[test]
fn outstanding_media_and_unread_result_hold_one_slot_without_waiting_for_text() {
    let (_dir, _path, app) = app();
    let (resume, mut ticket) = hold(&app);
    assert!(matches!(
        app.prepare_png(ImageInput::Fixture(png(1)), LIMIT),
        Err(Error::ImageBusy)
    ));
    assert!(matches!(app.read_image(1, 1), Err(Error::ImageBusy)));

    // Timeout on the actual actor response so a regression fails rather early,
    // rather than waiting for a held media task in a blocked database actor.
    let pending = app
        .stage_text(SendText {
            conversation: 1,
            request_key: "text-progress",
            text: "Text while images wait",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap();
    let text = pending.reply.recv_timeout(Duration::from_secs(3));
    resume.send(()).unwrap();
    assert!(text.unwrap().is_ok());
    assert!(matches!(
        app.prepare_png(ImageInput::Fixture(png(1)), LIMIT),
        Err(Error::ImageBusy)
    ));
    poll_until(&mut ticket).unwrap();
    assert_eq!(prepare_fixture(&app, 47).thumbnail().rgba()[0], 47);
}

#[test]
fn cancellation_releases_the_slot_but_no_cancelled_prepare_creates_messages() {
    let (_dir, path, app) = app();
    let (resume, ticket) = hold(&app);
    drop(ticket);
    assert!(matches!(
        app.prepare_png(ImageInput::Fixture(png(31)), LIMIT),
        Err(Error::ImageBusy)
    ));
    resume.send(()).unwrap();

    let worker = app.images().unwrap();
    let start = Instant::now();
    while worker.busy.load(Ordering::Acquire) {
        assert!(start.elapsed() < Duration::from_secs(4));
        thread::yield_now();
    }
    let prepare = app
        .prepare_png(ImageInput::Fixture(png(31)), LIMIT)
        .unwrap();
    drop(prepare);
    app.close().unwrap();
    let reopened = LocalApplication::start(path).unwrap();
    assert!(
        reopened
            .page(1, None, 4)
            .unwrap()
            .wait()
            .unwrap()
            .is_empty()
    );
    assert_eq!(prepare_fixture(&reopened, 99).thumbnail().rgba()[0], 99);
}

#[test]
fn directories_fifos_and_oversize_inputs_never_become_prepared() {
    let (dir, path, app) = app();
    let directory = File::open(dir.path()).unwrap();
    assert!(matches!(
        app.prepare_png(ImageInput::File(directory), LIMIT)
            .unwrap()
            .wait(),
        Err(Error::Local(StoreError::Invalid(_)))
    ));
    let fifo = dir.path().join("test-fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR,
        0,
    )
    .unwrap();
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(fifo)
        .unwrap();
    assert!(matches!(
        app.prepare_png(ImageInput::File(opened), LIMIT)
            .unwrap()
            .wait(),
        Err(Error::Local(StoreError::Invalid(_)))
    ));

    let one = png(74);
    assert!(matches!(
        app.prepare_png(ImageInput::Fixture(one.clone()), 2),
        Err(Error::Local(StoreError::Attachment(
            attachments::Error::TooLarge
        )))
    ));
    let full = dir.path().join("oversized");
    fs::write(&full, one).unwrap();
    assert!(matches!(
        app.prepare_png(ImageInput::File(File::open(full).unwrap()), 2)
            .unwrap()
            .wait(),
        Err(Error::Local(StoreError::Attachment(
            attachments::Error::TooLarge
        )))
    ));
    assert!(!path.join(MEDIA).exists());
    assert!(app.page(1, None, 4).unwrap().wait().unwrap().is_empty());
}

#[test]
fn a_png_envelope_alone_does_not_grant_an_attach_token() {
    let (_dir, _path, app) = app();
    let mut bad = png(149);
    let idat = bad
        .windows(4)
        .position(|segment| segment == b"IDAT")
        .unwrap();
    bad[idat + 7] ^= 1;
    assert!(matches!(
        app.prepare_png(ImageInput::Fixture(bad), LIMIT)
            .unwrap()
            .wait(),
        Err(Error::ImagePreview(image_preview::Error::InvalidImage))
    ));
    assert!(app.page(1, None, 4).unwrap().wait().unwrap().is_empty());
    assert_eq!(prepare_fixture(&app, 149).thumbnail().rgba()[0], 149);
}

#[test]
fn explicit_queue_survives_a_lost_ack_and_exact_reopen_only_in_the_intended_profile() {
    let (_dir, path, original) = app();
    let (_foreign_dir, _foreign_path, foreign) = app();
    let prepared = prepare_fixture(&original, 200);
    let same_file_elsewhere = prepare_fixture(&foreign, 200);
    assert_eq!(same_file_elsewhere.reference().id, prepared.reference().id);
    assert!(matches!(
        foreign.queue_image(&prepared, intent("foreign-must-refuse")),
        Err(Error::Local(StoreError::Invalid(_)))
    ));
    assert!(foreign.page(1, None, 4).unwrap().wait().unwrap().is_empty());

    let accepted = original
        .queue_image(&prepared, intent("durable-local-image"))
        .unwrap();
    drop(accepted);
    original.close().unwrap();
    let reopened = LocalApplication::start(path).unwrap();
    let row = reopened.page(1, None, 3).unwrap().wait().unwrap();
    assert_eq!(row.len(), 1);
    assert_eq!(row[0].image, Some(prepared.reference()));
    assert_eq!(row[0].delivery, Delivery::Queued);
    assert_eq!(
        reopened
            .queue_image(&prepared, intent("durable-local-image"))
            .unwrap()
            .wait()
            .unwrap(),
        row[0].id
    );
    assert!(matches!(
        reopened
            .queue_image(
                &prepared,
                ImageIntent {
                    caption: "Edited intent, not the original",
                    ..intent("durable-local-image")
                }
            )
            .unwrap()
            .wait(),
        Err(Error::Local(StoreError::Conflict))
    ));
}

#[test]
fn scoped_read_and_thumbnail_reverify_bytes_and_never_fall_back_to_a_placeholder() {
    let (_dir, path, app) = app();
    let prepared = prepare_fixture(&app, 128);
    let id = app
        .queue_image(&prepared, intent("read-back"))
        .unwrap()
        .wait()
        .unwrap();
    assert!(app.read_image(2, id).unwrap().wait().unwrap().is_none());
    assert!(
        app.thumbnail_image(2, id)
            .unwrap()
            .wait()
            .unwrap()
            .is_none()
    );
    assert_eq!(
        app.read_image(1, id).unwrap().wait().unwrap().unwrap(),
        png(128)
    );
    let preview = app.thumbnail_image(1, id).unwrap().wait().unwrap().unwrap();
    assert_eq!(&preview, prepared.thumbnail());

    tamper(&path, &prepared, png(128));
    assert!(matches!(
        app.read_image(1, id).unwrap().wait(),
        Err(Error::Local(StoreError::Attachment(
            attachments::Error::Corrupt
        )))
    ));
    assert!(matches!(
        app.thumbnail_image(1, id).unwrap().wait(),
        Err(Error::ImagePreview(image_preview::Error::Attachment(
            attachments::Error::Corrupt
        )))
    ));
    assert!(matches!(
        app.queue_image(&prepared, intent("fresh-after-corruption"))
            .unwrap()
            .wait(),
        Err(Error::Local(StoreError::Attachment(
            attachments::Error::Corrupt
        )))
    ));
    assert_eq!(app.page(1, None, 3).unwrap().wait().unwrap().len(), 1);
}

#[test]
fn closed_media_worker_refuses_new_work_and_text_continues() {
    let (_dir, path, mut app) = app();
    app.images.as_mut().unwrap().join().unwrap();
    assert!(matches!(
        app.prepare_png(ImageInput::Fixture(png(1)), LIMIT),
        Err(Error::ImageWorkerClosed)
    ));
    assert!(matches!(
        app.thumbnail_image(1, 1),
        Err(Error::ImageWorkerClosed)
    ));
    assert!(!path.join(MEDIA).exists());
    let id = app
        .stage_text(SendText {
            conversation: 1,
            request_key: "media-worker-closed",
            text: "Text only",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(app.page(1, None, 3).unwrap().wait().unwrap()[0].id, id);
}

#[test]
fn close_drains_the_accepted_thumbnail_and_its_database_scope_lookup() {
    let (_dir, _path, app) = app();
    let prepared = prepare_fixture(&app, 63);
    let id = app
        .queue_image(&prepared, intent("drained-image"))
        .unwrap()
        .wait()
        .unwrap();
    let pending = app.thumbnail_image(1, id).unwrap();
    app.close().unwrap();
    assert_eq!(&pending.wait().unwrap().unwrap(), prepared.thumbnail());
}

#[test]
fn gallery_actor_reads_metadata_without_media_permit_or_draft_mutation() {
    use crate::application::DraftOutcome;

    let (_root, path, app) = app();
    let image = prepare_fixture(&app, 114);
    let first = app
        .queue_image(&image, intent("gallery-image"))
        .unwrap()
        .wait()
        .unwrap();
    let draft = app.draft(1).unwrap().wait().unwrap();
    let DraftOutcome::Applied(saved) = app
        .save_draft(draft.version, "Unsaved in the composer", Some(first))
        .unwrap()
        .wait()
        .unwrap()
    else {
        panic!("expected draft update");
    };
    let (resume, busy) = hold(&app);
    assert!(matches!(
        app.thumbnail_image(1, first),
        Err(Error::ImageBusy)
    ));
    let page = app.image_page(1, None, 32).unwrap().wait().unwrap();
    assert_eq!(
        page.rows.as_slice(),
        &[image_gallery::ImageEntry {
            message: first,
            image: image.reference(),
        }]
    );
    assert_eq!(page.next_before, None);
    assert_eq!(app.draft(1).unwrap().wait().unwrap(), saved);
    assert!(
        app.image_page(2, None, 32)
            .unwrap()
            .wait()
            .unwrap()
            .rows
            .is_empty()
    );
    resume.send(()).unwrap();
    busy.wait().unwrap();
    app.close().unwrap();
    let reopened = LocalApplication::start(path).unwrap();
    assert_eq!(
        reopened.image_page(1, None, 32).unwrap().wait().unwrap(),
        page
    );
    assert_eq!(reopened.draft(1).unwrap().wait().unwrap(), saved);
    assert_eq!(
        reopened
            .thumbnail_image(1, first)
            .unwrap()
            .wait()
            .unwrap()
            .unwrap()
            .dimensions(),
        (2, 1)
    );
    assert!(
        reopened
            .thumbnail_image(2, first)
            .unwrap()
            .wait()
            .unwrap()
            .is_none()
    );
}

#[test]
fn gallery_actor_backpressure_and_canceled_tickets_do_not_mutate_storage() {
    use crate::application::CAPACITY;

    let (_root, path, app) = app();
    let (resume, gate) = sync_channel(1);
    let (reached, entered) = sync_channel(1);
    app.commands
        .as_ref()
        .unwrap()
        .send(Command::Hold(gate, reached))
        .unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    for _ in 0..CAPACITY {
        drop(app.image_page(1, None, 1).unwrap());
    }
    assert!(matches!(app.image_page(1, None, 1), Err(Error::QueueFull)));
    assert!(matches!(
        app.image_page(2, Some(ImageCursor::new(1, 99).unwrap()), 1),
        Err(Error::Local(StoreError::Invalid(_)))
    ));
    assert!(matches!(
        app.image_page(1, None, image_gallery::MAX_IMAGE_PAGE + 1),
        Err(Error::Local(StoreError::Invalid(_)))
    ));
    resume.send(()).unwrap();
    app.close().unwrap();

    assert!(!path.join(MEDIA).exists());
    let reopened = LocalApplication::start(path).unwrap();
    let empty = reopened.image_page(1, None, 32).unwrap().wait().unwrap();
    assert!(empty.rows.is_empty() && empty.next_before.is_none());
    assert!(
        reopened
            .page(1, None, 32)
            .unwrap()
            .wait()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        reopened
            .draft(1)
            .unwrap()
            .wait()
            .unwrap()
            .version
            .revision(),
        0
    );
}

#[test]
fn expanded_preview_actor_is_scoped_single_flight_and_drains_on_close() {
    let (_dir, _path, app) = app();
    let mut fixture = Vec::new();
    let mut png = png::Encoder::new(&mut fixture, 1600, 40);
    png.set_color(png::ColorType::Rgba);
    let mut png = png.write_header().unwrap();
    png.write_image_data(&[10, 50, 2, 171].repeat(1600 * 40))
        .unwrap();
    png.finish().unwrap();
    let prepared = app
        .prepare_png(ImageInput::Fixture(fixture), LIMIT)
        .unwrap()
        .wait()
        .unwrap();
    let message = app
        .queue_image(&prepared, intent("expanded-scoped"))
        .unwrap()
        .wait()
        .unwrap();
    let expanded = PreviewSize::Expanded;

    assert!(matches!(
        app.preview_image(0, message, expanded),
        Err(Error::Local(StoreError::Invalid(_)))
    ));
    assert!(matches!(
        app.preview_image(1, -1, expanded),
        Err(Error::Local(StoreError::Invalid(_)))
    ));
    assert!(
        app.preview_image(2, message, expanded)
            .unwrap()
            .wait()
            .unwrap()
            .is_none()
    );
    assert!(
        app.preview_image(1, i64::MAX, expanded)
            .unwrap()
            .wait()
            .unwrap()
            .is_none()
    );
    let reference = app
        .stage_text(SendText {
            conversation: 1,
            request_key: "expanded-text",
            text: "Ordinary synthetic text",
            reply_to: None,
            now_ms: 1,
        })
        .unwrap()
        .wait()
        .unwrap();
    assert!(
        app.preview_image(1, reference, expanded)
            .unwrap()
            .wait()
            .unwrap()
            .is_none()
    );

    let pending = app.preview_image(1, message, expanded).unwrap();
    assert!(matches!(
        app.preview_image(1, message, expanded),
        Err(Error::ImageBusy)
    ));
    assert!(matches!(
        app.thumbnail_image(1, message),
        Err(Error::ImageBusy)
    ));
    assert!(matches!(app.read_image(1, message), Err(Error::ImageBusy)));
    assert_eq!(app.page(1, None, 3).unwrap().wait().unwrap().len(), 2);
    app.close().unwrap();
    let larger = pending.wait().unwrap().unwrap();
    assert_eq!(larger.dimensions(), (1280, 32));
    assert!(
        larger
            .rgba()
            .chunks_exact(4)
            .all(|pixel| pixel == [10, 50, 2, 171])
    );
    assert_eq!(prepared.thumbnail().dimensions(), (320, 8));
}

#[test]
fn expanded_preview_actor_refuses_corruption_and_canceled_reads_do_not_queue() {
    let (_dir, path, app) = app();
    let prepared = prepare_fixture(&app, 101);
    let message = app
        .queue_image(&prepared, intent("expanded-corrupt"))
        .unwrap()
        .wait()
        .unwrap();
    tamper(&path, &prepared, png(101));
    let result = app
        .preview_image(1, message, PreviewSize::Expanded)
        .unwrap()
        .wait();
    assert!(matches!(
        result,
        Err(Error::ImagePreview(image_preview::Error::Attachment(
            attachments::Error::Corrupt
        )))
    ));
    let pending = app
        .preview_image(1, message, PreviewSize::Expanded)
        .unwrap();
    drop(pending);
    assert_eq!(app.page(1, None, 3).unwrap().wait().unwrap().len(), 1);
    app.close().unwrap();
    let db = Store::open(&path).unwrap();
    assert_eq!(db.page(1, None, 3).unwrap().len(), 1);
}
