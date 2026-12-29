//! Whatever order WhatsApp delivers things in, and however often, the same
//! things having happened must leave the same chats behind.
use std::collections::BTreeMap;

use super::*;
use crate::chance::{Dice, shrink};
use waproto::protobuf::MessageField;

const PN: &str = "123@s.whatsapp.net";
const LID: &str = "999@lid";
const GROUP: &str = "55-66@g.us";
const OTHER: &str = "777@s.whatsapp.net";

#[derive(Clone, Debug, PartialEq)]
enum Happened {
    /// Said by them, under one of their two addresses, or by us.
    Said {
        id: usize,
        ts: i64,
        history: bool,
        lid: bool,
    },
    Edited {
        id: usize,
        ts: i64,
        lid: bool,
    },
    Revoked {
        id: usize,
        lid: bool,
    },
    Reacted {
        id: usize,
        mine: bool,
        emoji: usize,
        ts: i64,
    },
    /// Deleted here only.
    Hidden(usize),
    /// Read on the phone, up to this time.
    Read(i64),
    /// Their two addresses turn out to be one person's.
    Known,
}

/// The first messages are in their chat, the others in a group; every third
/// is ours.
fn place(id: usize, lid: bool) -> (&'static str, &'static str, bool) {
    let them = if lid { LID } else { PN };
    let mine = id % 3 == 2;
    if id.is_multiple_of(2) {
        (them, them, mine)
    } else {
        (GROUP, if id % 4 == 1 { them } else { OTHER }, mine)
    }
}

fn info(id: &str, (chat, sender, mine): (&str, &str, bool), ts: i64) -> MessageInfo {
    let mut info = MessageInfo::default();
    info.source.chat = chat.parse().unwrap();
    info.source.sender = sender.parse().unwrap();
    info.source.is_from_me = mine;
    info.source.is_group = chat == GROUP;
    info.id = id.into();
    info.timestamp = whatsapp_rust::wacore::time::from_secs_or_now(ts);
    info
}

fn key(id: usize, mine: bool) -> MessageField<wa::MessageKey> {
    let mut key = wa::MessageKey::default();
    key.id = Some(format!("m{id}"));
    key.from_me = Some(mine);
    MessageField::some(key)
}

fn apply(db: &mut Store, what: &Happened, copy: usize) {
    let live = |db: &mut Store, message: &wa::Message, info: &MessageInfo| {
        db.write(|w| ingest_live(w, message, info)).unwrap();
    };
    match *what {
        Happened::Said {
            id,
            ts,
            history,
            lid,
        } => {
            let at = place(id, lid);
            let message = wa::Message::text(format!("words {id}"));
            if !history {
                return live(db, &message, &info(&format!("m{id}"), at, ts));
            }
            let mut entry = wa::WebMessageInfo::default();
            let mut entry_key = wa::MessageKey::default();
            entry_key.id = Some(format!("m{id}"));
            entry_key.from_me = Some(at.2);
            entry_key.remote_jid = Some(at.0.into());
            entry_key.participant = (at.0 == GROUP).then(|| at.1.into());
            entry.key = MessageField::some(entry_key);
            entry.message_timestamp = Some(ts as u64);
            entry.message = MessageField::some(message);
            let mut held = wa::HistorySyncMsg::default();
            held.message = MessageField::some(entry);
            let mut conversation = wa::Conversation::default();
            conversation.id = at.0.into();
            conversation.messages = vec![held];
            let mut history = wa::HistorySync::default();
            history.conversations = vec![conversation];
            db.write(|w| ingest_history(w, &history)).unwrap();
        }
        Happened::Edited { id, ts, lid } => {
            let mut change = wa::message::ProtocolMessage::default();
            let at = place(id, lid);
            change.key = key(id, at.2);
            change.r#type = Some(wa::message::protocol_message::Type::MessageEdit);
            change.edited_message =
                MessageField::some(wa::Message::text(format!("words {id} at {ts}")));
            change.timestamp_ms = Some(ts * 1000);
            let mut message = wa::Message::default();
            message.protocol_message = MessageField::some(change);
            live(db, &message, &info(&format!("e{id}-{ts}-{copy}"), at, ts));
        }
        Happened::Revoked { id, lid } => {
            let mut change = wa::message::ProtocolMessage::default();
            let at = place(id, lid);
            change.key = key(id, true);
            change.r#type = Some(wa::message::protocol_message::Type::Revoke);
            let mut message = wa::Message::default();
            message.protocol_message = MessageField::some(change);
            live(db, &message, &info(&format!("r{id}-{copy}"), at, 900));
        }
        Happened::Reacted {
            id,
            mine,
            emoji,
            ts,
        } => {
            let mut reaction = wa::message::ReactionMessage::default();
            let (chat, _, _) = place(id, false);
            reaction.key = key(id, true);
            reaction.text = Some(["", "👍", "❤"][emoji].into());
            reaction.sender_timestamp_ms = Some(ts);
            let mut message = wa::Message::default();
            message.reaction_message = MessageField::some(reaction);
            let from = (chat, if chat == GROUP { OTHER } else { PN }, mine);
            live(
                db,
                &message,
                &info(&format!("x{id}-{ts}-{copy}"), from, 900),
            );
        }
        Happened::Hidden(id) => {
            let (chat, sender, mine) = place(id, false);
            db.write(|w| w.hide(chat, sender, mine, &format!("m{id}")))
                .unwrap();
        }
        Happened::Read(ts) => {
            for chat in [PN, GROUP] {
                db.write(|w| w.read_upto(chat, ts, ts)).unwrap();
            }
        }
        Happened::Known => db.write(|w| w.add_alias(LID, PN)).unwrap(),
    }
}

/// What someone would see.
type Seen = BTreeMap<String, Vec<String>>;

fn play(events: &[Happened]) -> Seen {
    let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
    for (copy, what) in events.iter().enumerate() {
        apply(&mut db, what, copy);
    }
    let mut seen = Seen::new();
    for chat in db.chats().unwrap() {
        let messages = db.messages(&chat.jid, None, 1000).unwrap();
        assert!(messages.is_sorted_by_key(|m| (m.ts, m.row)));
        // Paging gives the very same.
        let (mut paged, mut before) = (Vec::new(), None);
        loop {
            let mut page = db.messages(&chat.jid, before, 3).unwrap();
            let Some(first) = page.first() else { break };
            before = Some((first.ts, first.row));
            page.append(&mut paged);
            paged = page;
        }
        assert_eq!(paged, messages);
        // The words that can be found are those that can be seen.
        for m in &messages {
            let found = db.search(
                &format!("words {}", m.msg_id.replace('m', "")),
                None,
                None,
                99,
            );
            let found = found.unwrap().iter().any(|h| h.row == m.row);
            assert_eq!(found, m.body.is_some(), "{m:?}");
        }
        let mut lines: Vec<String> = messages
            .iter()
            .map(|m| {
                let mut reactions: Vec<String> =
                    m.reactions.iter().map(|r| format!("{r:?}")).collect();
                reactions.sort();
                format!(
                    "{:03} {} {} {:?} {:?} edited={} {reactions:?}",
                    m.ts, m.msg_id, m.sender_jid, m.kind, m.body, m.edited
                )
            })
            .collect();
        // An empty chat and none at all are the same.
        if lines.is_empty() && chat.unread == 0 {
            continue;
        }
        // Those of one second keep the order they came in.
        lines.sort();
        // History doesn't count: the phone's own number comes with it.
        if !events
            .iter()
            .any(|e| matches!(e, Happened::Said { history: true, .. }))
        {
            lines.push(format!("unread {}", chat.unread));
        }
        seen.insert(chat.jid, lines);
    }
    seen
}

fn some_events(dice: &mut Dice) -> Vec<Happened> {
    let count = 2 + dice.below(8);
    let history = dice.one_in(2);
    let mut events = vec![Happened::Known];
    for id in 0..count {
        let ts = 100 + dice.below(12) as i64;
        events.push(Happened::Said {
            id,
            ts,
            history: history && dice.one_in(2),
            lid: dice.one_in(2),
        });
        for n in 0..dice.below(3) as i64 {
            events.push(Happened::Edited {
                id,
                ts: ts + 10 + n,
                lid: dice.one_in(2),
            });
        }
        for n in 0..dice.below(4) as i64 {
            events.push(Happened::Reacted {
                id,
                mine: dice.one_in(2),
                emoji: dice.below(3),
                ts: 5000 + n,
            });
        }
        if dice.one_in(6) {
            events.push(Happened::Revoked {
                id,
                lid: dice.one_in(2),
            });
        }
        if dice.one_in(8) {
            events.push(Happened::Hidden(id));
        }
    }
    if dice.one_in(2) {
        events.push(Happened::Read(100 + dice.below(12) as i64));
    }
    events
}

/// The same events in another order, some of them more than once.
fn another_way(dice: &mut Dice, events: &[Happened]) -> Vec<Happened> {
    let mut other = events.to_vec();
    for e in events {
        if dice.one_in(4) {
            other.push(e.clone());
        }
    }
    dice.shuffle(&mut other);
    other
}

/// The events as they happened: each once, in the order of `events`.
fn in_order(events: &[Happened], of: &[Happened]) -> Vec<Happened> {
    events.iter().filter(|e| of.contains(e)).cloned().collect()
}

#[test]
fn any_order_of_delivery_leaves_the_same_chats() {
    let cases = std::env::var("CASES").map_or(300, |n| n.parse().unwrap());
    for seed in 0..cases {
        let mut dice = Dice::new(seed);
        let events = some_events(&mut dice);
        let other = another_way(&mut dice, &events);
        let fails = |other: &[Happened]| play(other) != play(&in_order(&events, other));
        if fails(&other) {
            let least = shrink(&other, fails);
            panic!(
                "case {seed}: delivered as {least:#?}\ngives {:#?}\nbut in order {:#?}",
                play(&least),
                play(&in_order(&events, &least))
            );
        }
    }
}
