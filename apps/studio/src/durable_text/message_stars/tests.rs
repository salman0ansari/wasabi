use super::*;
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use wasabi_backend::SendText;

fn fixture(path: &Path) -> LocalApplication {
    let app = LocalApplication::start(path.to_owned()).unwrap();
    for id in [1, 2] {
        app.track_conversation(id, "Private fixture")
            .unwrap()
            .wait()
            .unwrap();
    }
    app
}

fn message(app: &LocalApplication, chat: i64, key: &str, text: &str) -> MessageId {
    app.stage_text(SendText {
        conversation: chat,
        request_key: key,
        text,
        reply_to: None,
        now_ms: 1,
    })
    .unwrap()
    .wait()
    .unwrap()
}

fn saved(app: &LocalApplication, chat: i64, id: MessageId) -> StarState {
    app.message_star(chat, id).unwrap().wait().unwrap()
}

fn set_external(app: &LocalApplication, chat: i64, id: MessageId, star: bool) {
    assert!(matches!(
        app.set_message_star(saved(app, chat, id).version, star)
            .unwrap()
            .wait()
            .unwrap(),
        StarOutcome::Applied(_)
    ));
}

fn poll(stars: &mut MessageStars, app: &LocalApplication, until: impl Fn(&MessageStars) -> bool) {
    let start = Instant::now();
    loop {
        stars.poll(app);
        if until(stars) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "SQLite star ticket did not settle"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn read_then_explicit_mutation_keeps_glyph_authoritative_and_persists_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile");
    let app = fixture(&path);
    let id = message(&app, 1, "target", "Stored target");
    let target = id as u64;
    let mut stars = MessageStars::default();
    stars.select(&app, 1, 1);

    // A forged same-message set without an authoritative probe is inert.
    stars.dispatch(&app, StarIntent::Set(target, true));
    assert!(!saved(&app, 1, id).starred);
    assert_eq!(stars.snapshot(1, 1, target).0, StarMenu::Check);

    stars.dispatch(&app, StarIntent::Probe(target));
    assert_eq!(stars.snapshot(1, 1, target).0, StarMenu::Checking);
    poll(&mut stars, &app, |stars| {
        stars.snapshot(1, 1, target).0 == StarMenu::Ready(false)
    });
    stars.dispatch(&app, StarIntent::Set(target, true));
    // Even if SQLite already committed, no green glyph before the ticket acknowledges it.
    assert_eq!(stars.snapshot(1, 1, target).0, StarMenu::Saving);
    assert!(!stars.glyph(1, 1, target));
    stars.dispatch(&app, StarIntent::Set(target, true));
    poll(&mut stars, &app, |stars| stars.glyph(1, 1, target));
    assert_eq!(saved(&app, 1, id).version.revision(), 1);
    assert!(!stars.glyph(2, 1, target));
    assert!(!stars.glyph(1, 2, target));
    app.close().unwrap();

    let reopened = fixture(&path);
    let mut stars = MessageStars::default();
    stars.select(&reopened, 1, 5);
    poll(&mut stars, &reopened, |stars| stars.glyph(1, 5, target));
    stars.dispatch(&reopened, StarIntent::Probe(target));
    poll(&mut stars, &reopened, |stars| {
        stars.snapshot(1, 5, target).0 == StarMenu::Ready(true)
    });
    stars.dispatch(&reopened, StarIntent::Set(target, false));
    assert!(stars.glyph(1, 5, target));
    poll(&mut stars, &reopened, |stars| {
        stars.snapshot(1, 5, target).0 == StarMenu::Ready(false)
    });
    assert!(!stars.glyph(1, 5, target));
    assert_eq!(saved(&reopened, 1, id).version.revision(), 2);
    reopened.close().unwrap();
}

#[test]
fn stale_same_desired_value_requires_review_and_scope_switch_cannot_borrow_a_probe() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture(&dir.path().join("profile"));
    let id = message(&app, 1, "first", "Target");
    let other = message(&app, 2, "other", "Unrelated");
    let target = id as u64;
    let mut stars = MessageStars::default();
    stars.select(&app, 1, 1);
    stars.dispatch(&app, StarIntent::Probe(target));
    poll(&mut stars, &app, |stars| {
        stars.snapshot(1, 1, target).0 == StarMenu::Ready(false)
    });
    set_external(&app, 1, id, true);
    stars.dispatch(&app, StarIntent::Set(target, true));
    poll(&mut stars, &app, |stars| {
        stars.snapshot(1, 1, target).0 == StarMenu::Ready(true)
    });
    assert_eq!(
        stars.snapshot(1, 1, target).1,
        Some("Star changed. Review the saved state.")
    );
    assert_eq!(saved(&app, 1, id).version.revision(), 1);

    stars.select(&app, 2, 2);
    assert!(!stars.glyph(2, 2, target));
    stars.dispatch(&app, StarIntent::Set(target, false));
    stars.dispatch(&app, StarIntent::Probe(target));
    poll(&mut stars, &app, |stars| {
        stars.snapshot(2, 2, target).0 == StarMenu::Retry
    });
    assert!(saved(&app, 1, id).starred);
    assert!(!saved(&app, 2, other).starred);
    app.close().unwrap();
}

#[test]
fn saved_pages_are_same_chat_exact_and_cap_older_previews_without_scanning() {
    let dir = tempfile::tempdir().unwrap();
    let app = fixture(&dir.path().join("profile"));
    let oldest = message(
        &app,
        1,
        "older-star",
        &format!("{}\nFinal", "é".repeat(110)),
    );
    set_external(&app, 1, oldest, true);
    for index in 0..PAGE {
        let message = message(&app, 1, &format!("key-{index}"), "Known fixture");
        set_external(&app, 1, message, true);
    }
    let elsewhere = message(&app, 2, "cross-chat", "Don't borrow this row");
    set_external(&app, 2, elsewhere, true);
    let wrong = app.context_around(2, elsewhere, 0).unwrap().wait().unwrap();
    assert_eq!(snippet(1, oldest, wrong), None);

    let mut stars = MessageStars::default();
    stars.select(&app, 1, 1);
    stars.dispatch(&app, StarIntent::OpenSaved);
    poll(&mut stars, &app, |stars| {
        stars
            .saved
            .as_ref()
            .is_some_and(|saved| saved.next.is_some())
    });
    let page = stars.saved.as_mut().unwrap();
    assert_eq!(page.rows.len(), PAGE);
    assert!(
        page.rows
            .iter()
            .all(|r| r.id != elsewhere && r.id != oldest)
    );
    let next = page.next.unwrap();
    page.request(&app, 1, Some(next));
    poll(&mut stars, &app, |stars| {
        stars.saved.as_ref().is_some_and(|saved| {
            saved.rows.len() == 1 && matches!(saved.rows[0].preview, Preview::Ready(_))
        })
    });
    let page = stars.saved.as_ref().unwrap();
    assert_eq!(page.rows[0].id, oldest);
    assert!(matches!(&page.rows[0].preview, Preview::Ready(label)
        if label == &format!("{}…", "é".repeat(PREVIEW_CHARS))));
    assert!(page.next.is_none());
    stars.select(&app, 2, 2);
    assert!(stars.saved.is_none());
    assert!(!stars.glyph(2, 2, oldest as u64));
    app.close().unwrap();
}

mod window;
