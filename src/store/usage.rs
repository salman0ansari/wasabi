//! What the downloaded files take, and removing some of them.
use super::*;

/// What a chat's downloads take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatUsage {
    pub jid: String,
    pub name: String,
    pub bytes: u64,
    pub files: u64,
}

/// A downloaded file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFile {
    pub row: i64,
    pub ts: i64,
    pub chat_jid: String,
    pub chat_name: String,
    pub kind: Kind,
    /// Its name or caption, or what it is.
    pub title: String,
    pub bytes: u64,
}

/// Free space inside the database worth giving back to the disk.
const WORTH_IT: i64 = 8 * 1024 * 1024;

impl Store {
    /// What each chat's downloads take, the most first.
    pub fn usage_by_chat(&self) -> Result<Vec<ChatUsage>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT u.chat_jid, COALESCE(c.name, cc.full_name, cc.push_name), u.bytes, u.files
             FROM (SELECT m.chat_jid, SUM(length(f.data)) AS bytes, COUNT(*) AS files
                   FROM media_cache f JOIN messages m ON m.row = f.row
                   GROUP BY m.chat_jid) u
             LEFT JOIN chats c ON c.jid = u.chat_jid
             LEFT JOIN contacts cc ON cc.jid = u.chat_jid
             ORDER BY u.bytes DESC, u.chat_jid",
        )?;
        let chats = stmt.query_map([], |r| {
            let jid: String = r.get(0)?;
            Ok(ChatUsage {
                name: r
                    .get::<_, Option<String>>(1)?
                    .unwrap_or_else(|| display_jid(&jid)),
                jid,
                bytes: r.get::<_, i64>(2)?.max(0) as u64,
                files: r.get::<_, i64>(3)?.max(0) as u64,
            })
        })?;
        Ok(chats.collect::<rusqlite::Result<_>>()?)
    }

    /// The largest downloaded files, in one chat or all of them.
    pub fn largest_files(&self, chat: Option<&str>, limit: usize) -> Result<Vec<StoredFile>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.row, m.ts, m.chat_jid, COALESCE(c.name, cc.full_name, cc.push_name),
                    m.kind, m.body, length(f.data)
             FROM media_cache f JOIN messages m ON m.row = f.row
             LEFT JOIN chats c ON c.jid = m.chat_jid
             LEFT JOIN contacts cc ON cc.jid = m.chat_jid
             WHERE ?1 IS NULL OR m.chat_jid = ?1
             ORDER BY length(f.data) DESC, m.row DESC
             LIMIT ?2",
        )?;
        let files = stmt.query_map(params![chat, limit as i64], |r| {
            let chat_jid: String = r.get(2)?;
            let kind = Kind::parse(&r.get::<_, String>(4)?);
            let body: Option<String> = r.get(5)?;
            Ok(StoredFile {
                row: r.get(0)?,
                ts: r.get(1)?,
                chat_name: r
                    .get::<_, Option<String>>(3)?
                    .unwrap_or_else(|| display_jid(&chat_jid)),
                chat_jid,
                kind,
                title: preview(kind, body.as_deref()),
                bytes: r.get::<_, i64>(6)?.max(0) as u64,
            })
        })?;
        Ok(files.collect::<rusqlite::Result<_>>()?)
    }

    /// Give space that deleting left empty back to the disk. This rewrites
    /// the file, so only when there is much of it.
    pub fn give_back(&self) -> Result<()> {
        let of = |what: &str| self.conn.query_row(what, [], |r| r.get::<_, i64>(0));
        if of("PRAGMA freelist_count")? * of("PRAGMA page_size")? < WORTH_IT {
            return Ok(());
        }
        self.conn.execute_batch("VACUUM")?;
        self.checkpoint()
    }
}

impl Writer<'_> {
    /// Remove these messages' downloaded files. The messages stay.
    pub fn drop_files(&self, rows: &[i64]) -> Result<()> {
        for row in rows {
            self.tx
                .run("DELETE FROM media_cache WHERE row = ?1", [row])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{A, B, msg};
    use super::*;

    fn with_files(s: &mut Store, files: &[(&str, &str, usize)]) {
        s.write(|w| {
            for (i, &(chat, id, size)) in files.iter().enumerate() {
                let mut m = msg(chat, chat, id, i as i64, id);
                m.kind = Kind::Image;
                m.raw = Some(vec![]);
                w.insert_message(&m)?;
                let key = MediaKey {
                    row: w.tx.last_insert_rowid(),
                    chat: chat.into(),
                    sender: chat.into(),
                    id: id.into(),
                };
                let row =
                    w.tx.one("SELECT row FROM messages WHERE msg_id = ?1", [id], |r| {
                        r.get(0)
                    })?;
                assert!(w.cache_media(&MediaKey { row, ..key }, &vec![7; size], i64::MAX)?);
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn files_are_counted_by_chat_and_removed_one_by_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(&dir.path().join("t.db")).unwrap();
        with_files(&mut s, &[(A, "a1", 10), (B, "b1", 500), (A, "a2", 300)]);
        let usage = |s: &Store| -> Vec<(String, u64, u64)> {
            let all = s.usage_by_chat().unwrap();
            all.into_iter().map(|u| (u.jid, u.bytes, u.files)).collect()
        };
        assert_eq!(usage(&s), [(B.into(), 500, 1), (A.into(), 310, 2)]);
        let files = s.largest_files(None, 2).unwrap();
        assert_eq!(
            files.iter().map(|f| f.bytes).collect::<Vec<_>>(),
            [500, 300]
        );
        let in_a = s.largest_files(Some(A), 9).unwrap();
        assert_eq!(in_a.len(), 2);

        s.write(|w| w.drop_files(&[in_a[0].row])).unwrap();
        assert_eq!(usage(&s), [(B.into(), 500, 1), (A.into(), 10, 1)]);
        assert_eq!(s.media_bytes().unwrap(), 510);
        assert_eq!(s.messages(A, None, 9).unwrap().len(), 2, "messages stay");
    }

    #[test]
    fn removing_files_makes_the_database_smaller() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut s = Store::open(&path).unwrap();
        with_files(&mut s, &[(A, "big", 12 << 20), (A, "lunch", 1000)]);
        s.checkpoint().unwrap();
        let size = || std::fs::metadata(&path).unwrap().len();
        let before = size();
        let big = s.largest_files(None, 1).unwrap()[0].row;
        s.write(|w| w.drop_files(&[big])).unwrap();
        s.give_back().unwrap();
        assert!(
            size() + (12 << 20) <= before + 4096,
            "{before} -> {}",
            size()
        );
        // Rows keep their numbers, which the index and the files go by.
        let hit = &s.search("lunch", None, None, 5).unwrap()[0];
        assert_eq!(s.largest_files(None, 5).unwrap()[0].row, hit.row);
    }
}
