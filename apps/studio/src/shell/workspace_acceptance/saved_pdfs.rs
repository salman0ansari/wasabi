//! Real Studio frames and the real local SQLite/FD path, using only owned
//! synthetic PDF files next to independently created empty Workspaces.

use super::{
    Area, DRAFT, DroppedFile, Event, Key, Modifiers, Store, Studio, ThemeChoice, Window, receive,
};
use crate::shell::selection_generation;
use eframe::egui::{PointerButton, Pos2};
use std::{
    fmt::Write,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use wasabi_backend::{
    Message,
    drafts::Draft,
    inbox_state::Preferences,
    local_chat_names::{LocalChatRenameOutcome, RenameLocalChat},
    local_chats::CreateLocalChat,
    local_documents::SavedDocument,
    reading_positions::{ReadingOffset, ReadingPosition, SavedReadingPosition},
};

const MENU: &str = "Saved PDFs…";
const TRAY: &str = "Saved PDFs";
const DROP: &str = "Drop one PDF into this window while this tray is open.";
const REVIEW: &str = "Review local PDF";
const SAVE: &str = "Save PDF locally";
const SAVED: &str = "PDF saved locally. Nothing was sent.";
const COPY: &str = "Save verified copy";
const COPIED: &str = "Verified copy saved.";
const NO_REPLACE: &str = "The file already exists. Nothing was overwritten.";
const CHANGED: &str = "The local chat changed. Close and reopen Saved PDFs.";
const MODAL: Area = Area::GroupDialog;

struct Fixture {
    path: PathBuf,
    db: Store,
    chat: i64,
    quote: i64,
    label: &'static str,
    draft: Draft,
    rows: Vec<Message>,
    reading: SavedReadingPosition,
    preferences: Preferences,
}

impl Fixture {
    fn create(parent: &Path, leaf: &str, label: &'static str) -> Self {
        let path = parent.join(leaf);
        let mut empty = Window::open(&path, ThemeChoice::Light);
        empty.wait_label("No chats yet", Area::Workspace);
        empty.check_empty();
        empty.clean_close();

        let mut db = Store::open(&path).unwrap();
        let chat = db
            .create_local_chat(CreateLocalChat {
                label,
                request_key: [101; 16],
            })
            .unwrap()
            .id;
        let quote = receive(&mut db, u64::try_from(chat).unwrap());
        let draft = db
            .save_draft(db.draft(chat).unwrap().version, DRAFT, Some(quote))
            .unwrap();
        db.save_reading_position(
            db.reading_position(chat).unwrap().version,
            ReadingPosition::Anchor {
                message: quote,
                offset: ReadingOffset::new(-7).unwrap(),
            },
        )
        .unwrap();
        let former = db.reading_position(chat).unwrap();
        db.save_reading_position(former.version, ReadingPosition::Latest)
            .unwrap();
        let reading = db.reading_position(chat).unwrap();
        assert!(reading.version.revision() > former.version.revision());
        let preferences = db.conversation_preferences(chat).unwrap();
        let rows = db.page(chat, None, 8).unwrap();
        Self {
            path,
            db,
            chat,
            quote,
            label,
            draft,
            rows,
            reading,
            preferences,
        }
    }

    fn select(&self, window: &mut Window) {
        window.click(self.label, Area::Sidebar);
        window.wait(|frame| {
            frame.selected().is_some_and(|chat| {
                chat.id == u64::try_from(self.chat).unwrap()
                    && chat.draft == DRAFT
                    && chat.reply_to == Some(u64::try_from(self.quote).unwrap())
                    && chat.messages.iter().any(|msg| msg.id == self.quote as u64)
            })
        });
    }

    fn saved(&self) -> Vec<SavedDocument> {
        let scope = self.db.pdf_chat(self.chat).unwrap();
        assert_eq!(scope.conversation, self.chat);
        let page = self.db.pdf_page(scope.stamp, None, 8).unwrap();
        assert!(page.next.is_none());
        page.rows
    }

    fn conversation_unchanged(&self) {
        assert_eq!(self.db.draft(self.chat).unwrap(), self.draft);
        assert_eq!(self.db.page(self.chat, None, 8).unwrap(), self.rows);
        assert_eq!(self.db.reading_position(self.chat).unwrap(), self.reading);
        assert_eq!(
            self.db.conversation_preferences(self.chat).unwrap(),
            self.preferences
        );
    }
}

fn pdf(comment: &str) -> Vec<u8> {
    assert!(comment.is_ascii() && !comment.contains('\n'));
    let mut data = format!("%PDF-1.4\n% {comment}\n");
    let items = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 172 218] >>",
    ];
    let mut offsets = [0; 3];
    for (i, object) in items.iter().enumerate() {
        offsets[i] = data.len();
        writeln!(data, "{} 0 obj\n{object}\nendobj", i + 1).unwrap();
    }
    let xref = data.len();
    data.push_str("xref\n0 4\n0000000000 65535 f \n");
    for offset in offsets {
        writeln!(data, "{offset:010} 00000 n ").unwrap();
    }
    writeln!(
        data,
        "trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
    )
    .unwrap();
    data.into_bytes()
}

fn one_drop(path: &Path) -> Vec<DroppedFile> {
    vec![DroppedFile {
        path: Some(path.to_owned()),
        ..Default::default()
    }]
}

fn tray_open(window: &Window) -> bool {
    window
        .app
        .durable
        .as_ref()
        .is_some_and(|durable| durable.pdf_tray_open())
}

fn fifo(window: &Window, chat: i64) {
    window
        .app
        .durable
        .as_ref()
        .unwrap()
        .wait_for_saved_pdfs_for_test(chat);
}

fn enter(pressed: bool, repeat: bool) -> Event {
    Event::Key {
        key: Key::Enter,
        physical_key: Some(Key::Enter),
        pressed,
        repeat,
        modifiers: Modifiers::NONE,
    }
}

fn primary(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn open_tray(window: &mut Window) {
    window.preferences(MENU);
    window.wait_label(TRAY, MODAL);
    window.wait_label(DROP, MODAL);
    assert!(tray_open(window));
    assert!(window.text(SAVE, MODAL).is_none());
}

#[test]
fn explicit_pdf_save_and_cold_no_clobber_copy_preserve_the_conversation() {
    let root = tempfile::tempdir().unwrap();
    let profile = Fixture::create(root.path(), "pdf-workspace", "Document fixture");
    let input = root.path().join("private-original-name.pdf");
    let original = pdf("private-body-one");
    let changed = pdf("private-body-two");
    assert_eq!(original.len(), changed.len());
    fs::write(&input, &original).unwrap();
    let mut window = Window::open(&profile.path, ThemeChoice::Light);
    profile.select(&mut window);
    let selection = selection_generation(&window.ctx);
    open_tray(&mut window);

    // Tab establishes real keyboard intent; holding Enter through async
    // preparation still must not become a Save when Review first appears.
    window.key(Key::Tab, Modifiers::NONE);
    window.frame(vec![enter(true, false)], one_drop(&input), false);
    window.wait_label(REVIEW, MODAL);
    window.wait_label(&format!("PDF · {} bytes", original.len()), MODAL);
    for _ in 0..3 {
        window.frame(vec![enter(true, true)], vec![], false);
        assert!(window.text(REVIEW, MODAL).is_some());
    }
    fifo(&window, profile.chat);
    assert!(profile.saved().is_empty());
    assert!(!profile.path.join("attachments-v1").exists());
    assert!(
        window
            .text_where(Area::Any, |text| text.contains("private-original-name"))
            .is_none()
    );
    assert!(
        window
            .text_where(Area::Any, |text| text.contains("private-body-one"))
            .is_none()
    );

    // A separately chosen true Save uses the immutable reviewed bytes,
    // not this replacement name, even though the new file is the same size.
    let replacement = root.path().join("owned-replacement.pdf");
    fs::write(&replacement, &changed).unwrap();
    fs::rename(&replacement, &input).unwrap();
    window.frame(vec![enter(false, false)], vec![], false);
    window.frame(vec![], vec![], false);
    window.click(SAVE, MODAL);
    window.wait_label(SAVED, MODAL);
    fifo(&window, profile.chat);
    let documents = profile.saved();
    assert_eq!(documents.len(), 1);
    let saved = documents[0];
    assert_eq!(saved.byte_size, original.len() as u64);
    assert_eq!(saved.conversation, profile.chat);
    assert!(!profile.path.join("attachments-v1").exists());
    // The receipt can appear while the shelf is still loading. Wait for
    // the exact stored row before targeting Close in the centered modal.
    window.wait_label(&format!("PDF #{}", saved.id.get()), MODAL);
    let close = window.wait_label("Close", MODAL);
    window.frame(vec![Event::PointerMoved(close)], vec![], false);
    let close = window.wait_label("Close", MODAL);
    window.pointer(close, PointerButton::Primary);
    assert!(!tray_open(&window), "settled shelf Close must dismiss it");
    window.wait_label(DRAFT, Area::Workspace);
    assert_eq!(selection_generation(&window.ctx), selection);
    profile.conversation_unchanged();
    window.clean_close();

    // Exact saved bytes are available without the original pathname even
    // after reopening both the Workspace and its independent Store view.
    fs::remove_file(&input).unwrap();
    let cold_store = Store::open(&profile.path).unwrap();
    let cold_scope = cold_store.pdf_chat(profile.chat).unwrap();
    assert_eq!(
        cold_store.pdf_page(cold_scope.stamp, None, 8).unwrap().rows,
        [saved]
    );
    let mut cold = Window::open(&profile.path, ThemeChoice::Dark);
    profile.select(&mut cold);
    open_tray(&mut cold);
    cold.wait_label(&format!("PDF #{}", saved.id.get()), MODAL);
    let relative = format!("attachments-v1/pdf-copies/PDF-{}.pdf", saved.id.get());
    cold.click(COPY, MODAL);
    cold.wait_label(COPIED, MODAL);
    cold.wait_label(&relative, MODAL);
    let output = profile.path.join(&relative);
    assert_eq!(fs::read(&output).unwrap(), original);
    assert_eq!(
        fs::metadata(&output).unwrap().permissions().mode() & 0o7777,
        0o600
    );
    fs::write(&output, b"existing owned collision fixture").unwrap();
    cold.click(COPY, MODAL);
    cold.wait_label(NO_REPLACE, MODAL);
    cold.wait_label(&relative, MODAL);
    assert_eq!(
        fs::read(&output).unwrap(),
        b"existing owned collision fixture"
    );
    assert_eq!(profile.saved(), [saved]);
    assert_eq!(fs::read_dir(output.parent().unwrap()).unwrap().count(), 1);
    cold.clean_close();
    profile.conversation_unchanged();
}

#[test]
fn escape_or_viewport_close_wins_over_prepared_pdf_and_same_frame_save_release() {
    let root = tempfile::tempdir().unwrap();
    let profile = Fixture::create(root.path(), "pdf-cancel", "Cancel PDF fixture");
    let input = root.path().join("authorized-synthetic.pdf");
    fs::write(&input, pdf("discard before save")).unwrap();
    let mut window = Window::open(&profile.path, ThemeChoice::Dark);
    profile.select(&mut window);

    // Outside the explicit tray, a PDF drop does not start work or surface a
    // deferred Review upon entry. It also cannot get routed to PNG.
    window.frame(vec![], one_drop(&input), false);
    open_tray(&mut window);
    assert!(window.text(REVIEW, MODAL).is_none());
    assert!(window.text("Opening the dropped PNG…", Area::Any).is_none());
    window.frame(vec![], one_drop(&input), false);
    window.wait_label(REVIEW, MODAL);
    let at = window.wait_label(SAVE, MODAL);
    window.frame(vec![Event::PointerMoved(at)], vec![], false);
    let at = window.wait_label(SAVE, MODAL);
    window.frame(vec![primary(at, true)], vec![], false);
    let escape = Event::Key {
        key: Key::Escape,
        physical_key: Some(Key::Escape),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    window.frame(vec![primary(at, false), escape], vec![], false);
    window.frame(
        vec![Event::Key {
            key: Key::Escape,
            physical_key: Some(Key::Escape),
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
        vec![],
        false,
    );
    fifo(&window, profile.chat);
    assert!(!tray_open(&window));
    assert!(profile.saved().is_empty());
    profile.conversation_unchanged();

    // A real viewport close while armed must also retire the PDF before a
    // stale focus or pointer release can admit a Save.
    open_tray(&mut window);
    window.frame(vec![], one_drop(&input), false);
    window.wait_label(REVIEW, MODAL);
    let at = window.wait_label(SAVE, MODAL);
    window.frame(vec![Event::PointerMoved(at)], vec![], false);
    let at = window.wait_label(SAVE, MODAL);
    window.frame(vec![primary(at, true)], vec![], false);
    window.frame(vec![primary(at, false)], vec![], true);
    assert!(!tray_open(&window));
    window.clean_close();
    assert!(profile.saved().is_empty());
    assert!(!profile.path.join("attachments-v1").exists());
    profile.conversation_unchanged();
}

#[test]
fn held_pdf_review_cannot_save_against_renamed_chat_or_recycled_workspace_ids() {
    let root = tempfile::tempdir().unwrap();
    let mut old = Fixture::create(root.path(), "old-pdf-workspace", "Old document chat");
    let next = Fixture::create(root.path(), "next-pdf-workspace", "New document chat");
    assert_eq!((old.chat, old.quote), (next.chat, next.quote));
    let input = root.path().join("explicit-document.pdf");
    fs::write(&input, pdf("real stale review")).unwrap();
    let mut window = Window::open(&old.path, ThemeChoice::Light);
    old.select(&mut window);
    open_tray(&mut window);
    window.frame(vec![], one_drop(&input), false);
    window.wait_label(REVIEW, MODAL);
    let current = old.db.local_chat_name(old.chat).unwrap().unwrap();
    assert!(matches!(
        old.db.rename_local_chat(RenameLocalChat {
            expected: current.version,
            label: "Renamed document chat",
        }),
        Ok(LocalChatRenameOutcome::Renamed(_))
    ));
    window.click(SAVE, MODAL);
    window.wait_label(CHANGED, MODAL);
    fifo(&window, old.chat);
    assert!(old.saved().is_empty());
    assert!(window.text(SAVED, MODAL).is_none());
    old.conversation_unchanged();
    window.click("Close", MODAL);
    window.wait_label(DRAFT, Area::Workspace);
    open_tray(&mut window);
    window.frame(vec![], one_drop(&input), false);
    window.wait_label(REVIEW, MODAL);
    assert!(old.saved().is_empty());

    let abandoned = std::mem::replace(&mut window.app, Studio::open_workspace(&next.path).unwrap());
    drop(abandoned);
    window.frame(vec![enter(true, false)], vec![], false);
    window.frame(vec![enter(false, false)], vec![], false);
    assert_eq!(window.selected_id(), None);
    next.select(&mut window);
    assert!(!tray_open(&window));
    open_tray(&mut window);
    assert!(window.text(REVIEW, MODAL).is_none());
    assert!(window.text(SAVE, MODAL).is_none());
    assert!(window.text(SAVED, MODAL).is_none());
    assert!(next.saved().is_empty());
    assert!(old.saved().is_empty());
    window.clean_close();
    next.conversation_unchanged();
    assert!(!old.path.join("attachments-v1").exists());
    assert!(!next.path.join("attachments-v1").exists());
}
