use super::*;
use whatsapp_rust::wacore::types::events::{BatchOrigin, InboundMessage, MessageBatch};

const A: &str = "123@s.whatsapp.net";

fn says(id: usize, words: usize) -> Arc<Event> {
    let mut info = MessageInfo::default();
    info.source.chat = A.parse().unwrap();
    info.source.sender = A.parse().unwrap();
    info.id = format!("m{id}").into();
    info.timestamp = whatsapp_rust::wacore::time::from_secs_or_now(1000 + id as i64);
    let text = format!("{id} {}", "word ".repeat(words));
    let message = InboundMessage::builder()
        .message(Arc::new(wa::Message::text(text)))
        .info(Arc::new(info))
        .build();
    Arc::new(Event::Messages(
        MessageBatch::builder()
            .messages(vec![message].into())
            .origin(BatchOrigin::Live)
            .build(),
    ))
}

#[tokio::test(flavor = "current_thread")]
async fn what_comes_while_the_disk_is_full_is_saved_later_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("app.db")).unwrap();
    let (ui, mut told) = futures::channel::mpsc::unbounded();
    let mut files = files::Files::default();
    let mut held = held::Held::default();
    store.room(100);
    let mut failures = 0;
    for id in 0..60 {
        // Later ones are short, and might fit where a long one didn't.
        let event = says(id, if id < 40 { 800 } else { 1 });
        if let Err(e) = held.event(&event, &mut store, &ui, &mut files) {
            assert!(held::passes(&e), "{e:#}");
            failures += 1;
        }
    }
    assert_eq!(failures, 1, "the others wait behind the first");
    let saved = store.messages(A, None, 100).unwrap().len();
    assert!(saved > 0 && saved < 40, "{saved}");
    assert!(held.next().is_some());
    assert!(!held.retry(&mut store, &ui, &mut files), "still full");

    // The session ends meanwhile, with one more that nobody looked at.
    let (tx, mut unseen) = unbounded_channel();
    tx.send(says(60, 1)).unwrap();
    tx.send(Arc::new(Event::Connected(
        whatsapp_rust::wacore::types::events::Connected::builder().build(),
    )))
    .unwrap();
    held.keep(&mut unseen);

    store.room(100_000);
    assert!(held.retry(&mut store, &ui, &mut files));
    assert!(held.next().is_none());
    let ids: Vec<String> = store
        .messages(A, None, 100)
        .unwrap()
        .into_iter()
        .map(|m| m.msg_id)
        .collect();
    assert_eq!(ids, (0..=60).map(|n| format!("m{n}")).collect::<Vec<_>>());
    assert_eq!(store.chats().unwrap()[0].unread, 61);
    let mut notified = 0;
    while let Ok(update) = told.try_recv() {
        assert!(!matches!(update, Update::Link(_)), "of an old connection");
        if let Update::Notify(n) = update {
            notified += n.len();
        }
    }
    assert_eq!(notified, 61, "each told of once");
}

#[test]
fn only_trouble_with_the_disk_passes() {
    let error = |code| {
        anyhow::Error::from(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            None,
        ))
        .context("save")
    };
    assert!(held::passes(&error(rusqlite::ffi::SQLITE_FULL)));
    assert!(held::passes(&error(rusqlite::ffi::SQLITE_IOERR_WRITE)));
    assert!(!held::passes(&error(rusqlite::ffi::SQLITE_CONSTRAINT)));
    assert!(!held::passes(&anyhow::anyhow!("bad chat address")));
}
