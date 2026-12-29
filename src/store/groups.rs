//! Groups and their members.
use super::*;

impl Store {
    /// Who can be mentioned in a group, by name, leaving out ourselves.
    pub fn members(&self, chat: &str) -> Result<Vec<Member>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.jid, COALESCE(ct.full_name, ct.push_name)
             FROM members m
             LEFT JOIN aliases a ON a.alias = m.jid
             LEFT JOIN contacts ct ON ct.jid = COALESCE(a.canonical, m.jid)
             WHERE m.chat_jid = ?1
               AND m.jid NOT IN (SELECT value FROM meta WHERE key IN ('own_pn', 'own_lid'))",
        )?;
        let mut members = stmt
            .query_map([chat], |r| {
                let jid: String = r.get(0)?;
                let name: Option<String> = r.get(1)?;
                let number = jid.split(['@', ':']).next().unwrap_or_default().to_owned();
                Ok(Member {
                    name: name.unwrap_or(number),
                    jid,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        members.sort_by_key(|m| m.name.to_lowercase());
        Ok(members)
    }

    /// A group's info, if it has ever been fetched.
    pub fn group_info(&self, chat: &str) -> Result<Option<GroupInfo>> {
        let facts = self
            .conn
            .prepare_cached("SELECT description, created, creator FROM groups WHERE chat_jid = ?1")?
            .query_row([chat], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .optional()?;
        let Some((description, created, creator)) = facts else {
            return Ok(None);
        };
        let user = |jid: &str| jid.split(['@', ':']).next().unwrap_or_default().to_owned();
        let own: Vec<String> = self
            .conn
            .prepare_cached("SELECT value FROM meta WHERE key IN ('own_pn', 'own_lid')")?
            .query_map([], |r| r.get::<_, String>(0))?
            .map(|j| j.map(|j| user(&j)))
            .collect::<rusqlite::Result<_>>()?;
        let mut members: Vec<GroupMember> = self
            .conn
            .prepare_cached(
                "SELECT m.jid, m.admin, COALESCE(ct.full_name, ct.push_name)
                 FROM members m
                 LEFT JOIN aliases a ON a.alias = m.jid
                 LEFT JOIN contacts ct ON ct.jid = COALESCE(a.canonical, m.jid)
                 WHERE m.chat_jid = ?1",
            )?
            .query_map([chat], |r| {
                let jid: String = r.get(0)?;
                let name: Option<String> = r.get(2)?;
                Ok(GroupMember {
                    me: own.contains(&user(&jid)),
                    jid: jid.clone(),
                    name: name.unwrap_or_else(|| user(&jid)),
                    admin: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        for m in members.iter_mut().filter(|m| m.me) {
            m.name = "You".into();
        }
        members.sort_by_key(|m| (!m.admin, !m.me, m.name.to_lowercase()));
        let creator = match creator {
            Some(jid) => Some(
                self.mention_name(&user(&jid))?
                    .unwrap_or_else(|| user(&jid)),
            ),
            None => None,
        };
        Ok(Some(GroupInfo {
            description,
            created,
            creator,
            members,
        }))
    }

    /// Membership and admin status, as last fetched. None means we
    /// are not in the stored member list.
    pub fn own_group_role(&self, chat: &str) -> Result<Option<bool>> {
        let user = |jid: &str| jid.split(['@', ':']).next().unwrap_or_default().to_owned();
        let own: Vec<String> = self
            .conn
            .prepare_cached("SELECT value FROM meta WHERE key IN ('own_pn', 'own_lid')")?
            .query_map([], |r| r.get::<_, String>(0))?
            .map(|j| j.map(|j| user(&j)))
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = self
            .conn
            .prepare_cached("SELECT jid,admin FROM members WHERE chat_jid = ?1")?;
        let mut rows = stmt.query([chat])?;
        while let Some(row) = rows.next()? {
            if own.contains(&user(&row.get::<_, String>(0)?)) {
                return Ok(Some(row.get(1)?));
            }
        }
        Ok(None)
    }
}

impl Writer<'_> {
    /// The members of a group that `text` mentions as "@<number>".
    pub(super) fn mentioned_members(&self, chat: &str, text: &str) -> Result<Vec<String>> {
        let users = mentioned_users(text);
        if users.is_empty() || !chat.ends_with("@g.us") {
            return Ok(Vec::new());
        }
        let mut st = self
            .tx
            .prepare_cached("SELECT jid FROM members WHERE chat_jid = ?1")?;
        let members = st
            .query_map([chat], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(members
            .into_iter()
            .filter(|jid| {
                let user = jid.split(['@', ':']).next().unwrap_or_default();
                users.contains(&user)
            })
            .collect())
    }

    /// Keep what a group says about itself, members included.
    pub fn set_group(&self, chat: &str, facts: &GroupFacts) -> Result<()> {
        self.tx.run(
            "INSERT INTO groups (chat_jid, description, created, creator) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (chat_jid) DO UPDATE SET description = excluded.description,
                 created = excluded.created, creator = excluded.creator",
            rusqlite::params![chat, facts.description, facts.created, facts.creator],
        )?;
        if let Some(subject) = &facts.subject {
            self.upsert_chat(chat, Some(subject), None, None, None)?;
        }
        if let Some((timer, locked)) = facts.settings {
            self.set_timer(chat, timer)?;
            self.set_group_locked(chat, locked)?;
        }
        self.set_members(chat, &facts.members)
    }

    /// A group we just made or joined: list it, as of `ts`, before any
    /// message arrives.
    pub fn joined(&self, chat: &str, ts: i64) -> Result<()> {
        self.upsert_chat(chat, None, None, None, None)?;
        self.tx.run(
            "UPDATE chats SET last_ts = MAX(last_ts, ?2) WHERE jid = ?1",
            rusqlite::params![chat, ts],
        )?;
        Ok(())
    }

    /// Replace a group's member list: each member and whether they're an
    /// admin.
    pub fn set_members(&self, chat: &str, members: &[(String, bool)]) -> Result<()> {
        self.tx
            .run("DELETE FROM members WHERE chat_jid = ?1", [chat])?;
        let mut st = self.tx.prepare_cached(
            "INSERT OR IGNORE INTO members (chat_jid, jid, admin) VALUES (?1, ?2, ?3)",
        )?;
        for (jid, admin) in members {
            st.execute(rusqlite::params![chat, jid, admin])?;
        }
        Ok(())
    }
}
