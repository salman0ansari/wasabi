//! Contacts, their names, and the addresses that are one person's.
use super::*;

impl Store {
    /// Everyone in the address book, by phone number.
    pub fn address_book(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT jid FROM contacts
             WHERE full_name IS NOT NULL AND jid LIKE '%@s.whatsapp.net' ORDER BY jid",
        )?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The identity a jid is stored under: a linked id becomes its phone
    /// number once WhatsApp has told us they're the same person.
    pub fn canonical(&self, jid: &str) -> Result<String> {
        let canonical: Option<String> = self
            .conn
            .one(
                "SELECT canonical FROM aliases WHERE alias = ?1",
                [jid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(canonical.unwrap_or_else(|| jid.to_owned()))
    }

    /// Replace "@<number>" mentions with "@<name>" where the person is known.
    pub(super) fn with_names(&self, text: &str) -> String {
        replace_mentions(text, |user| self.mention_name(user).ok().flatten())
    }

    pub(super) fn mention_name(&self, user: &str) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT COALESCE(ct.full_name, ct.push_name)
             FROM (SELECT ?1 || '@s.whatsapp.net' AS j UNION ALL SELECT ?1 || '@lid') q
             LEFT JOIN aliases a ON a.alias = q.j
             LEFT JOIN contacts ct ON ct.jid = COALESCE(a.canonical, q.j)
             WHERE COALESCE(ct.full_name, ct.push_name) IS NOT NULL
             LIMIT 1",
        )?;
        Ok(stmt.query_row([user], |r| r.get(0)).optional()?)
    }

    /// Everyone saved in the phone's contacts, by name.
    pub fn saved_contacts(&self, limit: usize) -> Result<Vec<Member>> {
        let mut st = self.conn.prepare_cached(
            "SELECT ct.jid, ct.full_name FROM contacts ct
             WHERE ct.full_name IS NOT NULL
               AND (ct.jid LIKE '%@s.whatsapp.net' OR ct.jid LIKE '%@lid')
               AND NOT EXISTS (SELECT 1 FROM aliases a WHERE a.alias = ct.jid)
             ORDER BY ct.full_name COLLATE NOCASE
             LIMIT ?1",
        )?;
        let rows = st.query_map([limit as i64], |r| {
            Ok(Member {
                jid: r.get(0)?,
                name: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Saved contacts without an existing chat. Push names alone may
    /// belong to strangers who happen to share a group with us.
    pub fn new_contacts(&self, query: &str, limit: usize) -> Result<Vec<Member>> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut st=self.conn.prepare_cached(
            "SELECT ct.jid,ct.full_name FROM contacts ct
             WHERE ct.full_name IS NOT NULL AND (ct.jid LIKE '%@s.whatsapp.net' OR ct.jid LIKE '%@lid')
               AND NOT EXISTS (SELECT 1 FROM chats c WHERE c.jid=ct.jid AND c.last_ts>0)
               AND NOT EXISTS (SELECT 1 FROM aliases a WHERE a.alias=ct.jid)
             ORDER BY ct.full_name COLLATE NOCASE")?;
        let mut found = Vec::new();
        let contacts = st.query_map([], |r| {
            Ok(Member {
                jid: r.get(0)?,
                name: r.get(1)?,
            })
        })?;
        for contact in contacts {
            let c = contact?;
            if c.name.to_lowercase().contains(&needle)
                || (c.jid.ends_with("@s.whatsapp.net") && display_jid(&c.jid).contains(&needle))
            {
                found.push(c);
                if found.len() == limit {
                    break;
                }
            }
        }
        Ok(found)
    }

    /// The names we know people by, under every jid they go by: WhatsApp
    /// lists blocked people by linked id.
    pub fn blocked_names(&self) -> Result<std::collections::HashMap<String, String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT jid, COALESCE(full_name, push_name, jid) FROM contacts
             UNION ALL
             SELECT a.alias, COALESCE(ct.full_name, ct.push_name, a.canonical)
             FROM aliases a LEFT JOIN contacts ct ON ct.jid = a.canonical",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut names = std::collections::HashMap::new();
        for row in rows {
            let (jid, name) = row?;
            // A name that is only a jid reads as its phone number.
            let name = if name.contains('@') {
                display_jid(&name)
            } else {
                name
            };
            names.insert(jid, name);
        }
        Ok(names)
    }

    pub fn chat_name(&self, jid: &str) -> Result<String> {
        let name: Option<String> = self
            .conn
            .one(
                "SELECT COALESCE(c.name, ct.full_name, ct.push_name)
                 FROM (SELECT ?1 AS jid) q
                 LEFT JOIN chats c ON c.jid = q.jid
                 LEFT JOIN contacts ct ON ct.jid = q.jid",
                [jid],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(name.unwrap_or_else(|| display_jid(jid)))
    }
}

impl Writer<'_> {
    /// Map a jid to its canonical form if an alias is known.
    pub fn resolve(&self, jid: &str) -> Result<String> {
        if jid == ME {
            return Ok(ME.to_owned());
        }
        let canonical: Option<String> = self
            .tx
            .one(
                "SELECT canonical FROM aliases WHERE alias = ?1",
                [jid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(canonical.unwrap_or_else(|| jid.to_owned()))
    }

    /// Record that `alias` and `canonical` are the same identity, and fold
    /// anything stored under the alias into the canonical record.
    pub fn add_alias(&self, alias: &str, canonical: &str) -> Result<()> {
        let canonical = self.resolve(canonical)?;
        let alias_now = self.resolve(alias)?;
        if alias == canonical || alias_now == canonical {
            return Ok(());
        }
        self.tx.run(
            "INSERT INTO aliases (alias, canonical) VALUES (?1, ?2)
             ON CONFLICT (alias) DO UPDATE SET canonical = excluded.canonical",
            params![alias, canonical],
        )?;
        // Anything that pointed at the alias now points at the canonical id.
        self.tx.run(
            "UPDATE aliases SET canonical = ?2 WHERE canonical = ?1",
            params![alias, canonical],
        )?;
        let edits = self.take_edits(alias, &canonical)?;
        self.merge_chat(alias, &canonical)?;
        // Senders in groups: drop duplicates first, then rename the rest.
        self.tx.run(
            "DELETE FROM messages WHERE sender_jid = ?1 AND EXISTS (
                 SELECT 1 FROM messages o WHERE o.chat_jid = messages.chat_jid
                   AND o.sender_jid = ?2 AND o.msg_id = messages.msg_id)",
            params![alias, canonical],
        )?;
        self.tx.run(
            "UPDATE messages SET sender_jid = ?2 WHERE sender_jid = ?1",
            params![alias, canonical],
        )?;
        self.merge_deletions(alias, &canonical)?;
        self.put_edits(edits)?;
        self.tx.run(
            "INSERT INTO contacts (jid, full_name, push_name)
             SELECT ?2, full_name, push_name FROM contacts WHERE jid = ?1
             ON CONFLICT (jid) DO UPDATE SET
                 full_name = COALESCE(contacts.full_name, excluded.full_name),
                 push_name = COALESCE(contacts.push_name, excluded.push_name)",
            params![alias, canonical],
        )?;
        Ok(())
    }

    /// A deletion can precede the chat itself. Replay it after normalizing
    /// both chat and sender, regardless of which identity held the message.
    pub(super) fn merge_deletions(&self, from: &str, to: &str) -> Result<()> {
        for table in ["hidden", "tombstones"] {
            let mut stmt = self.tx.prepare_cached(&format!(
                "SELECT chat_jid, sender_jid, msg_id FROM {table}
                 WHERE chat_jid = ?1 OR sender_jid = ?1 OR chat_jid = ?2 OR sender_jid = ?2"
            ))?;
            let markers = stmt
                .query_map(params![from, to], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if markers.is_empty() {
                continue;
            }
            self.tx.run(
                &format!("DELETE FROM {table} WHERE chat_jid = ?1 OR sender_jid = ?1"),
                [from],
            )?;
            for (chat, sender, id) in markers {
                if table == "hidden" {
                    self.hide(&chat, &sender, sender == ME, &id)?;
                } else {
                    self.revoke(&chat, &sender, sender == ME, &id)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn merge_chat(&self, from: &str, to: &str) -> Result<()> {
        self.merge_kept(from, to)?;
        let exists: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM chats WHERE jid = ?1)",
            [from],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(());
        }
        self.tx.run(
            "INSERT INTO chats (jid, name, last_ts, unread, pinned, archived, cleared_ts,
                 read_upto, read_at, marked_at, background, draft, muted_until)
             SELECT ?2, name, last_ts, unread, pinned, archived, cleared_ts,
                 read_upto, read_at, marked_at, background, draft, muted_until FROM chats WHERE jid = ?1
             ON CONFLICT (jid) DO UPDATE SET
                 name = COALESCE(chats.name, excluded.name),
                 last_ts = MAX(chats.last_ts, excluded.last_ts),
                 unread = chats.unread + excluded.unread,
                 pinned = MAX(chats.pinned, excluded.pinned),
                 archived = MIN(chats.archived, excluded.archived),
                 cleared_ts = MAX(chats.cleared_ts, excluded.cleared_ts),
                 read_upto = MAX(chats.read_upto, excluded.read_upto),
                 read_at = MAX(chats.read_at, excluded.read_at),
                 marked_at = CASE WHEN MAX(chats.read_at, excluded.read_at) >
                                       MAX(chats.marked_at, excluded.marked_at)
                                  THEN 0 ELSE MAX(chats.marked_at, excluded.marked_at) END,
                 draft = COALESCE(chats.draft, excluded.draft),
                 muted_until = CASE WHEN -1 IN (chats.muted_until, excluded.muted_until)
                                    THEN -1 ELSE MAX(chats.muted_until, excluded.muted_until) END,
                 background = COALESCE(chats.background, excluded.background)",
            params![from, to],
        )?;
        self.tx.run(
            "DELETE FROM messages WHERE chat_jid = ?1 AND EXISTS (
                 SELECT 1 FROM messages o WHERE o.chat_jid = ?2
                   AND o.sender_jid = messages.sender_jid AND o.msg_id = messages.msg_id)",
            params![from, to],
        )?;
        self.tx.run(
            "UPDATE messages SET chat_jid = ?2 WHERE chat_jid = ?1",
            params![from, to],
        )?;
        self.tx.run(
            "UPDATE security_changes SET chat_jid = ?2 WHERE chat_jid = ?1",
            params![from, to],
        )?;
        self.tx.run("DELETE FROM chats WHERE jid = ?1", [from])?;
        // Each side may have known about reading the other didn't.
        self.clamp_unread(to)
    }

    pub fn set_contact(
        &self,
        jid: &str,
        full_name: Option<&str>,
        push_name: Option<&str>,
    ) -> Result<()> {
        let jid = self.resolve(jid)?;
        let full = full_name.filter(|n| !n.is_empty());
        let push = push_name.filter(|n| !n.is_empty());
        if full.is_none() && push.is_none() {
            return Ok(());
        }
        self.tx.run(
            "INSERT INTO contacts (jid, full_name, push_name) VALUES (?1, ?2, ?3)
             ON CONFLICT (jid) DO UPDATE SET
                 full_name = COALESCE(excluded.full_name, contacts.full_name),
                 push_name = COALESCE(excluded.push_name, contacts.push_name)
             -- Every message brings its sender's name. The same one again must
             -- not count as a change, or each reloads whatever chat is open.
             WHERE COALESCE(excluded.full_name, contacts.full_name) IS NOT contacts.full_name
                OR COALESCE(excluded.push_name, contacts.push_name) IS NOT contacts.push_name",
            params![jid, full, push],
        )?;
        Ok(())
    }

    /// Who wrote a message, as stored. Others, such as a group admin
    /// deleting our message, name us by our address.
    pub(super) fn author(&self, sender: &str, from_me: bool) -> Result<String> {
        if from_me || self.is_me(sender)? {
            Ok(ME.to_owned())
        } else {
            self.resolve(sender)
        }
    }

    /// Whether a jid is this account (its phone number or linked id).
    pub fn is_me(&self, jid: &str) -> Result<bool> {
        Ok(self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key IN ('own_pn', 'own_lid') AND value = ?1)",
            [jid],
            |r| r.get(0),
        )?)
    }
}
