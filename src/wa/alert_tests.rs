//! Who is told about reactions, Status posts, sent messages and security
//! codes, going through the events as WhatsApp hands them over.

use super::*;
use crate::store::{About, Notice};
use waproto::protobuf::MessageField;
use whatsapp_rust::wacore::types::events::{BatchOrigin, InboundMessage, MessageBatch};

const ME_PN: &str = "555@s.whatsapp.net";
const PN: &str = "123@s.whatsapp.net";
const LID: &str = "999@lid";
const STATUS: &str = crate::store::STATUS;

fn store() -> Store {
    Store::open(std::path::Path::new(":memory:")).unwrap()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// One live message, returning what would be notified about.
fn arrive(
    db: &mut Store,
    chat: &str,
    sender: &str,
    id: &str,
    ts: i64,
    message: wa::Message,
) -> Vec<Notice> {
    deliver(db, vec![inbound(chat, sender, id, ts, message)])
}

fn inbound(chat: &str, sender: &str, id: &str, ts: i64, message: wa::Message) -> InboundMessage {
    let mut info = MessageInfo::default();
    info.source.chat = chat.parse().unwrap();
    info.source.sender = sender.parse().unwrap();
    info.source.is_from_me = sender == ME_PN;
    info.id = id.into();
    info.timestamp = whatsapp_rust::wacore::time::from_secs_or_now(ts);
    InboundMessage::builder()
        .message(Arc::new(message))
        .info(Arc::new(info))
        .build()
}

fn deliver(db: &mut Store, messages: Vec<InboundMessage>) -> Vec<Notice> {
    let batch = MessageBatch::builder()
        .messages(messages.into())
        .origin(BatchOrigin::Live)
        .build();
    let (ui, mut rx) = futures::channel::mpsc::unbounded();
    on_event(
        &Event::Messages(batch),
        db,
        &ui,
        &mut files::Files::default(),
    )
    .unwrap();
    let mut notices = Vec::new();
    while let Ok(update) = rx.try_recv() {
        if let Update::Notify(n) = update {
            notices.extend(n);
        }
    }
    notices
}

fn key(chat: &str, id: &str) -> wa::MessageKey {
    let mut key = wa::MessageKey::default();
    key.remote_jid = Some(chat.into());
    key.id = Some(id.into());
    key.from_me = Some(true);
    key
}

fn reaction(chat: &str, id: &str, emoji: &str, ts_ms: i64) -> wa::Message {
    let mut r = wa::message::ReactionMessage::default();
    r.key = MessageField::some(key(chat, id));
    r.text = Some(emoji.into());
    r.sender_timestamp_ms = Some(ts_ms);
    let mut message = wa::Message::default();
    message.reaction_message = MessageField::some(r);
    message
}

fn revoke(chat: &str, id: &str) -> wa::Message {
    let mut p = wa::message::ProtocolMessage::default();
    p.key = MessageField::some(key(chat, id));
    p.r#type = Some(wa::message::protocol_message::Type::Revoke);
    let mut message = wa::Message::default();
    message.protocol_message = MessageField::some(p);
    message
}

#[test]
fn deleted_messages_do_not_notify_in_either_delivery_order() {
    let mut db = store();
    let t = now();
    let original = |id| inbound(PN, PN, id, t, wa::Message::text("private"));
    let deletion = |id| inbound(PN, PN, "revoke", t + 1, revoke(PN, id));
    assert!(deliver(&mut db, vec![deletion("a")]).is_empty());
    assert!(deliver(&mut db, vec![original("a")]).is_empty());
    let notices = deliver(&mut db, vec![original("b"), deletion("b"), original("c")]);
    assert_eq!(notices.len(), 1);
    let messages = db.messages(PN, None, 10).unwrap();
    assert_eq!(messages.len(), 3);
    assert!(messages[..2].iter().all(|m| m.kind == Kind::Deleted));
}

#[test]
fn a_reaction_to_ours_is_told_once() {
    let mut db = store();
    let t = now();
    arrive(&mut db, PN, ME_PN, "mine", t, wa::Message::text("see you"));
    arrive(&mut db, PN, PN, "theirs", t, wa::Message::text("ok"));

    let first = arrive(&mut db, PN, PN, "r1", t, reaction(PN, "mine", "😂", 1000));
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].about, About::Reaction("😂".into()));
    assert_eq!(first[0].text, "see you");
    assert_eq!(first[0].chat_jid, PN);
    // The same one again, and redelivered later.
    for ts_ms in [1000, 2000] {
        assert!(arrive(&mut db, PN, PN, "r1", t, reaction(PN, "mine", "😂", ts_ms)).is_empty());
    }
    // Taken back: silence. A different one after that is new.
    assert!(arrive(&mut db, PN, PN, "r2", t, reaction(PN, "mine", "", 3000)).is_empty());
    let again = arrive(&mut db, PN, PN, "r3", t, reaction(PN, "mine", "👍", 4000));
    assert_eq!(again.len(), 1);
    // An older one arriving late changes nothing.
    assert!(arrive(&mut db, PN, PN, "r4", t, reaction(PN, "mine", "❤️", 1500)).is_empty());
    // Ours, theirs' message, and one we don't hold.
    assert!(
        arrive(
            &mut db,
            PN,
            ME_PN,
            "r5",
            t,
            reaction(PN, "mine", "🙏", 5000)
        )
        .is_empty()
    );
    assert!(arrive(&mut db, PN, PN, "r6", t, reaction(PN, "theirs", "🙏", 6000)).is_empty());
    assert!(arrive(&mut db, PN, PN, "r7", t, reaction(PN, "gone", "🙏", 7000)).is_empty());
    // A muted chat says nothing.
    db.write(|w| w.set_muted(PN, -1)).unwrap();
    assert!(arrive(&mut db, PN, PN, "r8", t, reaction(PN, "mine", "😮", 8000)).is_empty());
}

#[test]
fn a_new_status_is_told() {
    let mut db = store();
    let t = now();
    let posted = arrive(&mut db, STATUS, PN, "s1", t, wa::Message::text("hello"));
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].about, About::Status);
    assert_eq!(posted[0].chat_jid, STATUS);
    assert_eq!(posted[0].text, "hello");
    // Delivered again, ours, too old to still show, or deleted.
    assert!(arrive(&mut db, STATUS, PN, "s1", t, wa::Message::text("hello")).is_empty());
    assert!(arrive(&mut db, STATUS, ME_PN, "s2", t, wa::Message::text("mine")).is_empty());
    let old = t - 90_000;
    assert!(arrive(&mut db, STATUS, PN, "s3", old, wa::Message::text("old")).is_empty());
    assert!(arrive(&mut db, STATUS, PN, "s1", t, revoke(STATUS, "s1")).is_empty());
    assert!(db.status_notice(PN, "s1").unwrap().is_none());
    // Muted on the phone, then unmuted.
    db.write(|w| w.set_status_muted(PN, true)).unwrap();
    assert!(arrive(&mut db, STATUS, PN, "s4", t, wa::Message::text("shh")).is_empty());
    db.write(|w| w.set_status_muted(PN, false)).unwrap();
    assert_eq!(
        arrive(&mut db, STATUS, PN, "s5", t, wa::Message::text("back")).len(),
        1
    );
}

#[test]
fn a_security_change_is_noted_only_in_a_chat_we_have() {
    let mut db = store();
    let t = now();
    assert!(!db.write(|w| w.security_changed(PN, None, t)).unwrap());
    arrive(&mut db, PN, PN, "a", t - 50, wa::Message::text("hi"));
    let before = db.chats().unwrap();
    let version = db.thread_version(PN).unwrap();
    // Known to us by the number that came with the linked id.
    assert!(db.write(|w| w.security_changed(LID, Some(PN), t)).unwrap());
    // The same change reported a second way.
    assert!(!db.write(|w| w.security_changed(PN, None, t + 5)).unwrap());
    assert_eq!(db.security_changes(PN).unwrap(), [t]);
    // The open chat reloads; unread, order and preview stay.
    assert_ne!(db.thread_version(PN).unwrap(), version);
    assert_eq!(db.chats().unwrap(), before);
    assert_eq!(db.messages(PN, None, 10).unwrap().len(), 1);
    // It goes with the chat's merge and with a clear.
    db.write(|w| w.add_alias(PN, LID)).unwrap();
    assert_eq!(db.security_changes(LID).unwrap(), [t]);
    db.write(|w| w.clear_chat(LID, t, false)).unwrap();
    assert!(db.security_changes(LID).unwrap().is_empty());
}

#[test]
fn only_a_message_waiting_here_counts_as_sent() {
    let mut db = store();
    let row = db
        .write(|w| {
            w.queue_text(PN, "out", "hi", now(), None)?;
            Ok(w.outbox_pending()?[0].row)
        })
        .unwrap();
    db.write(|w| w.mark_attempted(row)).unwrap();
    assert!(!db.write(|w| w.server_ack("other", true)).unwrap());
    assert!(db.write(|w| w.server_ack("out", true)).unwrap());
    // Said again.
    assert!(!db.write(|w| w.server_ack("out", true)).unwrap());
}
