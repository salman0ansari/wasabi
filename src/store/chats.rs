//! The lists of chats, Channels and Status, and what is kept of each chat.
use super::*;

impl Store {
    /// Every chat with at least one message or a name, newest first, pinned on top.
    pub fn chats(&self) -> Result<Vec<ChatSummary>> {
        self.summaries(false)
    }

    /// The Channels followed, newest post first.
    pub fn channels(&self) -> Result<Vec<ChatSummary>> {
        self.summaries(true)
    }

    /// Everyone with Status posts newer than `since`, unseen first.
    pub fn status_posters(&self, since: i64) -> Result<Vec<StatusPoster>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.sender_jid, COALESCE(ct.full_name, ct.push_name),
                    MAX(m.ts), COUNT(*), SUM(m.status < ?3)
             FROM messages m
             LEFT JOIN contacts ct ON ct.jid = m.sender_jid
             WHERE m.chat_jid = ?1 AND m.ts > ?2
               AND m.kind NOT IN ('deleted', 'unsupported')
             GROUP BY m.sender_jid
             ORDER BY m.sender_jid = 'me' DESC, SUM(m.status < ?3) > 0 DESC, MAX(m.ts) DESC",
        )?;
        let rows = stmt.query_map(params![STATUS, since, Status::Read as i64], |r| {
            let jid: String = r.get(0)?;
            let name: Option<String> = r.get(1)?;
            Ok(StatusPoster {
                name: if jid == ME {
                    "My status".to_owned()
                } else {
                    name.unwrap_or_else(|| display_jid(&jid))
                },
                jid,
                last_ts: r.get(2)?,
                count: r.get::<_, i64>(3)? as usize,
                unseen: r.get::<_, i64>(4)? as usize,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One person's Status posts after `since`, oldest first, however many
    /// others have posted meanwhile.
    pub fn status_posts(&self, sender: &str, since: i64) -> Result<Vec<Message>> {
        let Some(first) = since.checked_add(1) else {
            return Ok(Vec::new());
        };
        let mut posts = self.read_page(
            ThreadSource::Status(sender),
            None,
            (first, i64::MIN),
            usize::MAX,
            false,
        )?;
        posts.retain(|m| !matches!(m.kind, Kind::Deleted | Kind::Unsupported));
        Ok(posts)
    }

    pub(super) fn summaries(&self, channels: bool) -> Result<Vec<ChatSummary>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT c.jid,
                    COALESCE(c.name, ct.full_name, ct.push_name),
                    c.last_ts, c.unread, c.pinned, c.archived,
                    m.kind, m.body, m.from_me, m.status, c.muted_until, c.draft,
                    c.background
             FROM chats c
             LEFT JOIN contacts ct ON ct.jid = c.jid
             LEFT JOIN messages m ON m.row = (
                 SELECT row FROM messages
                 WHERE chat_jid = c.jid
                 ORDER BY ts DESC, row DESC LIMIT 1)
             -- A channel is listed once followed, posts or not.
             WHERE (c.last_ts > 0 OR ?1)
               AND c.jid != 'status@broadcast' AND (c.jid LIKE '%@newsletter') = ?1
             ORDER BY c.pinned DESC, c.last_ts DESC",
        )?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let rows = stmt.query_map([channels], |r| {
            let muted_until: i64 = r.get(10)?;
            let jid: String = r.get(0)?;
            // Mentions are resolved below, once the statement is done.
            let name: Option<String> = r.get(1)?;
            let kind: Option<String> = r.get(6)?;
            let body: Option<String> = r.get(7)?;
            let preview = kind.map(|k| preview(Kind::parse(&k), body.as_deref()));
            Ok(ChatSummary {
                name: name.unwrap_or_else(|| display_jid(&jid)),
                is_group: jid.ends_with("@g.us"),
                jid,
                last_ts: r.get(2)?,
                unread: r.get(3)?,
                pinned: r.get(4)?,
                archived: r.get(5)?,
                muted: muted_until == -1 || muted_until > now_ms,
                last_preview: preview,
                last_from_me: r.get::<_, Option<bool>>(8)?.unwrap_or(false),
                last_status: r
                    .get::<_, Option<i64>>(9)?
                    .filter(|_| r.get_ref(6).is_ok_and(|k| k.as_str() != Ok("call")))
                    .map(Status::from_i64),
                draft: r.get(11)?,
                background: r
                    .get::<_, Option<String>>(12)?
                    .and_then(|label| ChatColour::named(&label)),
                favorite: false,
            })
        })?;
        let mut chats: Vec<ChatSummary> = rows.collect::<rusqlite::Result<_>>()?;
        let favorites = self.favorites()?;
        for c in &mut chats {
            if let Some(p) = &c.last_preview {
                c.last_preview = Some(self.with_names(p));
            }
            c.favorite = favorites.contains(&c.jid);
        }
        Ok(chats)
    }

    /// The chats in the Favourites list, by the id each is stored under.
    pub(super) fn favorites(&self) -> Result<Vec<String>> {
        favorite_ids(self.meta(FAVORITES)?.as_deref())
            .map(|id| self.canonical(id))
            .collect()
    }

    /// When the security code changed in a chat (unix seconds), oldest first.
    pub fn security_changes(&self, chat: &str) -> Result<Vec<i64>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT ts FROM security_changes WHERE chat_jid = ?1 ORDER BY ts")?;
        let rows = st.query_map([chat], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

impl Writer<'_> {
    /// Create the chat if needed and update the fields that are given.
    pub fn upsert_chat(
        &self,
        jid: &str,
        name: Option<&str>,
        unread: Option<u32>,
        pinned: Option<bool>,
        archived: Option<bool>,
    ) -> Result<()> {
        let jid = self.resolve(jid)?;
        self.tx.run(
            "INSERT INTO chats (jid, name, unread, pinned, archived)
             VALUES (?1, ?2, COALESCE(?3, 0), COALESCE(?4, 0), COALESCE(?5, 0))
             ON CONFLICT (jid) DO UPDATE SET
                 name = COALESCE(excluded.name, chats.name),
                 unread = COALESCE(?3, chats.unread),
                 pinned = COALESCE(?4, chats.pinned),
                 archived = COALESCE(?5, chats.archived)",
            params![
                jid,
                name.filter(|n| !n.is_empty()),
                unread,
                pinned,
                archived
            ],
        )?;
        Ok(())
    }

    /// Keep (or with empty text, drop) a chat's unsent text.
    pub fn set_draft(&self, chat: &str, text: &str) -> Result<()> {
        let chat = self.resolve(chat)?;
        let text = Some(text).filter(|t| !t.trim().is_empty());
        self.tx.run(
            "UPDATE chats SET draft = ?2 WHERE jid = ?1",
            params![chat, text],
        )?;
        Ok(())
    }

    /// Give a chat its own background, or that of the other chats again.
    pub fn set_background(&self, chat: &str, colour: Option<ChatColour>) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "UPDATE chats SET background = ?2 WHERE jid = ?1",
            params![chat, colour.map(ChatColour::label)],
        )?;
        Ok(())
    }

    /// Keep whether a contact's Status is muted on the phone.
    pub fn set_status_muted(&self, jid: &str, muted: bool) -> Result<()> {
        let jid = self.resolve(jid)?;
        self.set_meta(&status_muted_key(&jid), if muted { "1" } else { "0" })
    }

    /// Note that a contact's security code changed, for the line in their
    /// chat. False if we have no chat with them, or it was just noted: the
    /// server and our own decrypting both report one change.
    pub fn security_changed(&self, user: &str, lid: Option<&str>, ts: i64) -> Result<bool> {
        for id in std::iter::once(user).chain(lid) {
            let chat = self.resolve(id)?;
            let known: bool = self.tx.one(
                "SELECT EXISTS (SELECT 1 FROM chats WHERE jid = ?1 AND last_ts > 0)",
                [&chat],
                |r| r.get(0),
            )?;
            if !known {
                continue;
            }
            let added = self.tx.run(
                "INSERT INTO security_changes (chat_jid, ts)
                 SELECT ?1, ?2 WHERE NOT EXISTS (
                     SELECT 1 FROM security_changes WHERE chat_jid = ?1 AND ts > ?2 - 600)",
                params![chat, ts],
            )?;
            return Ok(added == 1);
        }
        Ok(false)
    }

    /// Forget a chat's messages up to `upto` (unix seconds), here and in any
    /// later sync. Deleting (`remove`) also takes the chat out of the list
    /// until something newer arrives.
    pub fn clear_chat(&self, chat: &str, upto: i64, remove: bool) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT INTO chats (jid, cleared_ts) VALUES (?1, ?2)
             ON CONFLICT (jid) DO UPDATE SET cleared_ts = MAX(chats.cleared_ts, excluded.cleared_ts)",
            params![chat, upto],
        )?;
        // Stars and pins may precede a newer message. Only discard those
        // whose message we actually have and are about to remove.
        for table in ["stars", "pins"] {
            self.tx.run(
                &format!(
                    "DELETE FROM {table} WHERE chat_jid = ?1 AND
                     (SELECT MAX(ts) FROM messages WHERE chat_jid = ?1 AND msg_id = {table}.msg_id) <= ?2"
                ),
                params![chat, upto],
            )?;
        }
        self.tx.run(
            "DELETE FROM messages WHERE chat_jid = ?1 AND ts <= ?2",
            params![chat, upto],
        )?;
        self.tx.run(
            "DELETE FROM edits WHERE chat_jid = ?1 AND ts_ms / 1000 <= ?2",
            params![chat, upto],
        )?;
        self.tx.run(
            "DELETE FROM security_changes WHERE chat_jid = ?1 AND ts <= ?2",
            params![chat, upto],
        )?;
        self.forget_dangling(&chat)?;
        let empty: bool = self.tx.one(
            "SELECT NOT EXISTS (SELECT 1 FROM messages WHERE chat_jid = ?1)",
            [&chat],
            |r| r.get(0),
        )?;
        if remove && empty {
            self.tx.run(
                "UPDATE chats SET last_ts = 0, unread = 0, pinned = 0, archived = 0, draft = NULL
                 WHERE jid = ?1",
                [&chat],
            )?;
            self.set_favorites(&self.favorites_with(&chat, false)?)?;
        }
        Ok(())
    }

    /// Remove what hung off messages of this chat that are gone, and stop
    /// counting them.
    pub(super) fn forget_dangling(&self, chat: &str) -> Result<()> {
        for (table, id) in [
            ("reactions", "msg_id"),
            ("receipts", "msg_id"),
            ("plugin_shown", "msg_id"),
            ("polls", "poll_id"),
            ("poll_options", "poll_id"),
            ("poll_votes", "poll_id"),
            ("poll_pending", "poll_id"),
        ] {
            self.tx.run(
                &format!(
                    "DELETE FROM {table} WHERE chat_jid = ?1
                     AND NOT EXISTS (SELECT 1 FROM messages
                         WHERE chat_jid = ?1 AND msg_id = {table}.{id})"
                ),
                [chat],
            )?;
        }
        let left: i64 = self.tx.one(
            "SELECT COUNT(*) FROM messages WHERE chat_jid = ?1 AND NOT from_me",
            [chat],
            |r| r.get(0),
        )?;
        self.tx.run(
            "UPDATE chats SET unread = MIN(unread, ?2) WHERE jid = ?1",
            params![chat, left],
        )?;
        Ok(())
    }

    /// The Favourites list with `chat` added or taken out, keeping the ids
    /// WhatsApp gave for the others and their order.
    pub fn favorites_with(&self, chat: &str, on: bool) -> Result<Vec<String>> {
        let chat = self.resolve(chat)?;
        let value: Option<String> = self
            .tx
            .one("SELECT value FROM meta WHERE key = ?1", [FAVORITES], |r| {
                r.get(0)
            })
            .optional()?;
        let mut ids = Vec::new();
        for id in favorite_ids(value.as_deref()) {
            if self.resolve(id)? != chat {
                ids.push(id.to_owned());
            }
        }
        if on {
            ids.push(chat);
        }
        Ok(ids)
    }

    /// The whole Favourites list, as WhatsApp keeps it: one list for the
    /// account, replaced on every change.
    pub fn set_favorites(&self, ids: &[String]) -> Result<()> {
        self.set_meta(FAVORITES, &ids.join("\n"))
    }

    /// How a chat stands now, in case a change has to be undone.
    pub fn chat_flags(&self, chat: &str) -> Result<ChatFlags> {
        let jid = self.resolve(chat)?;
        let mut flags = self
            .tx
            .one(
                "SELECT pinned, archived, muted_until, unread FROM chats WHERE jid = ?1",
                [&jid],
                |r| {
                    Ok(ChatFlags {
                        pinned: r.get(0)?,
                        archived: r.get(1)?,
                        muted_until: r.get(2)?,
                        unread: r.get(3)?,
                        favorite: false,
                    })
                },
            )
            .optional()?
            .unwrap_or_default();
        let favorites: Option<String> = self
            .tx
            .one("SELECT value FROM meta WHERE key = ?1", [FAVORITES], |r| {
                r.get(0)
            })
            .optional()?;
        for id in favorite_ids(favorites.as_deref()) {
            flags.favorite |= self.resolve(id)? == jid;
        }
        Ok(flags)
    }

    /// Mute a chat until `until_ms` (unix ms, -1 = always), or unmute (0).
    pub fn set_muted(&self, chat: &str, until_ms: i64) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT INTO chats (jid, muted_until) VALUES (?1, ?2)
             ON CONFLICT (jid) DO UPDATE SET muted_until = excluded.muted_until",
            params![chat, until_ms],
        )?;
        Ok(())
    }

    /// Read state changed elsewhere (e.g. on the phone).
    /// Name the Channels followed, and forget any no longer followed.
    pub fn followed_channels(&self, followed: &[(String, String)]) -> Result<()> {
        for (jid, name) in followed {
            self.upsert_chat(jid, Some(name), None, None, None)?;
        }
        let known: Vec<String> = self
            .tx
            .prepare_cached("SELECT jid FROM chats WHERE jid LIKE '%@newsletter'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for gone in known
            .iter()
            .filter(|j| !followed.iter().any(|(f, _)| f == *j))
        {
            self.forget_channel(gone)?;
        }
        Ok(())
    }

    /// Drop a channel and its posts: they're public, and fetched again if
    /// it's followed again.
    pub fn forget_channel(&self, chat: &str) -> Result<()> {
        if !chat.ends_with("@newsletter") {
            return Ok(());
        }
        self.tx
            .run("DELETE FROM messages WHERE chat_jid = ?1", [chat])?;
        self.tx.run("DELETE FROM chats WHERE jid = ?1", [chat])?;
        Ok(())
    }

    /// Mark someone's Status posts up to `ts` as seen. Returns the ids
    /// newly seen, for receipts.
    pub fn status_seen(&self, sender: &str, ts: i64) -> Result<Vec<String>> {
        let ids = self
            .tx
            .prepare_cached(
                "UPDATE messages SET status = ?4
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND ts <= ?3 AND NOT from_me AND status < ?4
                 RETURNING msg_id",
            )?
            .query_map(params![STATUS, sender, ts, Status::Read as i64], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }
}
