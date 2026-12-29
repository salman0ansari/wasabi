//! How long the store takes on an account the size of a real one. Not run
//! with the other tests:
//!
//! `cargo test --locked store::bench -- --ignored --nocapture --test-threads=1`
//!
//! `MESSAGES=3000000` in front makes it an account of that many messages.
use std::hint::black_box;
use std::time::{Duration, Instant};

use waproto::protobuf::{Message as _, MessageField};
use waproto::whatsapp as wa;

use super::*;

pub(super) const CHATS: usize = 400;
/// One chat in four messages: the busy group that is open.
pub(super) const BUSY: &str = "1000-1@g.us";
const PAGE: usize = 60;

const WORDS: [&str; 16] = [
    "meeting", "tomorrow", "please", "photo", "the", "about", "lunch", "train", "thanks", "okay",
    "message", "where", "house", "number", "later", "again",
];

pub(super) fn person(n: usize) -> String {
    format!("9198{n:08}@s.whatsapp.net")
}

pub(super) fn chat(n: usize) -> String {
    match n {
        0 => BUSY.to_owned(),
        n if n % 4 == 0 => format!("1000-{n}@g.us"),
        n => person(n),
    }
}

pub(super) fn message(n: usize) -> NewMessage {
    let chat = chat(if n.is_multiple_of(4) { 0 } else { n % CHATS });
    let from_me = n.is_multiple_of(5);
    let sender = if chat.ends_with("@g.us") {
        person(n % 97)
    } else {
        chat.clone()
    };
    let mut body = (0..4 + n % 14)
        .map(|w| WORDS[(n * 7 + w * w) % WORDS.len()])
        .collect::<Vec<_>>()
        .join(" ");
    if n.is_multiple_of(9) {
        body.push_str(&format!(" @9198{:08}", n % 97));
    }
    let mut proto = wa::Message::default();
    let kind = if n.is_multiple_of(11) {
        let mut image = wa::message::ImageMessage::default();
        image.caption = Some(body.clone());
        image.jpeg_thumbnail = Some(vec![n as u8; 4000]);
        image.url = Some("https://mmg.whatsapp.net/v/t62.7118-24/file".into());
        proto.image_message = MessageField::some(image);
        Kind::Image
    } else {
        proto.conversation = Some(body.clone());
        Kind::Text
    };
    NewMessage {
        sender_jid: if from_me { ME.into() } else { sender },
        chat_jid: chat,
        msg_id: format!("3EB0{n:016X}"),
        from_me,
        ts: 1_700_000_000 + n as i64 * 30,
        kind,
        body: Some(body),
        status: Status::Sent,
        count_unread: false,
        raw: Some(proto.encode_to_vec()),
        quote: n.is_multiple_of(13).then(|| NewQuote {
            msg_id: format!("3EB0{:016X}", n.saturating_sub(4)),
            sender: Some(person(n % 97)),
            preview: "about lunch tomorrow".into(),
            chat: None,
        }),
        forwarded: false,
    }
}

/// The middle and the 95th percentile of many runs.
fn time<T>(name: &str, runs: usize, mut f: impl FnMut(usize) -> T) {
    let mut took: Vec<Duration> = (0..runs)
        .map(|n| {
            let start = Instant::now();
            black_box(f(n));
            start.elapsed()
        })
        .collect();
    took.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.;
    println!(
        "{name:<34} median {:>10.5} ms   p95 {:>10.5} ms",
        ms(took[runs / 2]),
        ms(took[(runs * 95 / 100).min(runs - 1)])
    );
}

/// A made-up account of `count` messages. Returns how long storing them took.
pub(super) fn fill(db: &mut Store, count: usize) -> Duration {
    db.write(|w| {
        for n in 0..2_000 {
            w.set_contact(&person(n), Some(&format!("Person {n}")), None)?;
        }
        for n in (0..CHATS).filter(|n| n.is_multiple_of(4)) {
            w.upsert_chat(&chat(n), Some(&format!("Group {n}")), None, None, None)?;
        }
        Ok(())
    })
    .unwrap();
    let mut took = Duration::ZERO;
    for from in (0..count).step_by(5_000) {
        // Made a part at a time: millions don't fit in memory.
        let part: Vec<NewMessage> = (from..count.min(from + 5_000)).map(message).collect();
        let start = Instant::now();
        db.import(|w| part.iter().try_for_each(|m| w.insert_message(m).map(drop)))
            .unwrap();
        took += start.elapsed();
        db.write(|w| {
            for m in part.iter().step_by(20) {
                for who in 0..3 {
                    let (chat, id, at) = (&m.chat_jid, &m.msg_id, m.ts * 1000);
                    w.react(chat, id, &person(who), false, "👍", at)?;
                }
            }
            Ok(())
        })
        .unwrap();
    }
    took
}

#[test]
#[ignore = "a benchmark"]
fn an_account_of_a_real_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wasabi.db");
    let mut db = Store::open(&path).unwrap();

    let count = std::env::var("MESSAGES").map_or(60_000, |n| n.parse().unwrap());
    let took = fill(&mut db, count);
    println!(
        "history import: {count} messages in {:.2} s ({:.0}/s), {} MB on disk",
        took.as_secs_f64(),
        count as f64 / took.as_secs_f64(),
        std::fs::metadata(&path).unwrap().len() / 1_000_000
    );

    let mut next = count;
    time("a live message, stored", 1_000, |_| {
        next += 1;
        db.write(|w| {
            let m = message(next);
            if !m.from_me {
                w.set_contact(&m.sender_jid, None, Some("Asha"))?;
            }
            w.insert_message(&m)
        })
        .unwrap()
    });

    time("looking for votes to open", 200, |_| {
        db.write(|w| w.take_poll_votes()).unwrap()
    });
    time("sending a text, to its first tick", 200, |n| {
        let id = format!("SENT{n}");
        db.write(|w| w.queue_text(BUSY, &id, "on my way", 1_800_000_000, None))
            .unwrap();
        let pending = db.write(|w| w.outbox_pending()).unwrap();
        assert_eq!(pending.len(), 1);
        db.write(|w| w.mark_attempted(pending[0].row)).unwrap();
        assert!(db.write(|w| w.server_ack(&id, true)).unwrap());
    });
    time("a receipt in a busy chat", 200, |n| {
        let ids = [format!("SENT{n}")];
        db.write(|w| w.peer_receipt(BUSY, &ids, Status::Read, 1_800_000_000))
            .unwrap()
    });
    time("learning a linked id", 200, |n| {
        db.write(|w| w.add_alias(&format!("{n}@lid"), &person(n)))
            .unwrap()
    });
    db.write(|w| {
        (0..200).try_for_each(|n| {
            let m = message(n * 100 + 1);
            w.set_starred(&m.chat_jid, &m.msg_id, true)
        })
    })
    .unwrap();

    let read = Store::open_read(&path).unwrap();
    time("the starred messages", 50, |_| read.starred(500).unwrap());
    time("the chat list", 100, |_| read.chats().unwrap());
    time("opening a chat", 200, |_| {
        read.messages(BUSY, None, PAGE).unwrap()
    });
    let first = read.messages(BUSY, None, PAGE).unwrap()[0].clone();
    time("refreshing the open chat", 200, |_| {
        read.messages_from(BUSY, (first.ts, first.row)).unwrap()
    });
    time("scrolling up a page", 200, |_| {
        read.messages(BUSY, Some((first.ts, first.row)), PAGE)
            .unwrap()
    });
    time("searching a common word", 20, |_| {
        read.search("the", None, None, 100).unwrap()
    });
    time("searching its first letters", 20, |_| {
        read.search("th", None, None, 100).unwrap()
    });
    time("searching one chat", 20, |_| {
        read.search("lunch", Some(&person(1)), None, 100).unwrap()
    });

    time("a page of found messages, deep down", 20, |_| {
        let old = 1_700_000_000 + count as i64 * 3;
        read.search("the", None, Some((old, i64::MAX)), 100)
            .unwrap()
    });
    time("the list of calls", 20, |_| {
        read.calls(false, None, 100).unwrap()
    });

    let before = read.thread_version(BUSY).unwrap();
    db.write(|w| w.set_contact(&person(1), None, Some("Asha")))
        .unwrap();
    db.write(|w| w.set_contact(&person(1), None, Some("Asha")))
        .unwrap();
    println!(
        "reloads after the same name twice: {}",
        read.thread_version(BUSY).unwrap().1 - before.1
    );
}

/// Exercise the writer in isolation, without filesystem sync latency.
/// Seed in bulk so even a version that scans the cache per insert can run it.
#[test]
#[ignore = "a benchmark"]
fn busy_chat_and_full_cache() {
    let mut db = Store::open(Path::new(":memory:")).unwrap();
    const CAP: i64 = 10_000 * 4096;
    db.import(|w| {
        w.upsert_chat(BUSY, None, Some(3), None, None)?;
        w.tx.run(
            "WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<20000)
             INSERT INTO messages(chat_jid,sender_jid,msg_id,from_me,ts,kind,raw)
             SELECT ?1, 'sender', CAST(i AS TEXT), 0, i, 'image', x'01' FROM seq",
            [BUSY],
        )?;
        w.tx.run(
            "INSERT INTO media_cache(row,used,data)
             SELECT row,row,zeroblob(4096) FROM messages WHERE row<=10000",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    time("history count, 3 unread", 100, |_| {
        assert_eq!(db.write(|w| w.history_unread(BUSY, 0, 1000)).unwrap(), 3);
    });
    time("older read, 3 unread", 100, |n| {
        db.write(|w| w.read_upto(BUSY, 1000 + n as i64, 20000))
            .unwrap()
    });
    time("cache size, 10k items", 100, |_| {
        assert_eq!(db.media_bytes().unwrap(), CAP as u64);
    });
    time("cache insert with one eviction", 100, |n| {
        let row = 10001 + n as i64;
        let key = MediaKey {
            row,
            chat: BUSY.into(),
            sender: "sender".into(),
            id: row.to_string(),
        };
        assert!(db.write(|w| w.cache_media(&key, &[1; 4096], CAP)).unwrap());
    });
    assert_eq!(db.media_bytes().unwrap(), CAP as u64);
    assert_eq!(
        db.conn
            .one("SELECT MIN(row) FROM media_cache", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        101
    );
}

#[test]
#[ignore = "a benchmark"]
fn one_status_poster() {
    let mut db = Store::open(Path::new(":memory:")).unwrap();
    db.import(|w| {
        for i in 0..1200 {
            let mut m = message(i);
            m.chat_jid = STATUS.into();
            m.from_me = false;
            m.sender_jid = person(i % 400);
            w.insert_message(&m)?;
        }
        Ok(())
    })
    .unwrap();
    time("3 posts among 1200", 100, |n| {
        let posts = db.status_posts(&person(n), 0).unwrap();
        assert_eq!(posts.len(), 3);
        posts
    });
}
