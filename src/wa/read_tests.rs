//! Reading a chat on another device: receipts, app state and history, in
//! whatever order they arrive.

use super::*;
use waproto::protobuf::MessageField;
use whatsapp_rust::wacore::types::events::{
    BatchOrigin, InboundMessage, MarkChatAsReadUpdate, MessageBatch, Receipt,
};
use whatsapp_rust::wacore::types::message::MessageSource;

const PN: &str = "123@s.whatsapp.net";
const LID: &str = "999@lid";
const ME_PN: &str = "555@s.whatsapp.net";
const GROUP: &str = "55-66@g.us";

fn store() -> Store {
    Store::open(std::path::Path::new(":memory:")).unwrap()
}

fn at(secs: i64) -> whatsapp_rust::wacore::time::Timestamp {
    whatsapp_rust::wacore::time::from_secs_or_now(secs)
}

/// Run one event, returning the chats notified about.
fn run(db: &mut Store, event: Event) -> Vec<String> {
    let (ui, mut rx) = futures::channel::mpsc::unbounded();
    on_event(&event, db, &ui, &mut files::Files::default()).unwrap();
    let mut notified = Vec::new();
    while let Ok(update) = rx.try_recv() {
        if let Update::Notify(notices) = update {
            notified.extend(notices.into_iter().map(|n| n.chat_jid));
        }
    }
    notified
}

/// Live messages, as one batch: (chat, sender, from me, id, time).
fn arrive(db: &mut Store, messages: &[(&str, &str, bool, &str, i64)]) -> Vec<String> {
    let items: Vec<InboundMessage> = messages
        .iter()
        .map(|&(chat, sender, mine, id, ts)| {
            let mut info = MessageInfo::default();
            info.source.chat = chat.parse().unwrap();
            info.source.sender = sender.parse().unwrap();
            info.source.is_from_me = mine;
            info.id = id.into();
            info.timestamp = at(ts);
            InboundMessage::builder()
                .message(Arc::new(wa::Message::text(id)))
                .info(Arc::new(info))
                .build()
        })
        .collect();
    let batch = MessageBatch::builder()
        .messages(items.into())
        .origin(BatchOrigin::Live)
        .build();
    run(db, Event::Messages(batch))
}

fn from_them(db: &mut Store, ids: &[(&str, i64)]) {
    for &(id, ts) in ids {
        arrive(db, &[(PN, PN, false, id, ts)]);
    }
}

/// Our own receipt from another device, as the library hands it over.
fn read_on_phone(db: &mut Store, chat: &str, kind: ReceiptType, ids: &[&str], ts: i64) {
    let receipt = Receipt::builder()
        .message_ids(ids.iter().map(|&id| id.into()).collect())
        .source(MessageSource {
            chat: chat.parse().unwrap(),
            sender: ME_PN.parse().unwrap(),
            is_from_me: true,
            is_group: chat.ends_with("@g.us"),
            ..Default::default()
        })
        .timestamp(at(ts))
        .r#type(kind)
        .offline(true)
        .build();
    run(db, Event::Receipt(receipt));
}

fn mark(db: &mut Store, read: bool, upto: Option<i64>, made: i64) {
    let mut action = wa::sync_action_value::MarkChatAsReadAction::default();
    action.read = Some(read);
    if let Some(upto) = upto {
        let range = whatsapp_rust::message_range(upto, None, []);
        action.message_range = MessageField::some(range);
    }
    let event = MarkChatAsReadUpdate::builder()
        .jid(PN.parse().unwrap())
        .timestamp(at(made))
        .action_timestamp(at(made))
        .action(Box::new(action))
        .from_full_sync(true)
        .build();
    run(db, Event::MarkChatAsReadUpdate(event));
}

fn unread(db: &Store, chat: &str) -> u32 {
    let chats = db.chats().unwrap();
    chats.iter().find(|c| c.jid == chat).map_or(0, |c| c.unread)
}

#[test]
fn a_read_on_the_phone_clears_up_to_what_was_read() {
    for kind in [ReceiptType::ReadSelf, ReceiptType::PlayedSelf] {
        let mut db = store();
        from_them(&mut db, &[("a", 10), ("b", 20), ("c", 30)]);
        read_on_phone(&mut db, PN, kind, &["a", "b"], 100);
        assert_eq!(unread(&db, PN), 1, "c is newer than what was read");
        read_on_phone(&mut db, PN, ReceiptType::ReadSelf, &["c"], 101);
        assert_eq!(unread(&db, PN), 0);
        // An older receipt again changes nothing.
        read_on_phone(&mut db, PN, ReceiptType::ReadSelf, &["a"], 100);
        assert_eq!(unread(&db, PN), 0);
        // Nothing is left for wasabi to send receipts about.
        assert!(db.write(|w| w.take_unread(PN)).unwrap().is_empty());
    }
}

#[test]
fn a_receipt_before_its_messages_is_not_lost() {
    let mut db = store();
    read_on_phone(&mut db, PN, ReceiptType::ReadSelf, &["a", "b"], 25);
    let notified = arrive(
        &mut db,
        &[
            (PN, PN, false, "a", 10),
            (PN, PN, false, "b", 20),
            (PN, PN, false, "c", 30),
        ],
    );
    assert_eq!(unread(&db, PN), 1);
    assert_eq!(notified, [PN], "only the unread one notifies");

    // Some arrived, some not: the receipt's own time covers the rest.
    let mut db = store();
    from_them(&mut db, &[("a", 10)]);
    read_on_phone(&mut db, PN, ReceiptType::ReadSelf, &["a", "b"], 25);
    from_them(&mut db, &[("b", 20), ("c", 30)]);
    assert_eq!(unread(&db, PN), 1);
}

#[test]
fn groups_are_read_the_same_way() {
    let mut db = store();
    let (a, b) = ("1@s.whatsapp.net", "2@s.whatsapp.net");
    arrive(
        &mut db,
        &[
            (GROUP, a, false, "x", 10),
            (GROUP, b, false, "y", 20),
            (GROUP, a, false, "z", 30),
        ],
    );
    // The phone sends one receipt for each sender.
    read_on_phone(&mut db, GROUP, ReceiptType::ReadSelf, &["y"], 40);
    assert_eq!(unread(&db, GROUP), 1);
    read_on_phone(&mut db, GROUP, ReceiptType::ReadSelf, &["x"], 40);
    assert_eq!(unread(&db, GROUP), 1, "an older one takes nothing back");
    read_on_phone(&mut db, GROUP, ReceiptType::ReadSelf, &["z"], 40);
    assert_eq!(unread(&db, GROUP), 0);
}

#[test]
fn a_linked_id_and_a_phone_number_are_one_chat() {
    // Known before the receipt.
    let mut db = store();
    read_on_phone(&mut db, LID, ReceiptType::ReadSelf, &["gone"], 5);
    assert!(db.chats().unwrap().is_empty(), "a read alone lists no chat");
    db.write(|w| w.add_alias(LID, PN)).unwrap();
    from_them(&mut db, &[("a", 10)]);
    read_on_phone(&mut db, LID, ReceiptType::ReadSelf, &["a"], 20);
    assert_eq!(unread(&db, PN), 0);
    // Learned afterwards.
    let mut db = store();
    from_them(&mut db, &[("a", 10)]);
    read_on_phone(&mut db, LID, ReceiptType::ReadSelf, &["a"], 20);
    db.write(|w| w.add_alias(LID, PN)).unwrap();
    assert_eq!(unread(&db, PN), 0);
    from_them(&mut db, &[("old", 15), ("new", 30)]);
    assert_eq!(unread(&db, PN), 1);
}

#[test]
fn replying_from_the_phone_reads_what_came_before() {
    let mut db = store();
    from_them(&mut db, &[("a", 10), ("b", 20)]);
    arrive(&mut db, &[(PN, ME_PN, true, "mine", 25)]);
    assert_eq!(unread(&db, PN), 0);
    // Newer ones count, also in the same second.
    from_them(&mut db, &[("c", 25), ("d", 30)]);
    assert_eq!(unread(&db, PN), 2);
    // Arriving after what followed it, it leaves that unread.
    arrive(&mut db, &[(PN, ME_PN, true, "earlier", 28)]);
    assert_eq!(unread(&db, PN), 1);
}

#[test]
fn partial_history_keeps_its_count() {
    let mut db = store();
    from_them(&mut db, &[("a", 50)]);
    db.write(|w| w.upsert_chat(PN, None, Some(40), None, None))
        .unwrap();
    // Read, but older than anything held: how many are newer isn't known.
    db.write(|w| w.read_upto(PN, 5, 5)).unwrap();
    assert_eq!(unread(&db, PN), 40);
    // Read up to the newest held: all of them are.
    read_on_phone(&mut db, PN, ReceiptType::ReadSelf, &["a"], 60);
    assert_eq!(unread(&db, PN), 0);
}

#[test]
fn a_hand_made_unread_mark_outlives_older_reads() {
    let mut db = store();
    from_them(&mut db, &[("a", 10)]);
    read_on_phone(&mut db, PN, ReceiptType::ReadSelf, &["a"], 20);
    mark(&mut db, false, Some(10), 30);
    assert_eq!(unread(&db, PN), 1);
    // The receipt from before the mark, replayed.
    read_on_phone(&mut db, PN, ReceiptType::ReadSelf, &["a"], 20);
    assert_eq!(unread(&db, PN), 1);
    // Read again since: cleared, and the old mark stays gone.
    read_on_phone(&mut db, PN, ReceiptType::ReadSelf, &["a"], 40);
    assert_eq!(unread(&db, PN), 0);
    mark(&mut db, false, Some(10), 30);
    assert_eq!(unread(&db, PN), 0);
    // Marked here, then read by app state from the phone.
    db.write(|w| w.set_read(PN, false)).unwrap();
    assert_eq!(unread(&db, PN), 1);
    mark(&mut db, true, Some(10), chrono::Utc::now().timestamp() + 5);
    assert_eq!(unread(&db, PN), 0);
}

#[test]
fn an_early_unread_mark_survives_older_marks_reads_and_history() {
    let mut db = store();
    mark(&mut db, false, None, 50);
    mark(&mut db, false, None, 20);
    mark(&mut db, true, Some(10), 30);
    assert!(db.chats().unwrap().is_empty());
    from_them(&mut db, &[("old", 10)]);
    assert_eq!(unread(&db, PN), 1);
    assert_eq!(db.write(|w| w.history_unread(PN, 0, 10)).unwrap(), 1);
    mark(&mut db, true, Some(10), 60);
    assert_eq!(unread(&db, PN), 0);
}

#[test]
fn a_stale_read_mark_leaves_newer_messages_unread() {
    let mut db = store();
    from_them(&mut db, &[("a", 10), ("b", 20), ("c", 30)]);
    mark(&mut db, true, Some(20), 25);
    assert_eq!(unread(&db, PN), 1);
    // Without a range, it reaches to when it was made.
    mark(&mut db, true, None, 15);
    assert_eq!(unread(&db, PN), 1);
    mark(&mut db, true, None, 35);
    assert_eq!(unread(&db, PN), 0);
    // A read never adds to the count.
    mark(&mut db, true, Some(5), 6);
    assert_eq!(unread(&db, PN), 0);
}

#[test]
fn history_does_not_undo_what_happened_since() {
    let conversation = |count: u32, newest: (&str, u64)| {
        let mut key = wa::MessageKey::default();
        key.id = Some(newest.0.into());
        key.from_me = Some(false);
        let mut info = wa::WebMessageInfo::default();
        info.message_timestamp = Some(newest.1);
        info.key = MessageField::some(key);
        info.message = MessageField::some(wa::Message::text(newest.0));
        let mut entry = wa::HistorySyncMsg::default();
        entry.message = MessageField::some(info);
        let mut conv = wa::Conversation::default();
        conv.id = PN.into();
        conv.unread_count = Some(count);
        conv.messages = vec![entry];
        let mut h = wa::HistorySync::default();
        h.sync_type = wa::history_sync::HistorySyncType::Recent;
        h.conversations = vec![conv];
        h
    };
    let mut db = store();
    let sync = |db: &mut Store, h: wa::HistorySync| db.write(|w| ingest_history(w, &h)).unwrap();

    // Read on the phone after the snapshot was taken.
    read_on_phone(&mut db, PN, ReceiptType::ReadSelf, &["a"], 20);
    sync(&mut db, conversation(1, ("a", 10)));
    assert_eq!(unread(&db, PN), 0);
    // A live message newer than the snapshot stays unread.
    from_them(&mut db, &[("live", 30)]);
    sync(&mut db, conversation(0, ("a", 10)));
    assert_eq!(unread(&db, PN), 1);
}

/// The new columns and indexes arrive on a database made before them, keeping its rows.
#[test]
fn an_older_database_gains_the_read_marks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wasabi.db");
    let mut db = Store::open(&path).unwrap();
    from_them(&mut db, &[("a", 10), ("b", 20)]);
    drop(db);
    // Put it back the way version 23 left it.
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(
        "DROP INDEX hidden_by_sender;
         DROP INDEX tombstones_by_sender;
         DROP INDEX status_by_sender;
         DROP TRIGGER media_added;
         DROP TRIGGER media_removed;
         DROP TRIGGER media_replaced;
         DROP TABLE media_usage;
         DROP TRIGGER messages_fts_insert;
         DROP TRIGGER messages_fts_delete;
         DROP TRIGGER messages_fts_update;
         DROP TABLE fts_held;
         CREATE TRIGGER messages_fts_insert AFTER INSERT ON messages BEGIN
             INSERT INTO messages_fts (rowid, body) VALUES (new.row, new.body);
         END;
         CREATE TRIGGER messages_fts_delete AFTER DELETE ON messages BEGIN
             INSERT INTO messages_fts (messages_fts, rowid, body)
             VALUES ('delete', old.row, old.body);
         END;
         CREATE TRIGGER messages_fts_update AFTER UPDATE OF body ON messages BEGIN
             INSERT INTO messages_fts (messages_fts, rowid, body)
             VALUES ('delete', old.row, old.body);
             INSERT INTO messages_fts (rowid, body) VALUES (new.row, new.body);
         END;
         DROP INDEX messages_by_id;
         DROP INDEX messages_by_sender;
         DROP INDEX messages_stickers;
         DROP INDEX messages_polls;
         DROP INDEX aliases_by_canonical;
         ALTER TABLE chats DROP COLUMN background;
         ALTER TABLE chats DROP COLUMN read_upto;
         ALTER TABLE chats DROP COLUMN read_at;
         ALTER TABLE chats DROP COLUMN marked_at;
         DROP TRIGGER forget_hd;
         DROP INDEX messages_waiting;
         ALTER TABLE messages DROP COLUMN twin_of;
         ALTER TABLE messages DROP COLUMN hd;
         ALTER TABLE media_cache DROP COLUMN hd;
         DROP TABLE security_changes;
         ALTER TABLE messages DROP COLUMN reply_chat;
         PRAGMA user_version = 23;",
    )
    .unwrap();
    drop(old);
    let copy = dir.path().join("copy.db");
    std::fs::copy(&path, &copy).unwrap();

    let mut db = Store::open(&copy).unwrap();
    assert_eq!(unread(&db, PN), 2);
    read_on_phone(&mut db, PN, ReceiptType::ReadSelf, &["a", "b"], 30);
    assert_eq!(unread(&db, PN), 0);
    from_them(&mut db, &[("c", 40)]);
    // Search finds what was there before as well as what came since.
    for text in ["a", "c"] {
        assert_eq!(db.search(text, None, 10).unwrap().len(), 1);
    }
}

/// History says who in a group has read our message.
#[test]
fn history_brings_group_readers() {
    let mut key = wa::MessageKey::default();
    key.id = Some("M".into());
    key.from_me = Some(true);
    let mut receipt = wa::UserReceipt::default();
    receipt.user_jid = PN.into();
    receipt.receipt_timestamp = Some(20);
    receipt.read_timestamp = Some(30);
    let mut info = wa::WebMessageInfo::default();
    info.key = MessageField::some(key);
    info.message = MessageField::some(wa::Message::text("hello all"));
    info.message_timestamp = Some(10);
    info.user_receipt = vec![receipt];
    let mut entry = wa::HistorySyncMsg::default();
    entry.message = MessageField::some(info);
    let mut conv = wa::Conversation::default();
    conv.id = GROUP.into();
    conv.messages = vec![entry];
    let mut page = wa::HistorySync::default();
    page.conversations = vec![conv];
    let mut db = store();
    db.write(|w| ingest_history(w, &page)).unwrap();
    let row = db.messages(GROUP, None, 5).unwrap()[0].row;
    let receipts = db.receipts(row).unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(
        (receipts[0].delivered, receipts[0].read),
        (Some(20), Some(30))
    );
}
