//! Storing, changing and reading messages.
use super::*;

impl Store {
    /// Up to `limit` messages of a chat older than `before` (ts, row), oldest
    /// first. `before = None` gives the newest page.
    pub fn messages(
        &self,
        chat: &str,
        before: Option<(i64, i64)>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        self.read_page(ThreadSource::Chat(chat), before, OLDEST, limit, false)
    }

    /// Newest visible shared items, independent of the thread's scroll position.
    pub fn shared(
        &self,
        chat: &str,
        mut before: Option<(i64, i64)>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        let mut items = Vec::new();
        while items.len() < limit {
            let count = (limit - items.len()).max(6);
            let page = self.read_page(ThreadSource::Chat(chat), before, OLDEST, count, true)?;
            let end = page.len() < count;
            before = page.last().map(|m| (m.ts, m.row));
            items.extend(
                page.into_iter()
                    .filter(|m| m.kind != Kind::Text || m.details.link.is_some()),
            );
            if end {
                break;
            }
        }
        items.truncate(limit);
        Ok(items)
    }

    pub(super) fn read_page(
        &self,
        source: ThreadSource<'_>,
        before: Option<(i64, i64)>,
        from: (i64, i64),
        limit: usize,
        shared: bool,
    ) -> Result<Vec<Message>> {
        let (ts, row) = before.unwrap_or((i64::MAX, i64::MAX));
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let (filter, key) = source.filter();
        let chat = source.chat();
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT m.row, m.chat_jid, m.msg_id, m.sender_jid,
                    COALESCE(ct.full_name, ct.push_name),
                    m.from_me, m.ts, m.kind, m.body, m.edited, m.status,
                    m.reply_id, m.reply_sender, m.reply_preview,
                    COALESCE(rc.full_name, rc.push_name), m.forwarded, m.raw IS NOT NULL,
                    CASE WHEN m.kind IN ('image','video','audio','voice','document',
                                         'text','unsupported','contact')
                         OR m.chat_jid = 'status@broadcast'
                         THEN m.raw END,
                    EXISTS (SELECT 1 FROM stars s WHERE s.chat_jid = m.chat_jid AND s.msg_id = m.msg_id),
                    EXISTS (SELECT 1 FROM pins p WHERE p.chat_jid = m.chat_jid AND p.msg_id = m.msg_id
                            AND p.until > CAST(strftime('%s', 'now') AS INTEGER)),
                    m.hd IS NOT NULL,
                    (SELECT g.name FROM chats g WHERE g.jid = m.reply_chat)
             FROM messages m
             LEFT JOIN contacts ct ON ct.jid = m.sender_jid
             LEFT JOIN contacts rc ON rc.jid = m.reply_sender
             WHERE {filter} AND (m.ts, m.row) < (?2, ?3)
               AND (m.ts, m.row) >= (?6, ?7)
               AND (NOT ?5 OR (
                   ((m.kind IN ('image','video','document') AND m.raw IS NOT NULL)
                    OR (m.kind='text' AND (instr(m.body,'http') OR instr(m.body,'www.'))))
                   AND NOT EXISTS (
                       SELECT 1 FROM plugin_shown p WHERE p.chat_jid=m.chat_jid
                         AND p.sender_jid=m.sender_jid AND p.msg_id=m.msg_id
                         AND (p.hide OR p.replace IS NOT NULL))))
             ORDER BY m.ts DESC, m.row DESC
             LIMIT ?4"
        ))?;
        let mut out = stmt
            .query_map(params![key, ts, row, limit, shared, from.0, from.1], |r| {
                let mut kind = Kind::parse(&r.get::<_, String>(7)?);
                let mut body: Option<String> = r.get(8)?;
                let raw = r.get_ref(17)?.as_blob().ok();
                // Stored before wasabi could read business messages.
                if kind == Kind::Unsupported
                    && let Some(text) = raw.and_then(crate::wa::business_body)
                {
                    (kind, body) = (Kind::Text, Some(text));
                }
                let mut details = crate::wa::details(kind, body.as_deref(), raw);
                details.hd = r.get(20)?;
                // Stored before wasabi named the people in a list of them.
                if kind == Kind::Contact && body.is_none() {
                    body = crate::wa::contact_summary(&details.contacts);
                }
                Ok(Message {
                    row: r.get(0)?,
                    chat_jid: r.get(1)?,
                    msg_id: r.get(2)?,
                    sender_jid: r.get(3)?,
                    sender_name: r.get(4)?,
                    from_me: r.get(5)?,
                    ts: r.get(6)?,
                    kind,
                    body,
                    details,
                    edited: r.get(9)?,
                    status: Status::from_i64(r.get(10)?),
                    quote: quote_from_row(
                        r.get(11)?,
                        r.get(12)?,
                        r.get(13)?,
                        r.get(14)?,
                        r.get(21)?,
                    ),
                    reactions: Vec::new(),
                    poll: None,
                    plugin: None,
                    forwarded: r.get(15)?,
                    has_original: r.get(16)?,
                    starred: r.get(18)?,
                    pinned: r.get(19)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if shared {
            return Ok(out);
        }
        out.reverse();
        let mut reactions = self.reactions(source, (ts, row), from, limit)?;
        if !reactions.is_empty() {
            for m in &mut out {
                if let Some(r) = reactions.remove(&m.msg_id) {
                    m.reactions = r;
                }
            }
        }
        for m in out.iter_mut().filter(|m| m.kind == Kind::Poll) {
            m.poll = self.poll(chat, &m.msg_id)?;
        }
        let any_plugin: bool = self.conn.one(
            "SELECT EXISTS (SELECT 1 FROM plugin_shown WHERE chat_jid = ?1)",
            [chat],
            |r| r.get(0),
        )?;
        if any_plugin {
            for m in &mut out {
                m.plugin = self.plugin_view(chat, &m.sender_jid, &m.msg_id)?;
            }
        }
        for m in &mut out {
            if let Some(b) = &m.body
                && b.contains('@')
            {
                m.body = Some(self.with_names(b));
            }
            if let Some(q) = &mut m.quote
                && q.preview.contains('@')
            {
                q.preview = self.with_names(&q.preview);
            }
        }
        Ok(out)
    }

    /// Where the message a reply quotes is: its chat, row and time. That is
    /// the reply's own chat, or for a private reply the group it came from.
    /// If an older reply lacks a sender, only a unique match is safe to
    /// navigate to.
    pub fn quoted_location(&self, chat: &str, reply: i64) -> Result<Option<(String, i64, i64)>> {
        Ok(self
            .conn
            .one(
                "SELECT m.chat_jid, min(m.row), min(m.ts)
             FROM messages r JOIN messages m
             ON m.chat_jid=COALESCE(r.reply_chat, r.chat_jid) AND m.msg_id=r.reply_id
             AND (r.reply_sender IS NULL OR r.reply_sender=m.sender_jid)
             WHERE r.row=?1 AND r.chat_jid=?2 AND m.row<>r.row
             HAVING count(*)=1",
                params![reply, chat],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    /// Every message of a chat from `from` (inclusive) to the newest, oldest
    /// first. Used to refresh an open thread without losing its loaded range.
    pub fn messages_from(&self, chat: &str, from: (i64, i64)) -> Result<Vec<Message>> {
        self.read_page(ThreadSource::Chat(chat), None, from, usize::MAX, false)
    }

    /// Where a chat's messages stand: it changes whenever anything shown in
    /// them does, including contact names. Equal versions mean an open chat
    /// has nothing new to load.
    pub fn thread_version(&self, chat: &str) -> Result<(i64, i64)> {
        Ok(self.conn.one(
            "SELECT COALESCE((SELECT v FROM thread_versions WHERE chat_jid = ?1), 0),
                    COALESCE((SELECT v FROM thread_versions WHERE chat_jid = '*'), 0)",
            [chat],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// A later event in the same batch can retract or replace a message
    /// before notifications and plugins receive it.
    pub fn matches_message(&self, chat: &str, sender: &str, id: &str, kind: Kind) -> Result<bool> {
        Ok(self.conn.one(
            "SELECT EXISTS (SELECT 1 FROM messages
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind = ?4)",
            params![chat, sender, id, kind.as_str()],
            |r| r.get(0),
        )?)
    }

    /// A message as WhatsApp sent it, and its chat.
    pub fn raw_message(&self, row: i64) -> Result<Option<(String, Vec<u8>)>> {
        Ok(self
            .conn
            .one(
                "SELECT chat_jid, raw FROM messages WHERE row = ?1 AND raw IS NOT NULL",
                [row],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }
}

impl Writer<'_> {
    /// Store a message once. A tombstone gets a placeholder, but its
    /// original content must never be treated as a new message.
    pub fn insert_message(&self, m: &NewMessage) -> Result<bool> {
        let chat = self.resolve(&m.chat_jid)?;
        let sender = if m.from_me {
            ME.to_owned()
        } else {
            self.resolve(&m.sender_jid)?
        };
        let hidden: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM hidden
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3)",
            params![chat, sender, m.msg_id],
            |r| r.get(0),
        )?;
        let cleared: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM chats WHERE jid = ?1 AND cleared_ts >= ?2)",
            params![chat, m.ts],
            |r| r.get(0),
        )?;
        let expires = self.expiry_of(&chat, m.ts, m.raw.as_deref())?;
        // The phone may send again what has disappeared.
        let gone = expires.is_some_and(|at| at <= chrono::Utc::now().timestamp())
            && !self.is_kept(&chat, &m.msg_id)?;
        // Replying from the phone reads what came before, even if the reply
        // is gone again. Only live: history carries the phone's own count.
        let replied = m.count_unread && m.from_me && !is_update(&chat);
        if hidden || cleared || gone {
            if replied && hidden {
                self.read_upto(&chat, m.ts - 1, m.ts)?;
            }
            return Ok(false);
        }
        if m.kind == Kind::Call && self.has_call_line(&chat, m)? {
            return Ok(false);
        }
        let revoked: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM tombstones
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3)",
            params![chat, sender, m.msg_id],
            |r| r.get(0),
        )?;
        let (kind, body, raw) = if revoked {
            (Kind::Deleted, None, None)
        } else if m.kind == Kind::ViewOnce {
            (Kind::ViewOnce, None, None)
        } else {
            (m.kind, m.body.clone(), m.raw.as_deref())
        };
        // The HD copy of a photo that's already here goes into it.
        let twin = raw
            .filter(|_| matches!(kind, Kind::Image | Kind::Video))
            .and_then(crate::wa::twin_of);
        if let (Some((parent, better)), Some(raw)) = (&twin, raw)
            && self.join_twin(&chat, &sender, parent, &m.msg_id, better.then_some(raw))?
        {
            return Ok(false);
        }
        let quote = m
            .quote
            .as_ref()
            .filter(|_| !matches!(kind, Kind::ViewOnce | Kind::Deleted));
        let quote_sender = match quote.and_then(|q| q.sender.as_deref()) {
            Some(ME) => Some(ME.to_owned()),
            Some(jid) if self.is_me(jid)? => Some(ME.to_owned()),
            Some(jid) => Some(self.resolve(jid)?),
            None => None,
        };
        let inserted = self.tx.run(
            "INSERT INTO messages (chat_jid, sender_jid, msg_id, from_me, ts, kind, body, status, raw,
                                   reply_id, reply_sender, reply_preview, forwarded, twin_of,
                                   reply_chat, expires)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT (chat_jid, sender_jid, msg_id) DO NOTHING",
            params![
                chat,
                sender,
                m.msg_id,
                m.from_me,
                m.ts,
                kind.as_str(),
                body,
                m.status as i64,
                raw,
                quote.map(|q| &q.msg_id),
                quote_sender,
                quote.map(|q| &q.preview),
                m.forwarded,
                twin.as_ref().map(|(parent, _)| parent),
                quote.and_then(|q| q.chat.as_ref()).filter(|c| **c != chat),
                expires,
            ],
        )? == 1;
        if !inserted && !revoked && kind == Kind::ViewOnce {
            // A more complete copy can reveal that an old import was private.
            self.tx.run(
                "UPDATE messages SET kind = 'view_once', raw = NULL, body = NULL,
                     reply_id = NULL, reply_sender = NULL, reply_preview = NULL, reply_chat = NULL,
                     edited = 0
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind != 'deleted'",
                params![chat, sender, m.msg_id],
            )?;
        } else if !inserted && !revoked {
            // Seen again (e.g. history after a live copy): fill in what the
            // stored copy lacks, and upgrade a type wasabi couldn't read before.
            self.tx.run(
                "UPDATE messages SET
                     expires = COALESCE(expires, ?7),
                     raw = COALESCE(raw, ?4),
                     kind = CASE WHEN kind = 'unsupported' THEN ?5 ELSE kind END,
                     body = CASE WHEN kind = 'unsupported' AND NOT edited THEN ?6 ELSE body END
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind NOT IN ('deleted', 'view_once')
                     AND (raw IS NULL AND ?4 IS NOT NULL OR kind = 'unsupported')",
                params![chat, sender, m.msg_id, raw, kind.as_str(), body, expires],
            )?;
        }
        if inserted {
            let unread = m.count_unread && !m.from_me && !self.is_read(&chat, m.ts)?;
            self.tx.run(
                "INSERT INTO chats (jid, last_ts, unread) VALUES (?1, ?2, ?3)
                 ON CONFLICT (jid) DO UPDATE SET
                     last_ts = MAX(chats.last_ts, excluded.last_ts),
                     unread = chats.unread + excluded.unread",
                params![chat, m.ts, i64::from(unread)],
            )?;
            if replied {
                self.read_upto(&chat, m.ts - 1, m.ts)?;
            }
            if m.from_me {
                self.settle_receipts(&chat, &m.msg_id)?;
            }
            // Its other copies may have come first.
            let waiting: Vec<(String, Vec<u8>)> = self
                .tx
                .prepare_cached(
                    "SELECT msg_id, raw FROM messages WHERE chat_jid = ?1 AND sender_jid = ?2
                         AND twin_of = ?3 AND raw IS NOT NULL",
                )?
                .query_map(params![chat, sender, m.msg_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            for (id, raw) in waiting {
                let better = crate::wa::twin_of(&raw).is_some_and(|(_, better)| better);
                if self.join_twin(&chat, &sender, &m.msg_id, &id, better.then_some(&raw))? && unread
                {
                    // Both were counted.
                    self.tx.run(
                        "UPDATE chats SET unread = MAX(unread - 1, 1) WHERE jid = ?1",
                        [&chat],
                    )?;
                }
            }
        }
        self.apply_edit(&chat, &sender, &m.msg_id)?;
        Ok(inserted && !revoked)
    }

    /// Whether this call already has its line: wasabi writes one for the
    /// calls it sees, and WhatsApp may send its own for the same call.
    pub(super) fn has_call_line(&self, chat: &str, m: &NewMessage) -> Result<bool> {
        let ours = m.msg_id.starts_with(crate::calls::RECORD_ID);
        let body = m.body.as_deref().unwrap_or_default();
        let mut others = self.tx.prepare_cached(
            "SELECT ts, COALESCE(body, '') FROM messages
             WHERE chat_jid = ?1 AND kind = 'call' AND from_me = ?2
                 AND (msg_id LIKE 'call:%') != ?3",
        )?;
        let mut rows = others.query(params![chat, m.from_me, ours])?;
        while let Some(row) = rows.next()? {
            if crate::calls::same_record(row.get(0)?, &row.get::<_, String>(1)?, m.ts, body) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Make message `id` part of `parent`, which it is another copy of:
    /// `better` is kept there as its HD copy. False, changing nothing, if
    /// the parent isn't here.
    pub(super) fn join_twin(
        &self,
        chat: &str,
        sender: &str,
        parent: &str,
        id: &str,
        better: Option<&[u8]>,
    ) -> Result<bool> {
        let found: Option<i64> = self
            .tx
            .one(
                "SELECT row FROM messages WHERE chat_jid = ?1 AND sender_jid = ?2
                     AND msg_id = ?3 AND msg_id != ?4
                     AND kind IN ('image', 'video', 'deleted')",
                params![chat, sender, parent, id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(row) = found else {
            return Ok(false);
        };
        if let Some(better) = better {
            self.tx.run(
                "UPDATE messages SET hd = ?2
                 WHERE row = ?1 AND kind != 'deleted' AND hd IS NOT ?2",
                params![row, better],
            )?;
        }
        // What was said about the copy was about the photo.
        for sql in [
            "UPDATE OR IGNORE reactions SET msg_id = ?3 WHERE chat_jid = ?1 AND msg_id = ?2",
            "UPDATE OR IGNORE stars SET msg_id = ?3 WHERE chat_jid = ?1 AND msg_id = ?2",
            "UPDATE messages SET reply_id = ?3 WHERE chat_jid = ?1 AND reply_id = ?2",
        ] {
            self.tx.run(sql, params![chat, id, parent])?;
        }
        self.tx.run(
            "DELETE FROM messages WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3",
            params![chat, sender, id],
        )?;
        Ok(true)
    }

    /// Join the pairs saved before wasabi knew about them.
    pub fn join_twins(&self) -> Result<()> {
        let mut twins = Vec::new();
        let mut read = self.tx.prepare_cached(
            "SELECT row, chat_jid, sender_jid, msg_id, raw FROM messages
             WHERE kind IN ('image', 'video') AND raw IS NOT NULL",
        )?;
        let mut rows = read.query([])?;
        while let Some(r) = rows.next()? {
            let raw = r.get_ref(4)?.as_blob()?;
            if let Some((parent, better)) = crate::wa::twin_of(raw) {
                let better = better.then(|| raw.to_vec());
                let at: (i64, String, String, String) =
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                twins.push((at, parent, better));
            }
        }
        for ((row, chat, sender, id), parent, better) in twins {
            if !self.join_twin(&chat, &sender, &parent, &id, better.as_deref())? {
                self.tx.run(
                    "UPDATE messages SET twin_of = ?2 WHERE row = ?1",
                    params![row, parent],
                )?;
            }
        }
        Ok(())
    }

    /// The time and text of a message that a deletion would take away. None
    /// if it never arrived, is already deleted or is view-once.
    pub fn revocable(
        &self,
        chat: &str,
        sender: &str,
        from_me: bool,
        msg_id: &str,
    ) -> Result<Option<(i64, Option<String>)>> {
        let chat = self.resolve(chat)?;
        let sender = self.author(sender, from_me)?;
        Ok(self
            .tx
            .one(
                "SELECT ts, body FROM messages
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3
                   AND kind NOT IN ('deleted', 'view_once')",
                params![chat, sender, msg_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn is_deleted(&self, chat: &str, sender: &str, msg_id: &str) -> Result<bool> {
        let chat = self.resolve(chat)?;
        let sender = self.resolve(sender)?;
        Ok(self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM messages
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind = 'deleted')",
            params![chat, sender, msg_id],
            |r| r.get(0),
        )?)
    }

    /// Delete for everyone. Works whether or not the message has arrived yet.
    pub fn revoke(&self, chat: &str, sender: &str, from_me: bool, msg_id: &str) -> Result<()> {
        let chat = self.resolve(chat)?;
        let sender = self.author(sender, from_me)?;
        self.tx.run(
            "INSERT OR IGNORE INTO tombstones (chat_jid, sender_jid, msg_id) VALUES (?1, ?2, ?3)",
            params![chat, sender, msg_id],
        )?;
        self.drop_edit(&chat, &sender, msg_id)?;
        // What plugins made of its text goes with the text. Not a second
        // time: what they say about the deletion stays.
        self.tx.run(
            "DELETE FROM plugin_shown
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND EXISTS (
                 SELECT 1 FROM messages WHERE chat_jid = ?1 AND sender_jid = ?2
                   AND msg_id = ?3 AND kind <> 'deleted')",
            params![chat, sender, msg_id],
        )?;
        self.tx.run(
            "UPDATE messages SET kind = 'deleted', body = NULL, raw = NULL, edited = 0,
                 reply_id = NULL, reply_sender = NULL, reply_preview = NULL, reply_chat = NULL
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind != 'deleted'",
            params![chat, sender, msg_id],
        )?;
        Ok(())
    }

    /// Delete a message for me only: it goes, and stays gone.
    pub fn hide(&self, chat: &str, sender: &str, from_me: bool, msg_id: &str) -> Result<()> {
        let chat = self.resolve(chat)?;
        let sender = self.author(sender, from_me)?;
        self.tx.run(
            "INSERT OR IGNORE INTO hidden (chat_jid, sender_jid, msg_id) VALUES (?1, ?2, ?3)",
            params![chat, sender, msg_id],
        )?;
        self.drop_edit(&chat, &sender, msg_id)?;
        // The unread ones are the newest that came. With one of them goes its
        // place in the count, but not a mark made by hand.
        self.tx.run(
            "UPDATE chats SET unread = MAX(unread - 1, marked_at > 0)
             WHERE jid = ?1 AND unread > 0 AND EXISTS (
                 SELECT 1 FROM messages m WHERE m.chat_jid = ?1 AND m.sender_jid = ?2
                   AND m.msg_id = ?3 AND NOT m.from_me AND m.ts > chats.read_upto
                   AND chats.unread > (
                       SELECT COUNT(*) FROM messages n WHERE n.chat_jid = ?1
                         AND NOT n.from_me AND (n.ts, n.row) > (m.ts, m.row)))",
            params![chat, sender, msg_id],
        )?;
        self.tx.run(
            "DELETE FROM messages WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3",
            params![chat, sender, msg_id],
        )?;
        self.tx.run(
            "DELETE FROM plugin_shown WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3",
            params![chat, sender, msg_id],
        )?;
        // A different group member may have used the same id. Keep
        // annotations keyed only by (chat, id) while that message exists.
        if self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE chat_jid = ?1 AND msg_id = ?2)",
            params![chat, msg_id],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        for sql in [
            "DELETE FROM reactions WHERE chat_jid = ?1 AND msg_id = ?2",
            "DELETE FROM stars WHERE chat_jid = ?1 AND msg_id = ?2",
            "DELETE FROM pins WHERE chat_jid = ?1 AND msg_id = ?2",
        ] {
            self.tx.run(sql, params![chat, msg_id])?;
        }
        Ok(())
    }

    /// What's needed to address a stored message, and our current reaction
    /// to it (emoji, time), if any.
    pub fn message_target(&self, row: i64) -> Result<Option<MessageTarget>> {
        Ok(self
            .tx
            .one(
                "SELECT m.chat_jid, m.msg_id, m.sender_jid, m.from_me, r.emoji, r.ts, m.ts
                 FROM messages m
                 LEFT JOIN reactions r ON r.chat_jid = m.chat_jid AND r.msg_id = m.msg_id
                     AND r.reactor = 'me'
                 WHERE m.row = ?1",
                [row],
                |r| {
                    let emoji: Option<String> = r.get(4)?;
                    let ts: Option<i64> = r.get(5)?;
                    Ok(MessageTarget {
                        chat_jid: r.get(0)?,
                        msg_id: r.get(1)?,
                        sender_jid: r.get(2)?,
                        from_me: r.get(3)?,
                        ts: r.get(6)?,
                        mine: emoji.zip(ts),
                    })
                },
            )
            .optional()?)
    }

    /// A chat's newest message, to tell WhatsApp how far an action reaches.
    pub fn last_message_target(&self, chat: &str) -> Result<Option<MessageTarget>> {
        let chat = self.resolve(chat)?;
        let row: Option<i64> = self
            .tx
            .one(
                "SELECT row FROM messages WHERE chat_jid = ?1 AND msg_id NOT LIKE 'call:%'
                 ORDER BY ts DESC, row DESC LIMIT 1",
                [chat],
                |r| r.get(0),
            )
            .optional()?;
        match row {
            Some(row) => self.message_target(row),
            None => Ok(None),
        }
    }
}
