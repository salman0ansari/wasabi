//! Messages that disappear. Each knows when, from the timer it was sent with;
//! once that is past, nothing of it stays here, unless someone in the chat
//! chose to keep it.
use rusqlite::params;

use super::sql::Sql;
use super::{Store, Writer, is_update};
use anyhow::Result;

impl Store {
    /// When the next message is to go, in Unix seconds.
    pub fn next_expiry(&self) -> Result<Option<i64>> {
        Ok(self.conn.one(
            "SELECT MIN(expires) FROM messages
             WHERE expires IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM kept k WHERE k.chat_jid = messages.chat_jid
                                 AND k.msg_id = messages.msg_id AND k.keep)",
            [],
            |r| r.get(0),
        )?)
    }
}

impl Store {
    /// Write what the log holds into the database and empty the log, which
    /// would otherwise keep deleted text until it is next overwritten.
    pub fn checkpoint(&self) -> Result<()> {
        // Someone still reading only means that it is done later.
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }
}

impl Writer<'_> {
    /// When a message goes, if it does: `raw` says how long it lasts. One of
    /// ours is told when it is sent, see [`Self::start_timer`].
    pub(super) fn expiry_of(&self, chat: &str, ts: i64, raw: Option<&[u8]>) -> Result<Option<i64>> {
        if is_update(chat) {
            return Ok(None);
        }
        let secs = raw.and_then(crate::wa::timer_of).filter(|&s| s > 0);
        Ok(secs.map(|s| ts.saturating_add(i64::from(s))))
    }

    /// One of ours is going out, with the timer its chat has now.
    pub(super) fn start_timer(&self, row: i64) -> Result<()> {
        self.tx.run(
            "UPDATE messages SET expires = (
                 SELECT ts + CAST(value AS INTEGER) FROM meta
                 WHERE key = 'timer:' || chat_jid AND CAST(value AS INTEGER) > 0)
             WHERE row = ?1",
            [row],
        )?;
        Ok(())
    }

    /// Two chats turned out to be one: its choices move along, newest first.
    pub(super) fn merge_kept(&self, from: &str, to: &str) -> Result<()> {
        self.tx.run(
            "INSERT INTO kept SELECT ?2, msg_id, keep, ts_ms FROM kept WHERE chat_jid = ?1
             ON CONFLICT (chat_jid, msg_id) DO UPDATE
                 SET keep = excluded.keep, ts_ms = excluded.ts_ms
                 WHERE excluded.ts_ms > kept.ts_ms",
            params![from, to],
        )?;
        self.tx
            .run("DELETE FROM kept WHERE chat_jid = ?1", [from])?;
        Ok(())
    }

    /// Whether this message was kept by someone in the chat.
    pub(super) fn is_kept(&self, chat: &str, msg_id: &str) -> Result<bool> {
        Ok(self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM kept WHERE chat_jid = ?1 AND msg_id = ?2 AND keep)",
            [chat, msg_id],
            |r| r.get(0),
        )?)
    }

    /// Someone kept a message, or no longer does. It may not be here yet, and
    /// an older choice never replaces a newer one.
    pub fn keep(&self, chat: &str, msg_id: &str, keep: bool, ts_ms: i64) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT INTO kept (chat_jid, msg_id, keep, ts_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (chat_jid, msg_id) DO UPDATE
                 SET keep = excluded.keep, ts_ms = excluded.ts_ms
                 WHERE excluded.ts_ms >= kept.ts_ms",
            params![chat, msg_id, keep, ts_ms],
        )?;
        Ok(())
    }

    /// Remove what has disappeared by `now`. Returns how many messages.
    pub fn expire(&self, now: i64) -> Result<usize> {
        self.drop_old_edits(now)?;
        let due: Vec<(i64, String, String)> = self
            .tx
            .prepare_cached(
                "SELECT row, chat_jid, msg_id FROM messages m
                 WHERE expires IS NOT NULL AND expires <= ?1
                   AND NOT EXISTS (SELECT 1 FROM kept k WHERE k.chat_jid = m.chat_jid
                                     AND k.msg_id = m.msg_id AND k.keep)",
            )?
            .query_map([now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut chats: Vec<&str> = Vec::new();
        for (row, chat, id) in &due {
            for table in ["stars", "pins"] {
                self.tx.run(
                    &format!("DELETE FROM {table} WHERE chat_jid = ?1 AND msg_id = ?2"),
                    params![chat, id],
                )?;
            }
            self.tx.run("DELETE FROM messages WHERE row = ?1", [row])?;
            if chats.last() != Some(&chat.as_str()) {
                chats.push(chat);
            }
        }
        chats.sort_unstable();
        chats.dedup();
        for chat in chats {
            self.forget_dangling(chat)?;
        }
        Ok(due.len())
    }

    /// Find when the messages saved before wasabi knew about it go.
    pub(super) fn find_expiries(&self) -> Result<()> {
        let mut found = Vec::new();
        let mut read = self
            .tx
            .prepare_cached("SELECT row, chat_jid, ts, raw FROM messages WHERE raw IS NOT NULL")?;
        let mut rows = read.query([])?;
        while let Some(r) = rows.next()? {
            let chat = r.get_ref(1)?.as_str()?;
            let raw = r.get_ref(3)?.as_blob()?;
            if let Some(at) = self.expiry_of(chat, r.get(2)?, Some(raw))? {
                found.push((r.get::<_, i64>(0)?, at));
            }
        }
        for (row, at) in found {
            self.tx.run(
                "UPDATE messages SET expires = ?2 WHERE row = ?1",
                params![row, at],
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use waproto::protobuf::{Message as _, MessageField};
    use whatsapp_rust::waproto;
    use whatsapp_rust::waproto::whatsapp as wa;

    const A: &str = "111@s.whatsapp.net";
    const A_LID: &str = "999@lid";
    const DAY: i64 = 86_400;

    fn timed(id: &str, ts: i64, text: &str, secs: u32) -> NewMessage {
        let mut context = wa::ContextInfo::default();
        context.expiration = Some(secs);
        let mut body = wa::message::ExtendedTextMessage::default();
        body.text = Some(text.into());
        body.context_info = MessageField::some(context);
        let mut message = wa::Message::default();
        message.extended_text_message = MessageField::some(body);
        NewMessage {
            chat_jid: A.into(),
            sender_jid: A.into(),
            msg_id: id.into(),
            from_me: false,
            ts,
            kind: Kind::Text,
            body: Some(text.into()),
            status: Status::Delivered,
            count_unread: true,
            raw: Some(message.encode_to_vec()),
            quote: None,
            forwarded: false,
        }
    }

    fn open() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("t.db")).unwrap();
        (dir, store)
    }

    fn ids(s: &Store) -> Vec<String> {
        let all = s.messages(A, None, 50).unwrap();
        all.into_iter().map(|m| m.msg_id).collect()
    }

    #[test]
    fn a_message_goes_when_its_time_is_up_and_takes_everything_along() {
        let (_dir, mut s) = open();
        let now = chrono::Utc::now().timestamp();
        s.write(|w| {
            w.insert_message(&timed("day", now, "gone tomorrow", DAY as u32))?;
            w.insert_message(&timed("week", now, "here for a week", 7 * DAY as u32))?;
            w.insert_message(&timed("ever", now, "stays", 0))?;
            w.react(A, "day", A, false, "\u{1f44d}", now * 1000)?;
            w.set_starred(A, "day", true)
        })
        .unwrap();
        assert_eq!(s.next_expiry().unwrap(), Some(now + DAY));
        assert_eq!(s.write(|w| w.expire(now + DAY - 1)).unwrap(), 0);
        assert_eq!(s.write(|w| w.expire(now + DAY)).unwrap(), 1);
        assert_eq!(ids(&s).len(), 2);
        assert!(s.search("tomorrow", None, None, 10).unwrap().is_empty());
        assert!(s.starred(10).unwrap().is_empty());
        assert_eq!(s.chats().unwrap()[0].unread, 2);
        let left: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM reactions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
        assert_eq!(s.next_expiry().unwrap(), Some(now + 7 * DAY));
        assert_eq!(s.write(|w| w.expire(i64::MAX)).unwrap(), 1);
        assert_eq!((ids(&s).len(), s.next_expiry().unwrap()), (1, None));
    }

    #[test]
    fn what_has_disappeared_does_not_come_back_with_history() {
        let (_dir, mut s) = open();
        let old = chrono::Utc::now().timestamp() - 2 * DAY;
        let new = s.write(|w| w.insert_message(&timed("old", old, "hi", DAY as u32)));
        assert!(!new.unwrap());
        assert!(ids(&s).is_empty());
    }

    #[test]
    fn a_kept_message_stays_until_it_is_no_longer_kept() {
        let (_dir, mut s) = open();
        let old = chrono::Utc::now().timestamp() - 2 * DAY;
        // The choice may come first, and under the person's other address.
        s.write(|w| {
            w.keep(A_LID, "old", true, 10)?;
            w.add_alias(A_LID, A)?;
            w.insert_message(&timed("old", old, "hi", DAY as u32))
        })
        .unwrap();
        assert_eq!(s.write(|w| w.expire(i64::MAX)).unwrap(), 0);
        assert_eq!((ids(&s).len(), s.next_expiry().unwrap()), (1, None));
        // One from before doesn't undo it.
        s.write(|w| w.keep(A, "old", false, 5)).unwrap();
        assert_eq!(s.write(|w| w.expire(i64::MAX)).unwrap(), 0);
        s.write(|w| w.keep(A, "old", false, 20)).unwrap();
        assert_eq!(s.write(|w| w.expire(i64::MAX)).unwrap(), 1);
    }

    #[test]
    fn ours_follow_the_chats_timer_from_when_they_are_sent() {
        let (_dir, mut s) = open();
        let now = chrono::Utc::now().timestamp();
        s.write(|w| w.set_timer(A, DAY as u32)).unwrap();
        s.write(|w| w.queue_text(A, "mine", "hello", now, None))
            .unwrap();
        // Waiting to be sent: nobody has it yet, so it isn't counting.
        assert_eq!(s.next_expiry().unwrap(), None);
        let row = s.write(|w| w.outbox_pending()).unwrap()[0].row;
        s.write(|w| w.mark_attempted(row)).unwrap();
        assert_eq!(s.next_expiry().unwrap(), Some(now + DAY));
    }

    #[test]
    fn nothing_of_it_is_left_in_the_files() {
        let (dir, mut s) = open();
        let now = chrono::Utc::now().timestamp();
        let word = "xylophonesecret";
        s.write(|w| {
            for i in 0..50 {
                let text = format!("{word} number {i} with some more words around it");
                w.insert_message(&timed(&format!("m{i}"), now, &text, DAY as u32))?;
            }
            Ok(())
        })
        .unwrap();
        s.checkpoint().unwrap();
        let found = |dir: &tempfile::TempDir| {
            std::fs::read_dir(dir.path()).unwrap().any(|f| {
                let bytes = std::fs::read(f.unwrap().path()).unwrap();
                bytes.windows(9).any(|w| w == &word.as_bytes()[..9])
            })
        };
        assert!(found(&dir));
        assert_eq!(s.write(|w| w.expire(i64::MAX)).unwrap(), 50);
        s.checkpoint().unwrap();
        assert!(!found(&dir), "its words are still in the database");
    }
}
