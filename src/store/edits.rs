//! Edited messages. An edit can arrive before its message, and an older one
//! after a newer.
use super::*;

/// How long an edit waits for its message, which is as long as WhatsApp
/// keeps what couldn't be delivered.
const WAIT_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// An edit found under an address that is about to go.
pub(super) struct Moved {
    chat: String,
    sender: String,
    id: String,
    body: Option<String>,
    ts_ms: i64,
}

impl Writer<'_> {
    /// Replace a message's text with its edited version, now or once it
    /// arrives. Deleted messages stay deleted, and an older edit never
    /// replaces a newer one.
    pub fn edit(
        &self,
        chat: &str,
        sender: &str,
        from_me: bool,
        msg_id: &str,
        body: &str,
        ts_ms: i64,
    ) -> Result<()> {
        let chat = self.resolve(chat)?;
        let sender = self.author(sender, from_me)?;
        let newest = self.tx.run(
            "INSERT INTO edits (chat_jid, sender_jid, msg_id, body, ts_ms)
             SELECT ?1, ?2, ?3, ?4, ?5
             WHERE NOT EXISTS (SELECT 1 FROM tombstones
                     WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3)
               AND NOT EXISTS (SELECT 1 FROM hidden
                     WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3)
             ON CONFLICT (chat_jid, sender_jid, msg_id) DO UPDATE
                 SET body = excluded.body, ts_ms = excluded.ts_ms
                 WHERE excluded.ts_ms >= edits.ts_ms",
            params![chat, sender, msg_id, body, ts_ms],
        )?;
        if newest > 0 {
            self.apply_edit(&chat, &sender, msg_id)?;
        }
        Ok(())
    }

    /// Give a message that is here the edit that waits for it. Its text is
    /// then kept in one place only.
    pub(super) fn apply_edit(&self, chat: &str, sender: &str, msg_id: &str) -> Result<()> {
        let waiting: Option<String> = self
            .tx
            .one(
                "SELECT e.body FROM edits e JOIN messages m USING (chat_jid, sender_jid, msg_id)
                 WHERE e.chat_jid = ?1 AND e.sender_jid = ?2 AND e.msg_id = ?3
                   AND e.body IS NOT NULL",
                params![chat, sender, msg_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(body) = waiting else { return Ok(()) };
        self.tx.run(
            "UPDATE messages SET body = ?4, edited = 1
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3
               AND kind NOT IN ('deleted', 'view_once')",
            params![chat, sender, msg_id, body],
        )?;
        self.tx.run(
            "UPDATE edits SET body = NULL
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3",
            params![chat, sender, msg_id],
        )?;
        Ok(())
    }

    /// The message is deleted, and its words with it.
    pub(super) fn drop_edit(&self, chat: &str, sender: &str, msg_id: &str) -> Result<()> {
        self.tx.run(
            "DELETE FROM edits WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3",
            params![chat, sender, msg_id],
        )?;
        Ok(())
    }

    pub(super) fn drop_old_edits(&self, now: i64) -> Result<()> {
        self.tx.run(
            "DELETE FROM edits WHERE ts_ms < ?1",
            [now.saturating_mul(1000) - WAIT_MS],
        )?;
        Ok(())
    }

    /// Take the edits known under `from`, before its messages merge with
    /// those of `to`: only one copy of each stays, which may be the one that
    /// wasn't edited. With them those that wait under `to`, whose messages
    /// may be among the ones that come.
    pub(super) fn take_edits(&self, from: &str, to: &str) -> Result<Vec<Moved>> {
        let taken = self
            .tx
            .prepare_cached(
                "SELECT e.chat_jid, e.sender_jid, e.msg_id, COALESCE(e.body, m.body), e.ts_ms
                 FROM edits e LEFT JOIN messages m USING (chat_jid, sender_jid, msg_id)
                 WHERE e.chat_jid = ?1 OR e.sender_jid = ?1
                    OR (e.chat_jid = ?2 OR e.sender_jid = ?2) AND e.body IS NOT NULL",
            )?
            .query_map([from, to], |r| {
                Ok(Moved {
                    chat: r.get(0)?,
                    sender: r.get(1)?,
                    id: r.get(2)?,
                    body: r.get(3)?,
                    ts_ms: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        self.tx.run(
            "DELETE FROM edits WHERE chat_jid = ?1 OR sender_jid = ?1
                OR (chat_jid = ?2 OR sender_jid = ?2) AND body IS NOT NULL",
            [from, to],
        )?;
        Ok(taken)
    }

    pub(super) fn put_edits(&self, moved: Vec<Moved>) -> Result<()> {
        for m in moved {
            if let Some(body) = m.body {
                self.edit(&m.chat, &m.sender, m.sender == ME, &m.id, &body, m.ts_ms)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{A, A_LID, msg, store};
    use super::*;

    fn left(s: &Store) -> Vec<Option<String>> {
        let mut read = s.conn.prepare("SELECT body FROM edits").unwrap();
        let rows = read.query_map([], |r| r.get(0)).unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    fn body(s: &Store) -> (Option<String>, bool) {
        let m = s.messages(A, None, 9).unwrap().remove(0);
        (m.body, m.edited)
    }

    #[test]
    fn an_edit_waits_for_its_message_and_the_newest_wins() {
        let mut s = store();
        s.write(|w| {
            w.edit(A, A, false, "1", "newest", 20)?;
            w.edit(A, A, false, "1", "older", 10)
        })
        .unwrap();
        assert_eq!(left(&s), [Some("newest".into())]);
        s.write(|w| w.insert_message(&msg(A, A, "1", 5, "first")))
            .unwrap();
        assert_eq!(body(&s), (Some("newest".into()), true));
        // Its words aren't kept twice, and an older edit still loses.
        assert_eq!(left(&s), [None]);
        s.write(|w| w.edit(A, A, false, "1", "older", 10)).unwrap();
        assert_eq!(body(&s).0.as_deref(), Some("newest"));
    }

    #[test]
    fn a_deleted_messages_edits_are_not_kept() {
        let mut s = store();
        s.write(|w| {
            w.edit(A, A, false, "1", "secret", 10)?;
            w.revoke(A, A, false, "1")?;
            w.edit(A, A, false, "1", "secret", 11)?;
            w.edit(A, A, false, "2", "secret", 10)?;
            w.hide(A, A, false, "2")?;
            w.edit(A, A, false, "2", "secret", 11)
        })
        .unwrap();
        assert!(left(&s).is_empty());
        // One whose message never comes doesn't wait for ever.
        s.write(|w| w.edit(A, A, false, "3", "secret", 0)).unwrap();
        s.write(|w| w.expire(31 * 86_400)).unwrap();
        assert!(left(&s).is_empty());
    }

    #[test]
    fn an_edit_finds_its_message_under_the_other_address() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A_LID, A_LID, "1", 5, "first"))?;
            w.edit(A, A, false, "1", "changed", 10)?;
            w.add_alias(A_LID, A)
        })
        .unwrap();
        assert_eq!(body(&s), (Some("changed".into()), true));
    }

    #[test]
    fn an_unread_message_deleted_here_leaves_the_count() {
        let mut s = store();
        let unread = |s: &Store| s.chats().unwrap()[0].unread;
        s.write(|w| {
            for (id, ts) in [("1", 5), ("2", 6), ("3", 7)] {
                w.insert_message(&msg(A, A, id, ts, "first"))?;
            }
            w.read_upto(A, 5, 5)
        })
        .unwrap();
        assert_eq!(unread(&s), 2);
        s.write(|w| w.hide(A, A, false, "1")).unwrap();
        assert_eq!(unread(&s), 2, "that one was read");
        s.write(|w| w.hide(A, A, false, "3")).unwrap();
        s.write(|w| w.hide(A, A, false, "3")).unwrap();
        assert_eq!(unread(&s), 1);
    }
}
