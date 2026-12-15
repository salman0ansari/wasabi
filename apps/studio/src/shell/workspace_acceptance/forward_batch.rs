//! Actual Studio frames against independently created synthetic Workspaces.
use super::{Area, DRAFT, Event, Key, Modifiers, Store, Studio, ThemeChoice, Window, receive};
use crate::{shell::selection_generation, timeline};
use eframe::egui::{PointerButton, Pos2, Rect, Shape};
use rusqlite::Connection;
use std::path::Path;
use wasabi_backend::{
    Delivery, Message, SearchText, SendText,
    drafts::Draft,
    inbox_state::Preferences,
    local_chat_names::{LocalChatRenameOutcome, RenameLocalChat},
    local_chats::CreateLocalChat,
    reading_positions::{ReadingOffset, ReadingPosition, SavedReadingPosition},
};

const SOURCE: &str = "Local forwarding fixture";
const BODY: &str = "Bounded batch fixture text";
const TITLE_PREFIX: &str = "Timber desk";
const TITLE: &str = concat!(
    "Timber desk ",
    "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW",
    "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW",
);
const MENU: &str = "Forward to multiple chats…";
const HEADING: &str = "Forward to multiple chats";
const REVIEW: &str = "Review exact local destinations";
const CONFIRM: &str = "Confirm local forwards";
const SUCCESS: &str = "Queued locally in 2 chats.";
const STALE: &str = "The source or a destination changed. Nothing was forwarded.";
const MODAL: Area = Area::ForwardDialog;

fn create_chat(db: &mut Store, name: &str, token: u8) -> i64 {
    db.create_local_chat(CreateLocalChat {
        label: name,
        request_key: [token; 16],
    })
    .unwrap()
    .id
}

struct Fixture {
    db: Store,
    source: i64,
    row: i64,
    quote: i64,
    source_history: Vec<Message>,
    source_draft: Draft,
    reading: SavedReadingPosition,
    prefs: Preferences,
    destinations: [i64; 3],
    destination_drafts: [Draft; 3],
    title: &'static str,
}

impl Fixture {
    fn init(path: &Path, title: &'static str) -> Self {
        assert!(!path.exists());
        let mut empty = Window::open(path, ThemeChoice::Light);
        empty.wait_label("No chats yet", Area::Workspace);
        empty.check_empty();
        empty.clean_close();

        let mut db = Store::open(path).unwrap();
        let source = create_chat(&mut db, SOURCE, 51);
        let quote = receive(&mut db, u64::try_from(source).unwrap());
        let row = db
            .enqueue_text(SendText {
                conversation: source,
                request_key: "single-row-for-atomic-review",
                text: BODY,
                reply_to: Some(quote),
                now_ms: 23,
            })
            .unwrap();
        let source_draft = db
            .save_draft(db.draft(source).unwrap().version, DRAFT, Some(quote))
            .unwrap();
        db.save_reading_position(
            db.reading_position(source).unwrap().version,
            ReadingPosition::Anchor {
                message: quote,
                offset: ReadingOffset::new(-4).unwrap(),
            },
        )
        .unwrap();
        let anchored = db.reading_position(source).unwrap();
        db.save_reading_position(anchored.version, ReadingPosition::Latest)
            .unwrap();
        let reading = db.reading_position(source).unwrap();
        assert!(reading.version.revision() > anchored.version.revision());
        let prefs = db.conversation_preferences(source).unwrap();
        let source_history = db.page(source, None, 6).unwrap();
        // All three labels are identical; only reviewed exact IDs separate
        // the two intended recipients from the unchecked middle row.
        let destinations = [52, 53, 54].map(|token| create_chat(&mut db, title, token));
        let destination_drafts = destinations.map(|id| {
            db.save_draft(
                db.draft(id).unwrap().version,
                "Destination draft not queued",
                None,
            )
            .unwrap()
        });
        Self {
            db,
            source,
            row,
            quote,
            source_history,
            source_draft,
            reading,
            prefs,
            destinations,
            destination_drafts,
            title,
        }
    }

    fn row_id(&self, index: usize) -> String {
        row_id(self.destinations[index])
    }

    fn title_prefix(&self) -> &str {
        if self.title == TITLE {
            TITLE_PREFIX
        } else {
            self.title
        }
    }

    fn select_source(&self, window: &mut Window) {
        window.click(SOURCE, Area::Sidebar);
        window.wait(|frame| {
            frame.selected().is_some_and(|chat| {
                chat.id == u64::try_from(self.source).unwrap()
                    && chat.draft == DRAFT
                    && chat.reply_to == Some(u64::try_from(self.quote).unwrap())
                    && chat
                        .messages
                        .iter()
                        .any(|row| row.id == u64::try_from(self.row).unwrap() && row.text == BODY)
            }) && frame.text(BODY, Area::MessageBody).is_some()
        });
    }

    fn verify_copies(&self, expected: &[i64]) {
        let mut exact = self
            .db
            .search_messages(SearchText {
                query: BODY,
                conversation: None,
                before: None,
                limit: 16,
            })
            .unwrap();
        assert!(exact.next_before.is_none());
        assert_eq!(exact.rows.len(), expected.len() + 1);
        exact.rows.retain(|row| row.id != self.row);
        let mut actual: Vec<_> = exact.rows.iter().map(|row| row.conversation).collect();
        actual.sort_unstable();
        assert_eq!(actual, expected);
        for (target, original_draft) in self.destinations.iter().zip(&self.destination_drafts) {
            let rows = self.db.page(*target, None, 5).unwrap();
            assert_eq!(rows.len(), expected.contains(target) as usize);
            if let Some(copy) = rows.first() {
                assert_eq!((copy.conversation, copy.body.as_str()), (*target, BODY));
                assert_eq!(copy.delivery, Delivery::Queued);
                assert!(copy.forwarded_locally);
                assert!(copy.reply_to.is_none());
                assert!(!copy.edited_locally);
                assert!(copy.image.is_none());
            }
            assert_eq!(&self.db.draft(*target).unwrap(), original_draft);
        }
        assert_eq!(
            self.db.page(self.source, None, 6).unwrap(),
            self.source_history
        );
        assert_eq!(self.db.draft(self.source).unwrap(), self.source_draft);
        assert_eq!(self.db.reading_position(self.source).unwrap(), self.reading);
        assert_eq!(
            self.db.conversation_preferences(self.source).unwrap(),
            self.prefs
        );
    }
}

fn row_id(id: i64) -> String {
    format!("Local chat {id}")
}

fn open(window: &Window) -> bool {
    window
        .app
        .durable
        .as_ref()
        .is_some_and(|durable| durable.workspace_forward_batch_open())
}

fn fifo(window: &Window, source: i64) {
    window
        .app
        .durable
        .as_ref()
        .unwrap()
        .wait_for_workspace_forward_batch_for_test(source);
}

fn raw_click(window: &mut Window, at: Pos2) {
    // Deliberately no extra frame after mouse release; the next caller
    // chooses whether an already-ready actor reply can be accepted.
    window.frame(vec![Event::PointerMoved(at)], vec![], false);
    for pressed in [true, false] {
        window.frame(
            vec![Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }],
            vec![],
            false,
        );
    }
}

fn start(window: &mut Window, profile: &Fixture) {
    window.wait_label(BODY, Area::MessageBody);
    fifo(window, profile.source);
    window.frame(vec![], vec![], false);
    let at = window.wait_label(BODY, Area::MessageBody);
    window.frame(vec![Event::PointerMoved(at)], vec![], false);
    let at = window.wait_label(BODY, Area::MessageBody);
    window.pointer(at, PointerButton::Secondary);
    assert!(timeline::durable_message_menu_open(
        &window.ctx,
        u64::try_from(profile.source).unwrap(),
        selection_generation(&window.ctx),
    ));
    window.wait_label("Forward text…", Area::Workspace);
    let at = window.wait_label(MENU, Area::Workspace);
    window.frame(vec![Event::PointerMoved(at)], vec![], false);
    let settled = window.wait_label(MENU, Area::Workspace);
    raw_click(window, settled);
    assert!(open(window));
    window.wait_label(HEADING, MODAL);
    window.wait_label("Choose 2–5 other Inbox chats", MODAL);
    window.wait_label("Selected 0 of 5", MODAL);
    assert!(window.text(&row_id(profile.source), MODAL).is_none());
}

fn pick_two(window: &mut Window, profile: &Fixture) {
    let ids = [profile.row_id(0), profile.row_id(1), profile.row_id(2)];
    window.wait(|frame| ids.iter().all(|id| frame.text(id, MODAL).is_some()));
    let [first, middle, last] = ids.each_ref().map(|id| window.text(id, MODAL).unwrap());
    assert!(
        (first.y - middle.y).abs() > 8.0
            && (first.y - last.y).abs() > 8.0
            && (middle.y - last.y).abs() > 8.0,
        "all three exact chooser IDs belong to distinct visible rows"
    );
    window.click(&ids[0], MODAL);
    window.wait_label("Selected 1 of 5", MODAL);
    assert!(window.text(CONFIRM, MODAL).is_none());
    window.click(&ids[2], MODAL);
    window.wait_label("Selected 2 of 5", MODAL);
    assert!(window.text(CONFIRM, MODAL).is_none());
}

fn request_review(window: &mut Window, source: i64) {
    let at = window.wait_label("Review destinations", MODAL);
    window.frame(vec![Event::PointerMoved(at)], vec![], false);
    let settled = window.wait_label("Review destinations", MODAL);
    raw_click(window, settled);
    fifo(window, source);
}

fn verify_review(window: &mut Window, profile: &Fixture) {
    window.wait_label(REVIEW, MODAL);
    window.wait_label("To", MODAL);
    let selected = [profile.row_id(0), profile.row_id(2)];
    window.wait(|frame| {
        selected
            .iter()
            .all(|id| reviewed_label(frame, id).is_some())
    });
    let [first, second] = selected
        .each_ref()
        .map(|id| reviewed_label(window, id).unwrap());
    assert!(
        (first.y - second.y).abs() > 8.0,
        "IDs belong to distinct rows"
    );
    for id_at in [first, second] {
        assert!(
            painted_modal_text(window, |text, at| {
                text.starts_with(profile.title_prefix())
                    && (at.y - id_at.y).abs() < 10.0
                    && (at.x - id_at.x).abs() > 12.0
            })
            .is_some()
        );
    }
    assert!(reviewed_label(window, &profile.row_id(1)).is_none());
    assert!(reviewed_label(window, &row_id(profile.source)).is_none());
    window.wait_label(CONFIRM, MODAL);
}

fn reviewed_label(window: &Window, label: &str) -> Option<Pos2> {
    painted_modal_text(window, |text, _| text == label)
}

fn painted_modal_text(window: &Window, matches: impl Fn(&str, Pos2) -> bool) -> Option<Pos2> {
    fn scan(shape: &Shape, clip: Rect, matches: &impl Fn(&str, Pos2) -> bool) -> Option<Pos2> {
        match shape {
            Shape::Text(text) => {
                // A right-aligned galley is anchored at its right edge.
                // Check actual painted glyphs, not a box starting at that anchor.
                let visible = clip.intersect(text.visual_bounding_rect());
                let at = visible.center();
                (visible.is_positive() && MODAL.includes(at) && matches(text.galley.text(), at))
                    .then_some(at)
            }
            Shape::Vec(items) => items.iter().find_map(|item| scan(item, clip, matches)),
            _ => None,
        }
    }
    window
        .out
        .shapes
        .iter()
        .find_map(|shape| scan(&shape.shape, shape.clip_rect, &matches))
}

fn hold_enter_over_ready_frame(window: &mut Window) {
    for (pressed, repeat) in [(true, false), (true, true), (true, true), (false, false)] {
        window.frame(
            vec![Event::Key {
                key: Key::Enter,
                physical_key: Some(Key::Enter),
                pressed,
                repeat,
                modifiers: Modifiers::NONE,
            }],
            vec![],
            false,
        );
    }
}

#[test]
fn atomic_forward_shows_all_reviewed_ids_then_stores_only_those_two_exactly_once() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("atomic-forward");
    let profile = Fixture::init(&path, TITLE);
    let mut window = Window::open(&path, ThemeChoice::Light);
    profile.select_source(&mut window);
    let selection = selection_generation(&window.ctx);
    let source_id = u64::try_from(profile.source).unwrap();
    window.wait(|frame| timeline::visible_timeline_message(&frame.ctx, source_id).is_some());
    let viewport = timeline::visible_timeline_message(&window.ctx, source_id).unwrap();
    start(&mut window, &profile);
    pick_two(&mut window, &profile);
    request_review(&mut window, profile.source);
    hold_enter_over_ready_frame(&mut window);
    fifo(&window, profile.source);
    profile.verify_copies(&[]);
    verify_review(&mut window, &profile);

    let confirm = window.wait_label(CONFIRM, MODAL);
    window.frame(vec![Event::PointerMoved(confirm)], vec![], false);
    let confirm = window.wait_label(CONFIRM, MODAL);
    // Real SQLite writer barrier: an accepted UI action cannot be called
    // "queued" before SQLite can definitely write the whole frozen set.
    let writer = Connection::open(path.join("wasabi-backend.sqlite3")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    raw_click(&mut window, confirm);
    window.frame(vec![], vec![], false);
    assert!(open(&window));
    assert!(window.text("Saving local forwards…", MODAL).is_some());
    assert!(window.text(SUCCESS, MODAL).is_none());
    profile.verify_copies(&[]);
    writer.execute_batch("ROLLBACK").unwrap();

    window.wait_label(SUCCESS, MODAL);
    fifo(&window, profile.source);
    profile.verify_copies(&[profile.destinations[0], profile.destinations[2]]);
    assert!(window.text(CONFIRM, MODAL).is_none());
    window.click("Done", MODAL);
    window.wait_label(BODY, Area::MessageBody);
    assert!(!open(&window));
    assert_eq!(selection_generation(&window.ctx), selection);
    assert_eq!(
        timeline::visible_timeline_message(&window.ctx, source_id),
        Some(viewport),
    );
    window.clean_close();
    profile.verify_copies(&[profile.destinations[0], profile.destinations[2]]);
}

#[test]
fn renaming_one_exact_reviewed_destination_rejects_every_copy_not_just_that_row() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("stale-forward-renamed");
    let mut profile = Fixture::init(&path, TITLE);
    let mut window = Window::open(&path, ThemeChoice::Dark);
    profile.select_source(&mut window);
    start(&mut window, &profile);
    pick_two(&mut window, &profile);
    request_review(&mut window, profile.source);
    verify_review(&mut window, &profile);
    let target = profile.destinations[2];
    let old = profile.db.local_chat_name(target).unwrap().unwrap();
    assert!(matches!(
        profile.db.rename_local_chat(RenameLocalChat {
            expected: old.version,
            label: "Renamed exact destination",
        }),
        Ok(LocalChatRenameOutcome::Renamed(_))
    ));
    window.click(CONFIRM, MODAL);
    window.wait_label(STALE, MODAL);
    fifo(&window, profile.source);
    profile.verify_copies(&[]);
    assert!(window.text(SUCCESS, MODAL).is_none());
    assert!(window.text(CONFIRM, MODAL).is_none());
    window.click("Done", MODAL);
    window.wait_label(BODY, Area::MessageBody);
    window.clean_close();
    profile.verify_copies(&[]);
}

#[test]
fn ready_review_cannot_revive_after_escape_or_other_workspace_with_same_ids() {
    let root = tempfile::tempdir().unwrap();
    let old_path = root.path().join("old-batch-owner");
    let next_path = root.path().join("new-batch-owner");
    let old = Fixture::init(&old_path, TITLE);
    let new = Fixture::init(&next_path, "Glass desk");
    assert_eq!(
        (old.source, old.row, old.destinations),
        (new.source, new.row, new.destinations)
    );

    let mut window = Window::open(&old_path, ThemeChoice::Dark);
    old.select_source(&mut window);
    start(&mut window, &old);
    pick_two(&mut window, &old);
    request_review(&mut window, old.source);
    window.key(Key::Escape, Modifiers::NONE);
    window.wait_label(BODY, Area::MessageBody);
    assert!(!open(&window));
    assert!(window.text(REVIEW, MODAL).is_none());
    old.verify_copies(&[]);

    start(&mut window, &old);
    pick_two(&mut window, &old);
    request_review(&mut window, old.source);
    let old_app = std::mem::replace(&mut window.app, Studio::open_workspace(&next_path).unwrap());
    drop(old_app);
    window.frame(vec![], vec![], false);
    assert_eq!(window.selected_id(), None);
    new.select_source(&mut window);
    assert!(!open(&window));
    assert!(window.text(REVIEW, MODAL).is_none());
    old.verify_copies(&[]);
    new.verify_copies(&[]);

    start(&mut window, &new);
    pick_two(&mut window, &new);
    request_review(&mut window, new.source);
    verify_review(&mut window, &new);
    assert!(painted_modal_text(&window, |text, _| text.starts_with(old.title_prefix())).is_none());
    window.key(Key::Escape, Modifiers::NONE);
    window.wait_label(BODY, Area::MessageBody);
    assert!(!open(&window));
    new.verify_copies(&[]);
}
