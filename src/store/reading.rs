//! What has been read, here, on another device or by others.
use super::*;

impl Store {
    /// Who has our message in this row: each member with when it was
    /// delivered and read (unix seconds), those who read it first.
    pub fn receipts(&self, row: i64) -> Result<Vec<MemberReceipt>> {
        let mut out: Vec<MemberReceipt> = self
            .conn
            .prepare_cached(
                "SELECT COALESCE(a.canonical, r.member), COALESCE(ct.full_name, ct.push_name),
                        MIN(r.delivered), MIN(COALESCE(r.read, r.played))
                 FROM messages m
                 JOIN receipts r ON r.chat_jid = m.chat_jid AND r.msg_id = m.msg_id
                 LEFT JOIN aliases a ON a.alias = r.member
                 LEFT JOIN contacts ct ON ct.jid = COALESCE(a.canonical, r.member)
                 WHERE m.row = ?1 AND m.sender_jid = 'me'
                   AND NOT EXISTS (SELECT 1 FROM meta WHERE key IN ('own_pn', 'own_lid')
                       AND value IN (r.member, a.canonical))
                 GROUP BY COALESCE(a.canonical, r.member)",
            )?
            .query_map([row], |r| {
                let jid: String = r.get(0)?;
                let name: Option<String> = r.get(1)?;
                Ok(MemberReceipt {
                    name: name.unwrap_or_else(|| display_jid(&jid)),
                    jid,
                    delivered: r.get(2)?,
                    read: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        out.sort_by_key(|r| {
            (
                r.read.is_none(),
                std::cmp::Reverse(r.read),
                r.name.to_lowercase(),
            )
        });
        Ok(out)
    }
}

impl Writer<'_> {
    /// Clear a chat's unread count. Returns the unread messages as
    /// (sender, id) pairs, for read receipts.
    pub fn take_unread(&self, chat: &str) -> Result<Vec<(String, String)>> {
        let chat = self.resolve(chat)?;
        let unread: i64 = self
            .tx
            .one("SELECT unread FROM chats WHERE jid = ?1", [&chat], |r| {
                r.get(0)
            })
            .optional()?
            .unwrap_or(0);
        if unread <= 0 {
            return Ok(Vec::new());
        }
        let ids = self
            .tx
            .prepare_cached(
                "SELECT sender_jid, msg_id FROM messages
                 WHERE chat_jid = ?1 AND from_me = 0
                 ORDER BY ts DESC, row DESC LIMIT ?2",
            )?
            .query_map(params![chat, unread], |r| Ok((r.get(0)?, r.get(1)?)))?
            // Our own call lines are counted, but aren't messages to
            // send receipts for.
            .filter(|r: &rusqlite::Result<(String, String)>| {
                !matches!(r, Ok((_, id)) if id.starts_with(crate::calls::RECORD_ID))
            })
            .collect::<rusqlite::Result<_>>()?;
        self.tx
            .run("UPDATE chats SET unread = 0 WHERE jid = ?1", [&chat])?;
        // Remember it, so a later history sync can't bring the count back.
        if !is_update(&chat) {
            self.tx.run(
                "UPDATE chats SET marked_at = 0, read_at = MAX(read_at, ?2),
                     read_upto = MAX(read_upto, COALESCE(
                         (SELECT MAX(ts) FROM messages WHERE chat_jid = ?1), 0))
                 WHERE jid = ?1",
                params![chat, chrono::Utc::now().timestamp()],
            )?;
        }
        Ok(ids)
    }

    /// Another of our devices read these messages at `at`. It may say so
    /// before the messages arrive: then everything up to `at` is read.
    pub fn read_elsewhere(&self, chat: &str, ids: &[String], at: i64) -> Result<()> {
        let chat = self.resolve(chat)?;
        let mut newest = 0;
        for id in ids {
            let ts: Option<i64> = self.tx.one(
                "SELECT MAX(ts) FROM messages WHERE chat_jid = ?1 AND msg_id = ?2",
                params![chat, id],
                |r| r.get(0),
            )?;
            let Some(ts) = ts else {
                newest = at;
                break;
            };
            newest = newest.max(ts);
        }
        self.read_upto(&chat, newest, at)
    }

    /// Everything up to the message time `upto` was read at `at`. This only
    /// ever lowers the unread count.
    pub fn read_upto(&self, chat: &str, upto: i64, at: i64) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT INTO chats (jid) VALUES (?1) ON CONFLICT (jid) DO NOTHING",
            [&chat],
        )?;
        self.tx.run(
            "UPDATE chats SET read_upto = MAX(read_upto, ?2), read_at = MAX(read_at, ?3),
                 marked_at = CASE WHEN marked_at > ?3 THEN marked_at ELSE 0 END
             WHERE jid = ?1",
            params![chat, upto, at],
        )?;
        self.clamp_unread(&chat)
    }

    /// Lower a chat's unread count to what is newer than what was read. It
    /// stays where it is when the history we hold doesn't reach back that
    /// far, as then we can't tell how many of the unread are newer. A mark
    /// made by hand keeps one.
    pub fn clamp_unread(&self, chat: &str) -> Result<()> {
        let state = self
            .tx
            .one(
                "SELECT unread, read_upto, marked_at > 0 FROM chats
                 WHERE jid = ?1 AND read_upto > 0 AND unread > 0",
                [chat],
                |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((unread, upto, marked)) = state else {
            return Ok(());
        };
        let newer = self.incoming_after(chat, upto, unread)?;
        if newer == unread {
            return Ok(());
        }
        // A reply from the phone reads through the preceding second.
        if newer > 0
            && !self.tx.one(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE chat_jid = ?1
                 AND ts <= ?2 + 1 AND ts <= ?2 + from_me)",
                params![chat, upto],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(());
        }
        self.tx.run(
            "UPDATE chats SET unread = ?2 WHERE jid = ?1",
            params![chat, newer.max(u32::from(marked))],
        )?;
        Ok(())
    }

    /// Both callers only need the count up to the current badge. Stop there,
    /// even if a delayed read or snapshot predates thousands of messages.
    pub(super) fn incoming_after(&self, chat: &str, ts: i64, limit: u32) -> Result<u32> {
        Ok(self.tx.one(
            "SELECT COUNT(*) FROM (
                 SELECT 1 FROM messages WHERE chat_jid = ?1 AND ts > ?2 AND NOT from_me
                 LIMIT ?3)",
            params![chat, ts, limit],
            |r| r.get(0),
        )?)
    }

    /// Whether a message of this time was already read somewhere.
    pub fn is_read(&self, chat: &str, ts: i64) -> Result<bool> {
        let chat = self.resolve(chat)?;
        Ok(self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM chats WHERE jid = ?1 AND read_upto >= ?2)",
            params![chat, ts],
            |r| r.get(0),
        )?)
    }

    /// The unread count a history sync gives a chat whose newest message
    /// there is from `newest`: live messages newer than that stay unread.
    pub fn history_unread(&self, chat: &str, count: u32, newest: i64) -> Result<u32> {
        let chat = self.resolve(chat)?;
        let (unread, marked) = self
            .tx
            .one(
                "SELECT unread, marked_at > 0 FROM chats WHERE jid = ?1",
                [&chat],
                |r| Ok((r.get::<_, u32>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        let count = count.max(u32::from(marked));
        if unread <= count {
            return Ok(count);
        }
        Ok(count.max(self.incoming_after(&chat, newest, unread)?))
    }

    /// Another device marked the chat unread at `at`. Nothing happens if the
    /// chat has been read since: it's an old mark arriving again.
    pub fn marked_unread(&self, chat: &str, at: i64) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT INTO chats (jid, unread, marked_at) VALUES (?1, 1, ?2)
             ON CONFLICT(jid) DO UPDATE SET unread = MAX(unread, 1), marked_at = ?2
             WHERE read_at <= ?2 AND marked_at < ?2",
            params![chat, at],
        )?;
        Ok(())
    }

    pub fn set_read(&self, chat: &str, read: bool) -> Result<()> {
        let chat = self.resolve(chat)?;
        if read {
            self.tx.run(
                "UPDATE chats SET unread = 0, marked_at = 0 WHERE jid = ?1",
                [chat],
            )?;
        } else {
            self.tx.run(
                "UPDATE chats SET unread = MAX(unread, 1), marked_at = ?2 WHERE jid = ?1",
                params![chat, chrono::Utc::now().timestamp()],
            )?;
        }
        Ok(())
    }

    /// Apply a delivery or read receipt to our own messages. Never moves a tick back.
    /// One group member's receipt for our own messages. Once every member
    /// has delivered (or read) a message, its ticks say so.
    pub fn member_receipt(
        &self,
        chat: &str,
        msg_ids: &[String],
        member: &str,
        status: Status,
        ts: i64,
    ) -> Result<()> {
        let chat = self.resolve(chat)?;
        // Our own other devices say they got it too: that isn't a member.
        if self.is_me(member)? {
            return Ok(());
        }
        let member = self.resolve(member)?;
        let column = match status {
            Status::Delivered => "delivered",
            Status::Read => "read",
            Status::Played => "played",
            _ => return Ok(()),
        };
        // A read or played message was delivered too. Kept even before the
        // message itself, which can come later when catching up.
        let sql = format!(
            "INSERT INTO receipts (chat_jid, msg_id, member, delivered, {column})
             SELECT ?1, ?2, ?3, ?4, ?4 WHERE NOT EXISTS
                 (SELECT 1 FROM messages WHERE chat_jid = ?1 AND sender_jid <> 'me' AND msg_id = ?2)
             ON CONFLICT (chat_jid, msg_id, member) DO UPDATE
                 SET {column} = COALESCE({column}, excluded.{column}),
                     delivered = COALESCE(delivered, excluded.delivered)"
        );
        for id in msg_ids {
            self.tx.run(&sql, params![chat, id, member, ts])?;
            self.settle_receipts(&chat, id)?;
        }
        Ok(())
    }

    /// The other person's receipt for our messages in a one-to-one chat. One
    /// that comes before its message is kept for when it arrives.
    pub fn peer_receipt(
        &self,
        chat: &str,
        msg_ids: &[String],
        status: Status,
        ts: i64,
    ) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.apply_receipt(&chat, msg_ids, status)?;
        for id in msg_ids {
            let known: bool = self.tx.one(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE chat_jid = ?1 AND msg_id = ?2)",
                params![chat, id],
                |r| r.get(0),
            )?;
            if !known {
                self.member_receipt(&chat, std::slice::from_ref(id), &chat, status, ts)?;
            }
        }
        Ok(())
    }

    /// Move our message's ticks to what its receipts add up to.
    pub(super) fn settle_receipts(&self, chat: &str, id: &str) -> Result<()> {
        let members: i64 = if chat.ends_with("@g.us") {
            self.tx.one(
                "SELECT count(*) FROM members m WHERE m.chat_jid = ?1
                 AND m.jid NOT IN (SELECT value FROM meta WHERE key IN ('own_pn', 'own_lid'))",
                [chat],
                |r| r.get(0),
            )?
        } else {
            1
        };
        if members == 0 {
            return Ok(());
        }
        // Someone may have answered under both their addresses.
        let (delivered, read): (i64, i64) = self.tx.one(
            "SELECT count(d), count(rd) FROM (
                 SELECT MIN(r.delivered) AS d, MIN(COALESCE(r.read, r.played)) AS rd
                 FROM receipts r LEFT JOIN aliases a ON a.alias = r.member
                 WHERE r.chat_jid = ?1 AND r.msg_id = ?2
                 GROUP BY COALESCE(a.canonical, r.member))",
            params![chat, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let all = if read >= members {
            Status::Read
        } else if delivered >= members {
            Status::Delivered
        } else {
            return Ok(());
        };
        self.apply_receipt(chat, &[id.to_owned()], all)
    }

    pub fn apply_receipt(&self, chat: &str, msg_ids: &[String], status: Status) -> Result<()> {
        let chat = self.resolve(chat)?;
        let mut select = self.tx.prepare_cached(
            "SELECT status FROM messages WHERE chat_jid = ?1 AND sender_jid = 'me' AND msg_id = ?2",
        )?;
        let mut update = self.tx.prepare_cached(
            "UPDATE messages SET status = ?3 WHERE chat_jid = ?1 AND sender_jid = 'me' AND msg_id = ?2",
        )?;
        for id in msg_ids {
            let current: Option<i64> = select
                .query_row(params![chat, id], |r| r.get(0))
                .optional()?;
            if let Some(current) = current
                && Status::from_i64(current).can_advance_to(status)
            {
                update.execute(params![chat, id, status as i64])?;
            }
        }
        Ok(())
    }
}
