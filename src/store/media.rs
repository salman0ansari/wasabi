//! Downloaded files, and what is needed to download one.
use super::*;

impl Store {
    /// Stickers that can be sent again, most recently seen first, each file
    /// once.
    pub fn recent_stickers(&self, limit: usize) -> Result<Vec<Message>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.row, m.chat_jid, m.msg_id, m.sender_jid, m.from_me, m.ts,
                    m.status, m.raw
             FROM messages m
             WHERE m.kind = 'sticker' AND m.raw IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM uploads u WHERE u.row = m.row)
             ORDER BY m.ts DESC, m.row DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([(limit * 4) as i64], |r| {
            let raw: Vec<u8> = r.get(7)?;
            let message = Message {
                row: r.get(0)?,
                chat_jid: r.get(1)?,
                msg_id: r.get(2)?,
                sender_jid: r.get(3)?,
                sender_name: None,
                from_me: r.get(4)?,
                ts: r.get(5)?,
                kind: Kind::Sticker,
                has_original: true,
                details: crate::wa::details(Kind::Sticker, None, Some(&raw)),
                body: None,
                edited: false,
                status: Status::from_i64(r.get(6)?),
                quote: None,
                reactions: Vec::new(),
                forwarded: false,
                poll: None,
                plugin: None,
                starred: false,
                pinned: false,
            };
            Ok((message, raw))
        })?;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for row in rows {
            let (message, raw) = row?;
            let Some(hash) = crate::wa::sticker_hash(&raw) else {
                continue;
            };
            if seen.insert(hash) {
                out.push(message);
                if out.len() == limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// The message with this id in a chat: where to find its media.
    pub fn media_key_of(&self, chat: &str, msg_id: &str) -> Result<Option<(MediaKey, Kind)>> {
        Ok(self
            .conn
            .one(
                "SELECT row, sender_jid, kind FROM messages
                 WHERE chat_jid = ?1 AND msg_id = ?2
                 ORDER BY row DESC LIMIT 1",
                params![chat, msg_id],
                |r| {
                    let kind: String = r.get(2)?;
                    Ok((
                        MediaKey {
                            row: r.get(0)?,
                            chat: chat.to_owned(),
                            sender: r.get(1)?,
                            id: msg_id.to_owned(),
                        },
                        Kind::parse(&kind),
                    ))
                },
            )
            .optional()?)
    }

    /// How many bytes of downloaded media are kept.
    pub fn media_bytes(&self) -> Result<u64> {
        let bytes: i64 = self
            .conn
            .one("SELECT bytes FROM media_usage", [], |r| r.get(0))?;
        Ok(bytes.try_into()?)
    }
}

impl Writer<'_> {
    pub fn once_key(&self, chat: &str, sender: &str, id: &str) -> Result<Option<MediaKey>> {
        let chat = self.resolve(chat)?;
        let sender = self.resolve(sender)?;
        Ok(self
            .tx
            .one(
                "SELECT row FROM messages WHERE chat_jid=?1 AND sender_jid=?2 AND msg_id=?3
             AND from_me=0 AND kind='view_once' AND raw IS NULL",
                params![chat, sender, id],
                |r| {
                    Ok(MediaKey {
                        row: r.get(0)?,
                        chat: chat.clone(),
                        sender: sender.clone(),
                        id: id.to_owned(),
                    })
                },
            )
            .optional()?)
    }

    pub fn is_unopened(&self, key: &MediaKey) -> Result<bool> {
        Ok(self.once_key(&key.chat, &key.sender, &key.id)?.as_ref() == Some(key))
    }

    /// An exact match matters both before and after the network wait.
    pub(super) fn has_media(&self, key: &MediaKey) -> Result<bool> {
        Ok(self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM messages
             WHERE row = ?1 AND chat_jid = ?2 AND sender_jid = ?3 AND msg_id = ?4
               AND kind IN ('image','sticker','video','document','voice','audio') AND raw IS NOT NULL)",
            params![key.row, key.chat, key.sender, key.id],
            |r| r.get(0),
        )?)
    }

    pub fn media_source(&self, key: &MediaKey) -> Result<Option<MediaSource>> {
        if !self.has_media(key)? {
            return Ok(None);
        }
        if let Some(data) = self.upload_bytes(key)? {
            return Ok(Some(MediaSource::Cached(data)));
        }
        // Use a sequence rather than wall time so hits in the same tick
        // are ordered and clock changes have no effect.
        let hit = self.tx.run(
            "UPDATE media_cache SET used = (SELECT MAX(used) + 1 FROM media_cache)
             WHERE row = ?1",
            [key.row],
        )?;
        let source = if hit == 1 {
            self.tx.one(
                "SELECT data FROM media_cache WHERE row = ?1",
                [key.row],
                |r| Ok(MediaSource::Cached(r.get(0)?)),
            )?
        } else {
            self.tx
                .one("SELECT raw FROM messages WHERE row = ?1", [key.row], |r| {
                    Ok(MediaSource::Original(r.get(0)?))
                })?
        };
        Ok(Some(source))
    }

    /// The HD copy, if there is one: downloaded, or where to get it.
    pub fn hd_source(&self, key: &MediaKey) -> Result<Option<MediaSource>> {
        if !self.has_media(key)? {
            return Ok(None);
        }
        let hd: Option<Vec<u8>> =
            self.tx
                .one("SELECT hd FROM messages WHERE row = ?1", [key.row], |r| {
                    r.get(0)
                })?;
        let Some(hd) = hd else { return Ok(None) };
        let here: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM media_cache WHERE row = ?1 AND hd)",
            [key.row],
            |r| r.get(0),
        )?;
        if here {
            return self.media_source(key);
        }
        Ok(Some(MediaSource::Original(hd)))
    }

    /// False means the message went away while the download was running.
    pub fn cache_media(&self, key: &MediaKey, data: &[u8], cap: i64) -> Result<bool> {
        self.cache(key, data, cap, false)
    }

    /// The same for an HD copy, which takes the standard one's place.
    pub fn cache_hd(&self, key: &MediaKey, data: &[u8], cap: i64) -> Result<bool> {
        self.cache(key, data, cap, true)
    }

    pub(super) fn cache(&self, key: &MediaKey, data: &[u8], cap: i64, hd: bool) -> Result<bool> {
        if !self.has_media(key)? {
            return Ok(false);
        }
        if !data.is_empty() && data.len() as i64 <= cap {
            self.tx.run(
                "INSERT INTO media_cache (row, used, data, hd)
                 VALUES (?1, (SELECT COALESCE(MAX(used), 0) + 1 FROM media_cache), ?2, ?3)
                 ON CONFLICT (row) DO UPDATE SET
                     used = excluded.used, data = excluded.data, hd = excluded.hd
                 WHERE excluded.hd >= media_cache.hd",
                params![key.row, data, hd],
            )?;
            self.trim_media(cap)?;
        }
        Ok(true)
    }

    /// Keep the newest prefix that fits, also when the cap drops at startup.
    pub fn trim_media(&self, cap: i64) -> Result<()> {
        if cap <= 0 {
            self.tx.run("DELETE FROM media_cache", [])?;
            return Ok(());
        }
        let bytes: i64 = self
            .tx
            .one("SELECT bytes FROM media_usage", [], |r| r.get(0))?;
        if bytes <= cap {
            return Ok(());
        }
        // Walk the oldest end of media_by_use only until enough space is
        // free. 'used' is a sequence, so this removes exactly that prefix.
        let cutoff: i64 = self.tx.one(
            "SELECT used FROM (
                 SELECT used, SUM(length(data)) OVER (ORDER BY used) AS freed
                 FROM media_cache
             ) WHERE freed >= ?1 LIMIT 1",
            [bytes - cap],
            |r| r.get(0),
        )?;
        self.tx
            .run("DELETE FROM media_cache WHERE used <= ?1", [cutoff])?;
        Ok(())
    }

    pub fn upload_bytes(&self, key: &MediaKey) -> Result<Option<Vec<u8>>> {
        Ok(self
            .tx
            .one(
                "SELECT u.data FROM uploads u JOIN messages m ON m.row=u.row
            WHERE m.row=?1 AND m.msg_id=?2 AND m.chat_jid=?3 AND m.sender_jid='me'",
                params![key.row, key.id, key.chat],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Commit CDN credentials before handing the message to WhatsApp.
    /// A deliberate retry can reuse them without uploading the file twice.
    pub fn uploaded(&self, key: &MediaKey, raw: &[u8], cap: i64) -> Result<()> {
        anyhow::ensure!(self.has_media(key)? && self.tx.run(
            "UPDATE messages SET raw=?2 WHERE row=?1 AND EXISTS(SELECT 1 FROM uploads WHERE row=?1)",
            params![key.row,raw])?==1,"attachment was removed");
        self.tx.run(
            "INSERT INTO media_cache(row,used,data)
            SELECT row,(SELECT COALESCE(MAX(used),0)+1 FROM media_cache),data FROM uploads
            WHERE row=?1 AND length(data)<=?2
            ON CONFLICT(row) DO UPDATE SET used=excluded.used, data=excluded.data, hd=0",
            params![key.row, cap],
        )?;
        self.tx.run("DELETE FROM uploads WHERE row=?1", [key.row])?;
        self.trim_media(cap)
    }
}
