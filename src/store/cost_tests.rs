//! What is done all day must stay as cheap on a large account as on a small
//! one. Counted in SQLite's own steps, which are the same on every computer,
//! where time is not.
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::bench::{BUSY, CHATS, chat, fill, message, person};
use super::*;

const PAGE: usize = 60;

/// Something done, on an account with this many messages.
type Does = Rc<dyn Fn(&mut Store, usize)>;

/// What is done, how often, and the most steps each time may take.
fn everyday() -> Vec<(&'static str, u64, Does)> {
    let page = |db: &Store| db.messages(BUSY, None, PAGE).unwrap();
    vec![
        (
            "a live message",
            800,
            Rc::new(|db, count| {
                let m = message(count + 1);
                db.write(|w| w.insert_message(&m)).unwrap();
            }),
        ),
        (
            "an edit",
            1_400,
            Rc::new(|db, count| {
                let m = message(count - 4);
                db.write(|w| w.edit(&m.chat_jid, &m.sender_jid, m.from_me, &m.msg_id, "new", 1))
                    .unwrap();
            }),
        ),
        (
            "a receipt",
            400,
            Rc::new(|db, _| {
                let ids = [message(20).msg_id];
                db.write(|w| w.peer_receipt(BUSY, &ids, Status::Read, 1_800_000_000))
                    .unwrap();
            }),
        ),
        (
            "sending a text",
            1_300,
            Rc::new(|db, _| {
                db.write(|w| w.queue_text(BUSY, "SENT", "hi", 1_900_000_000, None))
                    .unwrap();
                let pending = db.write(|w| w.outbox_pending()).unwrap();
                db.write(|w| w.mark_attempted(pending[0].row)).unwrap();
                db.write(|w| w.server_ack("SENT", true)).unwrap();
            }),
        ),
        (
            "removing what disappeared",
            400,
            Rc::new(|db, _| {
                db.write(|w| w.expire(1_900_000_000)).unwrap();
            }),
        ),
        (
            "the chat list",
            100 * CHATS as u64,
            Rc::new(|db, _| {
                assert!(db.chats().unwrap().len() > CHATS / 2);
            }),
        ),
        (
            "opening a chat",
            200 * PAGE as u64,
            Rc::new(move |db, _| {
                assert_eq!(page(db).len(), PAGE);
            }),
        ),
        (
            "scrolling up",
            400 * PAGE as u64,
            Rc::new(move |db, _| {
                let first = page(db)[0].clone();
                db.messages(BUSY, Some((first.ts, first.row)), PAGE)
                    .unwrap();
            }),
        ),
        (
            "the list of calls",
            400,
            Rc::new(|db, _| {
                db.calls(false, None, 100).unwrap();
            }),
        ),
        (
            "two addresses of one person",
            800,
            Rc::new(|db, _| {
                assert!(!chat(1).ends_with("@g.us"));
                db.write(|w| w.add_alias("1@lid", &person(1))).unwrap();
            }),
        ),
    ]
}

#[test]
fn a_large_account_costs_no_more_than_a_small_one() {
    let mut costs: Vec<Vec<u64>> = Vec::new();
    for count in [4_000, 40_000] {
        let mut db = Store::open(Path::new(":memory:")).unwrap();
        fill(&mut db, count);
        let steps = Arc::new(AtomicU64::new(0));
        let counter = steps.clone();
        db.conn
            .progress_handler(
                1,
                Some(move || {
                    counter.fetch_add(1, Relaxed);
                    false
                }),
            )
            .unwrap();
        costs.push(
            everyday()
                .into_iter()
                .map(|(_, _, does)| {
                    steps.store(0, Relaxed);
                    does(&mut db, count);
                    steps.load(Relaxed)
                })
                .collect(),
        );
    }
    let mut wrong = Vec::new();
    for (i, (what, most, _)) in everyday().into_iter().enumerate() {
        let (small, large) = (costs[0][i], costs[1][i]);
        println!("{what:<30} {small:>8} steps, {large:>8} on ten times as much");
        // Trees get a little deeper; a scan would take ten times as long.
        if large > most || large > small * 2 + 100 {
            wrong.push(format!(
                "{what}: {small} steps, then {large}; at most {most}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
