//! What the contact and group panels keep: who is blocked, each chat's
//! disappearing-message timer and the groups shared with someone.
use std::collections::HashSet;

use super::{Member, Store, Writer, sql::Sql};
use anyhow::Result;

impl Writer<'_> {
    /// Replace the list of blocked contacts, under their chats' addresses.
    pub fn set_blocklist(&self, ids: &[String]) -> Result<()> {
        let mut all = Vec::with_capacity(ids.len());
        for id in ids {
            all.push(self.resolve(id)?);
        }
        all.sort();
        all.dedup();
        self.set_meta("blocked", &all.join("\n"))
    }

    /// Add or take off one contact, known by any of these addresses.
    pub fn set_blocked(&self, ids: &[String], blocked: bool) -> Result<()> {
        let mut list = read_list(self.tx)?;
        for id in ids {
            let chat = self.resolve(id)?;
            list.retain(|b| *b != chat && b != id);
            if blocked {
                list.push(chat);
            }
        }
        self.set_meta("blocked", &list.join("\n"))
    }

    /// A chat's disappearing-message timer in seconds; 0 is off.
    pub fn set_timer(&self, chat: &str, secs: u32) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.set_meta(&format!("timer:{chat}"), &secs.to_string())
    }

    /// Whether only admins may change the group's settings.
    pub fn set_group_locked(&self, chat: &str, locked: bool) -> Result<()> {
        self.set_meta(&format!("locked:{chat}"), if locked { "1" } else { "0" })
    }
}

fn read_list(conn: &rusqlite::Connection) -> Result<Vec<String>> {
    use rusqlite::OptionalExtension;
    let list: Option<String> = conn
        .one("SELECT value FROM meta WHERE key = 'blocked'", [], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(list
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect())
}

impl Store {
    pub fn blocked(&self) -> Result<HashSet<String>> {
        Ok(read_list(&self.conn)?.into_iter().collect())
    }

    /// None until WhatsApp has told us.
    pub fn timer(&self, chat: &str) -> Result<Option<u32>> {
        Ok(self
            .meta(&format!("timer:{chat}"))?
            .and_then(|v| v.parse().ok()))
    }

    /// None until the group has been read.
    pub fn group_locked(&self, chat: &str) -> Result<Option<bool>> {
        Ok(self.meta(&format!("locked:{chat}"))?.map(|v| v == "1"))
    }

    /// The groups we're both in, by name. Only those whose members have
    /// been read: asking WhatsApp for every group's would be too much.
    pub fn common_groups(&self, jid: &str) -> Result<Vec<Member>> {
        let groups: Vec<String> = self
            .conn
            .prepare_cached(
                "SELECT DISTINCT m.chat_jid FROM members m
                 LEFT JOIN aliases a ON a.alias = m.jid
                 WHERE COALESCE(a.canonical, m.jid) = ?1",
            )?
            .query_map([jid], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for jid in groups {
            if self.own_group_role(&jid)?.is_some() {
                let name = self.chat_name(&jid)?;
                out.push(Member { jid, name });
            }
        }
        out.sort_by_key(|g| g.name.to_lowercase());
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{GroupFacts, Store};

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("t.db")).unwrap();
        (dir, store)
    }

    #[test]
    fn blocking_follows_the_chat_whichever_address_is_used() {
        let (_dir, mut s) = store();
        let (pn, lid) = ("111@s.whatsapp.net", "999@lid");
        s.write(|w| {
            w.add_alias(lid, pn)?;
            w.set_blocklist(&[lid.into()])
        })
        .unwrap();
        assert!(s.blocked().unwrap().contains(pn));
        s.write(|w| w.set_blocked(&[lid.into()], false)).unwrap();
        assert!(s.blocked().unwrap().is_empty());
        s.write(|w| w.set_blocked(&[pn.into()], true)).unwrap();
        assert_eq!(s.blocked().unwrap().len(), 1);
    }

    #[test]
    fn timers_and_shared_groups_are_remembered() {
        let (_dir, mut s) = store();
        let (them, us, g) = ("111@s.whatsapp.net", "999@s.whatsapp.net", "5@g.us");
        assert_eq!(s.timer(them).unwrap(), None);
        s.write(|w| {
            w.set_timer(them, 86_400)?;
            w.set_meta("own_pn", us)?;
            w.set_group(
                g,
                &GroupFacts {
                    subject: Some("Trip".into()),
                    members: vec![(them.into(), false), (us.into(), false)],
                    settings: Some((0, true)),
                    ..Default::default()
                },
            )
        })
        .unwrap();
        assert_eq!(s.timer(them).unwrap(), Some(86_400));
        assert_eq!(s.timer(g).unwrap(), Some(0));
        assert_eq!(s.group_locked(g).unwrap(), Some(true));
        let common = s.common_groups(them).unwrap();
        assert_eq!(common.len(), 1);
        assert_eq!(common[0].name, "Trip");
        assert!(s.common_groups("222@s.whatsapp.net").unwrap().is_empty());
    }
}
