//! Finding messages by their words.
use super::*;

/// Whether a read ended because it was told to, see
/// [`Store::stopper`].
pub fn was_stopped(e: &anyhow::Error) -> bool {
    e.downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code)
        == Some(rusqlite::ErrorCode::OperationInterrupted)
}

impl Store {
    /// Ends whatever this connection is reading, from any thread.
    pub fn stopper(&self) -> rusqlite::InterruptHandle {
        self.conn.get_interrupt_handle()
    }

    /// Messages matching `query`, newest first, in one chat or all of them.
    /// `before` is the time and row of the last one on the page before.
    pub fn search(
        &self,
        query: &str,
        chat: Option<&str>,
        before: Option<(i64, i64)>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        let Some(fts) = fts_query(query) else {
            return Ok(Vec::new());
        };
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.row, m.ts, m.chat_jid,
                    COALESCE(c.name, cc.full_name, cc.push_name),
                    m.from_me, m.sender_jid, COALESCE(ct.full_name, ct.push_name),
                    snippet(messages_fts, 0, '', '', '…', 12)
             FROM messages_fts
             JOIN messages m ON m.row = messages_fts.rowid
             LEFT JOIN chats c ON c.jid = m.chat_jid
             LEFT JOIN contacts cc ON cc.jid = m.chat_jid
             LEFT JOIN contacts ct ON ct.jid = m.sender_jid
             -- The snippets are the slow part: only for the rows shown. The +
             -- has the matches read once, not once for each of those rows.
             WHERE messages_fts MATCH ?1 AND +messages_fts.rowid IN (
                 SELECT m.row FROM messages_fts f JOIN messages m ON m.row = f.rowid
                 WHERE f.messages_fts MATCH ?1
                   AND (m.chat_jid = ?2 OR ?2 IS NULL AND m.chat_jid != 'status@broadcast'
                        AND m.chat_jid NOT LIKE '%@newsletter')
                   AND m.kind != 'deleted'
                   AND (m.ts, m.row) < (?4, ?5)
                 ORDER BY m.ts DESC, m.row DESC
                 LIMIT ?3)
             ORDER BY m.ts DESC, m.row DESC",
        )?;
        let (ts, row) = before.unwrap_or((i64::MAX, i64::MAX));
        let hits = stmt
            .query_map(params![fts, chat, limit as i64, ts, row], |r| {
                let chat_jid: String = r.get(2)?;
                let from_me: bool = r.get(4)?;
                let sender: String = r.get(5)?;
                let sender_name: Option<String> = r.get(6)?;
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
                    snippet: r.get(7)?,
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
}
