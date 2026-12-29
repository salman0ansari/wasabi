//! What is attached to messages: reactions, stars, pins and plugins' notes.
use super::*;

impl Store {
    /// Who reacted to the message at `row`: us first, then the newest.
    pub fn reactors(&self, row: i64) -> Result<Vec<Reactor>> {
        let mut st = self.conn.prepare_cached(
            "SELECT COALESCE(a.canonical, r.reactor), COALESCE(ct.full_name, ct.push_name),
                    r.emoji
             FROM messages m
             JOIN reactions r ON r.chat_jid = m.chat_jid AND r.msg_id = m.msg_id
             LEFT JOIN aliases a ON a.alias = r.reactor
             LEFT JOIN contacts ct ON ct.jid = COALESCE(a.canonical, r.reactor)
             WHERE m.row = ?1 AND r.emoji != ''
             ORDER BY r.reactor = 'me' DESC, r.ts DESC",
        )?;
        let rows = st.query_map([row], |r| {
            let jid: String = r.get(0)?;
            let name: Option<String> = r.get(1)?;
            Ok(Reactor {
                name: match name {
                    _ if jid == ME => "You".to_owned(),
                    Some(name) => name,
                    None => display_jid(&jid),
                },
                jid,
                emoji: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn plugin_view(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
    ) -> Result<Option<crate::model::PluginView>> {
        let mut st = self.conn.prepare_cached(
            "SELECT plugin, hide, replace, note FROM plugin_shown
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 ORDER BY plugin",
        )?;
        let mut view = crate::model::PluginView::default();
        let rows = st.query_map(params![chat, sender, msg_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, bool>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (plugin, hide, replace, note) = row?;
            if hide && view.hidden_by.is_none() {
                view.hidden_by = Some(plugin.clone());
            }
            if let Some(text) = replace
                && view.replaced.is_none()
            {
                view.replaced = Some((text, plugin.clone()));
            }
            if let Some(note) = note {
                view.notes.push((note, plugin));
            }
        }
        Ok((view != Default::default()).then_some(view))
    }

    /// Reactions to the same page of messages [`Self::messages`] loads, by
    /// message id.
    pub(super) fn reactions(
        &self,
        source: ThreadSource<'_>,
        (ts, row): (i64, i64),
        from: (i64, i64),
        limit: i64,
    ) -> Result<std::collections::HashMap<String, Vec<Reaction>>> {
        let (filter, key) = source.filter();
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT msg_id, emoji, COUNT(*), MAX(reactor = 'me') FROM reactions
             WHERE chat_jid = ?7 AND emoji != '' AND msg_id IN (
                 SELECT msg_id FROM messages m
                 WHERE {filter} AND (ts, row) < (?2, ?3) AND (ts, row) >= (?5, ?6)
                 ORDER BY ts DESC, row DESC LIMIT ?4)
             GROUP BY msg_id, emoji
             ORDER BY MIN(ts)"
        ))?;
        let mut out: std::collections::HashMap<String, Vec<Reaction>> = Default::default();
        let rows = stmt.query_map(
            params![key, ts, row, limit, from.0, from.1, source.chat()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    Reaction {
                        emoji: r.get(1)?,
                        count: r.get(2)?,
                        mine: r.get(3)?,
                    },
                ))
            },
        )?;
        for row in rows {
            let (id, reaction) = row?;
            out.entry(id).or_default().push(reaction);
        }
        Ok(out)
    }

    /// Starred messages across chats, newest first, shaped like search hits.
    pub fn starred(&self, limit: usize) -> Result<Vec<SearchHit>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.row, m.ts, m.chat_jid,
                    COALESCE(c.name, cc.full_name, cc.push_name),
                    m.from_me, m.sender_jid, COALESCE(ct.full_name, ct.push_name),
                    m.kind, m.body
             FROM stars s
             CROSS JOIN messages m ON m.chat_jid = s.chat_jid AND m.msg_id = s.msg_id
             LEFT JOIN chats c ON c.jid = m.chat_jid
             LEFT JOIN contacts cc ON cc.jid = m.chat_jid
             LEFT JOIN contacts ct ON ct.jid = m.sender_jid
             WHERE m.kind != 'deleted'
             ORDER BY m.ts DESC, m.row DESC
             LIMIT ?1",
        )?;
        let hits = stmt
            .query_map([limit as i64], |r| {
                let chat_jid: String = r.get(2)?;
                let from_me: bool = r.get(4)?;
                let sender: String = r.get(5)?;
                let sender_name: Option<String> = r.get(6)?;
                let kind = Kind::parse(&r.get::<_, String>(7)?);
                let body: Option<String> = r.get(8)?;
                Ok(SearchHit {
                    row: r.get(0)?,
                    ts: r.get(1)?,
                    chat_name: r
                        .get::<_, Option<String>>(3)?
                        .unwrap_or_else(|| display_jid(&chat_jid)),
                    chat_jid,
                    author: if from_me {
                        "You".to_owned()
                    } else {
                        sender_name.unwrap_or_else(|| display_jid(&sender))
                    },
                    snippet: preview(kind, body.as_deref()),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(hits
            .into_iter()
            .map(|mut h| {
                if h.snippet.contains('@') {
                    h.snippet = self.with_names(&h.snippet);
                }
                h
            })
            .collect())
    }

    /// The newest pin still in force in this chat, whose message we have.
    pub fn pinned(&self, chat: &str, now: i64) -> Result<Option<PinnedMessage>> {
        let found = self
            .conn
            .one(
                "SELECT m.row, m.ts, m.from_me, m.sender_jid,
                        COALESCE(ct.full_name, ct.push_name), m.kind, m.body
                 FROM pins p
                 JOIN messages m ON m.chat_jid = p.chat_jid AND m.msg_id = p.msg_id
                 LEFT JOIN contacts ct ON ct.jid = m.sender_jid
                 WHERE p.chat_jid = ?1 AND p.until > ?2 AND m.kind != 'deleted'
                 ORDER BY p.ts DESC
                 LIMIT 1",
                params![chat, now],
                |r| {
                    let from_me: bool = r.get(2)?;
                    let sender: String = r.get(3)?;
                    let name: Option<String> = r.get(4)?;
                    let kind = Kind::parse(&r.get::<_, String>(5)?);
                    let body: Option<String> = r.get(6)?;
                    Ok(PinnedMessage {
                        row: r.get(0)?,
                        ts: r.get(1)?,
                        author: if from_me {
                            "You".to_owned()
                        } else {
                            name.unwrap_or_else(|| display_jid(&sender))
                        },
                        preview: preview(kind, body.as_deref()),
                    })
                },
            )
            .optional()?;
        Ok(found.map(|mut p| {
            if p.preview.contains('@') {
                p.preview = self.with_names(&p.preview);
            }
            p
        }))
    }
}

impl Writer<'_> {
    /// Star or unstar a message, whether or not it has arrived yet.
    pub fn set_starred(&self, chat: &str, msg_id: &str, starred: bool) -> Result<()> {
        let chat = self.resolve(chat)?;
        let sql = if starred {
            "INSERT OR IGNORE INTO stars (chat_jid, msg_id) VALUES (?1, ?2)"
        } else {
            "DELETE FROM stars WHERE chat_jid = ?1 AND msg_id = ?2"
        };
        self.tx.run(sql, params![chat, msg_id])?;
        Ok(())
    }

    /// Pin a message in its chat until `until` (Unix seconds), or unpin it
    /// with None. `ts` is when it was pinned: an older pin or unpin than the
    /// one stored doesn't undo it.
    pub fn set_pin(&self, chat: &str, msg_id: &str, ts: i64, until: Option<i64>) -> Result<()> {
        let chat = self.resolve(chat)?;
        // An unpin must also remember its time. Otherwise an older pin
        // replayed during sync would bring it back. Unpin wins a tie.
        self.tx.run(
            "INSERT INTO pins (chat_jid, msg_id, ts, until) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (chat_jid, msg_id) DO UPDATE SET ts = ?3, until = ?4
             WHERE ?3 > pins.ts OR (?3 = pins.ts AND ?4 = 0 AND pins.until != 0)",
            params![chat, msg_id, ts, until.unwrap_or(0)],
        )?;
        Ok(())
    }

    /// Put our reaction back as it was, after a send that failed.
    pub fn restore_reaction(
        &self,
        chat: &str,
        msg_id: &str,
        previous: Option<&(String, i64)>,
    ) -> Result<()> {
        match previous {
            Some((emoji, ts)) => self.tx.run(
                "INSERT OR REPLACE INTO reactions (chat_jid, msg_id, reactor, emoji, ts)
                 VALUES (?1, ?2, 'me', ?3, ?4)",
                params![chat, msg_id, emoji, ts],
            )?,
            None => self.tx.run(
                "DELETE FROM reactions WHERE chat_jid = ?1 AND msg_id = ?2 AND reactor = 'me'",
                params![chat, msg_id],
            )?,
        };
        Ok(())
    }

    /// Record someone's reaction to a message. An empty emoji removes it.
    /// Only the newest reaction per person counts, whatever order they
    /// arrive in. True if it is one they didn't already have there.
    pub fn react(
        &self,
        chat: &str,
        msg_id: &str,
        reactor: &str,
        reactor_is_me: bool,
        emoji: &str,
        ts_ms: i64,
    ) -> Result<bool> {
        let chat = self.resolve(chat)?;
        let reactor = if reactor_is_me || reactor == ME || self.is_me(reactor)? {
            ME.to_owned()
        } else {
            self.resolve(reactor)?
        };
        let before: Option<String> = self
            .tx
            .one(
                "SELECT emoji FROM reactions WHERE chat_jid = ?1 AND msg_id = ?2 AND reactor = ?3",
                params![chat, msg_id, reactor],
                |r| r.get(0),
            )
            .optional()?;
        let kept = self.tx.run(
            "INSERT INTO reactions (chat_jid, msg_id, reactor, emoji, ts)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (chat_jid, msg_id, reactor) DO UPDATE
             SET emoji = excluded.emoji, ts = excluded.ts
             WHERE excluded.ts >= reactions.ts",
            params![chat, msg_id, reactor, emoji, ts_ms],
        )?;
        Ok(kept == 1 && !emoji.is_empty() && before.as_deref() != Some(emoji))
    }

    /// Keep what a plugin asked about showing a message; the latest from
    /// each plugin wins.
    pub fn plugin_shown(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
        plugin: &str,
        shown: &crate::plugins::Shown,
    ) -> Result<()> {
        use crate::plugins::Shown;
        let (hide, replace, note) = match shown {
            Shown::Hide => (true, None, None),
            Shown::Replace(text) => (false, Some(text.as_str()), None),
            Shown::Note(text) => (false, None, Some(text.as_str())),
        };
        self.tx.run(
            "INSERT OR REPLACE INTO plugin_shown (chat_jid, sender_jid, msg_id, plugin, hide, replace, note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![chat, sender, msg_id, plugin, hide, replace, note],
        )?;
        Ok(())
    }
}
