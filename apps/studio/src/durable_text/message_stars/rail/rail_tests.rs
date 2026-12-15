use super::*;
use eframe::egui::{
    self, Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, vec2,
};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use wasabi_backend::{SendText, Store, inbox_state::Change};

fn owner(session: u128, pane: u64, selected: Option<u64>) -> Owner {
    Owner {
        pane: Pane { session, pane },
        selection: 0,
        active_chat: selected,
    }
}

fn fixture(path: &Path) -> Store {
    let mut db = Store::open(path).unwrap();
    db.put_conversation(1, "Local Inbox room").unwrap();
    db.put_conversation(2, "Local archived room").unwrap();
    db.update_conversation(2, 0, Change::Archive(true)).unwrap();
    db
}

fn row(db: &mut Store, chat: ConversationId, key: &str, text: &str) -> MessageId {
    db.enqueue_text(SendText {
        conversation: chat,
        request_key: key,
        text,
        now_ms: 1,
        reply_to: None,
    })
    .unwrap()
}

fn set(db: &mut Store, chat: ConversationId, id: MessageId, value: bool) {
    let previous = db.message_star(chat, id).unwrap();
    db.set_message_star(previous.version, value).unwrap();
}

fn poll_until<T>(
    rail: &mut StarredRail,
    app: &LocalApplication,
    owner: Owner,
    mut ready: impl FnMut(&StarredRail, Tick) -> Option<T>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let tick = rail.poll(app, owner, true);
        if let Some(value) = ready(rail, tick) {
            return value;
        }
        assert!(Instant::now() < deadline, "starred sidebar did not settle");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn finished(rail: &mut StarredRail, app: &LocalApplication, owner: Owner) {
    poll_until(rail, app, owner, |_, tick| {
        assert!(tick.opened.is_none());
        (!tick.repaint).then_some(())
    });
}

fn frame(
    rail: &mut StarredRail,
    app: &LocalApplication,
    owner: Owner,
    ctx: &Context,
    interactive: bool,
    events: Vec<Event>,
) -> FullOutput {
    ctx.run(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(372., 850.))),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some(intent) = rail.show(ui, interactive) {
                    rail.accept(app, owner, interactive, intent);
                }
            });
        },
    )
}

fn text_center(output: &FullOutput, value: &str) -> Option<Pos2> {
    fn matching(shape: &Shape, clip: Rect, value: &str) -> Option<Pos2> {
        match shape {
            Shape::Text(text) if text.galley.text() == value => {
                let rect = clip.intersect(Rect::from_min_size(text.pos, text.galley.size()));
                rect.is_positive().then(|| rect.center())
            }
            Shape::Vec(children) => children
                .iter()
                .find_map(|child| matching(child, clip, value)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|entry| matching(&entry.shape, entry.clip_rect, value))
}

fn click(
    rail: &mut StarredRail,
    app: &LocalApplication,
    owner: Owner,
    ctx: &Context,
    label: &str,
    interactive: bool,
) {
    let output = frame(rail, app, owner, ctx, interactive, vec![]);
    let pos =
        text_center(&output, label).unwrap_or_else(|| panic!("missing rail widget {label:?}"));
    frame(
        rail,
        app,
        owner,
        ctx,
        interactive,
        vec![Event::PointerMoved(pos)],
    );
    for pressed in [true, false] {
        frame(
            rail,
            app,
            owner,
            ctx,
            interactive,
            vec![Event::PointerButton {
                pos,
                pressed,
                button: PointerButton::Primary,
                modifiers: Modifiers::NONE,
            }],
        );
    }
    frame(rail, app, owner, ctx, interactive, vec![]);
}

fn candidate(rail: &StarredRail) -> RowAction {
    RowAction {
        pane: rail.pane.unwrap(),
        page: rail.page,
        star: rail.entries[0].star,
    }
}

#[test]
fn paged_sidebar_opens_an_exact_old_archived_message_only_after_the_pointer_click() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local");
    let mut db = fixture(&path);
    let archived = row(&mut db, 2, "old-star", "An older local star");
    set(&mut db, 2, archived, true);
    for i in 0..140 {
        row(&mut db, 2, &format!("later-{i}"), "Newer ordinary history");
    }
    for i in 0..PAGE {
        let id = row(&mut db, 1, &format!("new-star-{i}"), "Newer starred row");
        set(&mut db, 1, id, true);
    }
    assert!(
        !db.page(2, None, 120)
            .unwrap()
            .iter()
            .any(|row| row.id == archived)
    );
    let draft = db
        .save_draft(
            db.draft(2).unwrap().version,
            "Keep the saved draft",
            Some(archived),
        )
        .unwrap();
    let archive_before = db.conversation_preferences(2).unwrap();
    let history_before = db.page(2, None, 150).unwrap();
    let app = LocalApplication::start(path).unwrap();
    let state = owner(1, 1, None);
    let ctx = Context::default();
    let mut rail = StarredRail::default();
    rail.enter(&app, state.pane);
    finished(&mut rail, &app, state);
    assert_eq!(rail.entries.len(), PAGE);
    assert!(
        rail.entries
            .iter()
            .all(|entry| entry.star.conversation() == 1)
    );
    let boundary = rail.entries.last().unwrap().star.message();

    click(&mut rail, &app, state, &ctx, "Next page", true);
    finished(&mut rail, &app, state);
    assert_eq!(rail.entries.len(), 1);
    assert!(archived < boundary);
    assert_eq!(rail.entries[0].star.message(), archived);
    let view = frame(&mut rail, &app, state, &ctx, true, vec![]);
    assert!(text_center(&view, "Local archived room · Archived").is_some());
    assert!(text_center(&view, "An older local star").is_some());
    assert!(rail.opening.is_none());

    click(&mut rail, &app, state, &ctx, "An older local star", true);
    let verified = poll_until(&mut rail, &app, state, |_, tick| tick.opened);
    assert_eq!(verified.owner.active_chat, None);
    assert_eq!(verified.chat.id, 2);
    assert!(verified.chat.preferences.archived);
    assert_eq!(verified.context.anchor, archived);
    assert!(exact_context(&verified.context, 2, archived));
    assert_eq!(db.conversation_preferences(2).unwrap(), archive_before);
    assert_eq!(db.draft(2).unwrap(), draft);
    assert_eq!(db.page(2, None, 150).unwrap(), history_before);
    app.close().unwrap();
}

#[test]
fn aba_star_change_and_explicit_owner_changes_cancel_old_open_requests() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local");
    let mut db = fixture(&path);
    let id = row(&mut db, 1, "star", "Saved once");
    set(&mut db, 1, id, true);
    let app = LocalApplication::start(path).unwrap();
    let original = owner(1, 1, Some(2));
    let mut rail = StarredRail::default();
    rail.enter(&app, original.pane);
    finished(&mut rail, &app, original);
    let old = candidate(&rail);

    rail.accept(&app, original, true, Intent::Open(old));
    set(&mut db, 1, id, false);
    set(&mut db, 1, id, true);
    finished(&mut rail, &app, original);
    assert_eq!(
        rail.notice,
        Some("This star changed. Refresh the list before opening it.")
    );
    assert!(!rail.actionable(old));

    rail.accept(&app, original, true, Intent::First);
    finished(&mut rail, &app, original);
    let fresh = candidate(&rail);
    assert_ne!(fresh.star, old.star);
    rail.accept(&app, original, true, Intent::Open(fresh));
    assert!(rail.opening.is_some());
    let newer_selection = Owner {
        selection: 1,
        active_chat: Some(1),
        ..original
    };
    assert!(rail.poll(&app, newer_selection, true).opened.is_none());
    assert!(rail.opening.is_none());

    rail.accept(&app, original, true, Intent::Open(fresh));
    assert!(rail.poll(&app, original, false).opened.is_none());
    assert!(rail.opening.is_none());
    let blocked = Context::default();
    click(&mut rail, &app, original, &blocked, "Saved once", false);
    assert!(rail.opening.is_none());
    // Reloading the same pane also advances the page generation.
    rail.enter(&app, original.pane);
    finished(&mut rail, &app, original);
    rail.accept(&app, original, true, Intent::Open(fresh));
    assert!(rail.opening.is_none());
    app.close().unwrap();
}

#[test]
fn profile_replacement_rejects_retained_page_cursor_and_enters_authoritative_empty() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    let mut one = fixture(&first);
    for i in 0..=PAGE {
        let id = row(&mut one, 1, &format!("star-{i}"), "Only in first profile");
        set(&mut one, 1, id, true);
    }
    let mut two = fixture(&second);
    row(&mut two, 1, "same-local-id", "Unstarred in second profile");
    let app_a = LocalApplication::start(first).unwrap();
    let app_b = LocalApplication::start(second).unwrap();
    let a = owner(1, 1, None);
    let b = owner(2, 1, None);
    let mut rail = StarredRail::default();
    rail.enter(&app_a, a.pane);
    finished(&mut rail, &app_a, a);
    let old = rail.next.unwrap();
    rail.accept(&app_a, a, true, Intent::Open(candidate(&rail)));
    assert!(rail.poll(&app_b, b, true).opened.is_none());
    assert!(rail.entries.is_empty());
    assert!(rail.pane.is_none());

    // Fault-inject a legitimately minted older cursor, but from the wrong
    // worker/profile. No results or success copy may cross that boundary.
    rail.enter(&app_b, b.pane);
    rail.request(&app_b, Some(old));
    finished(&mut rail, &app_b, b);
    assert!(rail.failed);
    assert!(!rail.loaded);
    assert!(rail.entries.is_empty());
    rail.enter(&app_b, b.pane);
    finished(&mut rail, &app_b, b);
    assert!(rail.loaded && rail.entries.is_empty() && !rail.failed);
    let screen = frame(&mut rail, &app_b, b, &Context::default(), true, vec![]);
    assert!(text_center(&screen, "No starred messages yet.").is_some());
    assert!(text_center(&screen, "Only in first profile").is_none());
    app_a.close().unwrap();
    app_b.close().unwrap();
}

#[test]
fn accepted_mutation_reloads_the_same_older_boundary_and_drops_obsolete_tickets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local");
    let mut db = fixture(&path);
    let changed = row(&mut db, 1, "old-change", "Old row to change");
    let kept = row(&mut db, 2, "old-keep", "Keep on older page");
    set(&mut db, 1, changed, true);
    set(&mut db, 2, kept, true);
    for i in 0..PAGE {
        let id = row(&mut db, 2, &format!("later-{i}"), "Newer starred row");
        set(&mut db, 2, id, true);
    }
    let app = LocalApplication::start(path).unwrap();
    let state = owner(1, 1, Some(1));
    let mut rail = StarredRail::default();
    rail.enter(&app, state.pane);
    finished(&mut rail, &app, state);
    rail.accept(&app, state, true, Intent::Next);
    let seek = rail.seek.unwrap();
    let stale_page = rail.page;
    // The stale page is already ready on the FIFO, but not polled by UI.
    app.conversation_summary(1).unwrap().wait().unwrap();
    assert!(rail.read.is_some());
    let remove = app
        .set_message_star(db.message_star(1, changed).unwrap().version, false)
        .unwrap();
    rail.refresh_after_accepted_mutation(&app);
    assert_ne!(rail.page, stale_page);
    assert_eq!(rail.seek.unwrap().cursor, seek.cursor);
    assert!(rail.entries.is_empty() && !rail.loaded);
    remove.wait().unwrap();
    finished(&mut rail, &app, state);
    assert_eq!(rail.entries.len(), 1);
    assert_eq!(rail.entries[0].star.message(), kept);

    let target = candidate(&rail);
    rail.accept(&app, state, true, Intent::Open(target));
    app.conversation_summary(1).unwrap().wait().unwrap();
    assert!(rail.opening.is_some());
    let restore = app
        .set_message_star(db.message_star(1, changed).unwrap().version, true)
        .unwrap();
    rail.refresh_after_accepted_mutation(&app);
    assert!(rail.opening.is_none());
    assert!(!rail.actionable(target));
    assert_eq!(rail.seek.unwrap().cursor, seek.cursor);
    restore.wait().unwrap();
    finished(&mut rail, &app, state);
    let rows: Vec<_> = rail
        .entries
        .iter()
        .map(|entry| entry.star.message())
        .collect();
    assert_eq!(rows, vec![kept, changed]);
    app.close().unwrap();
}
