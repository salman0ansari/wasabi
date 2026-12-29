//! Polls and their votes.
use super::*;

impl Store {
    /// A poll's options with their votes, if its options are known.
    pub(super) fn poll(&self, chat: &str, poll_id: &str) -> Result<Option<crate::model::Poll>> {
        let names: Vec<String> = self
            .conn
            .prepare_cached(
                "SELECT name FROM poll_options WHERE chat_jid = ?1 AND poll_id = ?2 ORDER BY ix",
            )?
            .query_map([chat, poll_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if names.is_empty() {
            return Ok(None);
        }
        let mut options: Vec<crate::model::PollOption> = names
            .into_iter()
            .map(|name| crate::model::PollOption {
                name,
                votes: 0,
                mine: false,
            })
            .collect();
        let mut voters = 0;
        let mut st = self.conn.prepare_cached(
            "SELECT voter, choices FROM poll_votes
             WHERE chat_jid = ?1 AND poll_id = ?2 AND choices != ''",
        )?;
        let votes = st.query_map([chat, poll_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for vote in votes {
            let (voter, choices) = vote?;
            voters += 1;
            for ix in choices.split(',').filter_map(|c| c.parse::<usize>().ok()) {
                if let Some(option) = options.get_mut(ix) {
                    option.votes += 1;
                    option.mine |= voter == ME;
                }
            }
        }
        let selectable: u32 = self
            .conn
            .prepare_cached("SELECT selectable FROM polls WHERE chat_jid = ?1 AND poll_id = ?2")?
            .query_row([chat, poll_id], |r| r.get(0))
            .optional()?
            .unwrap_or(1);
        Ok(Some(crate::model::Poll {
            options,
            voters,
            multiple: selectable != 1,
        }))
    }
}

impl Writer<'_> {
    /// Keep a poll's options, in order, and how many each voter may choose
    /// (0 for any).
    pub fn set_poll_options(
        &self,
        chat: &str,
        poll_id: &str,
        options: &[String],
        selectable: u32,
    ) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT OR REPLACE INTO polls (chat_jid, poll_id, selectable) VALUES (?1, ?2, ?3)",
            rusqlite::params![chat, poll_id, selectable],
        )?;
        let mut st = self.tx.prepare_cached(
            "INSERT OR REPLACE INTO poll_options (chat_jid, poll_id, ix, name) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (ix, name) in options.iter().enumerate() {
            st.execute(rusqlite::params![chat, poll_id, ix as i64, name])?;
        }
        Ok(())
    }

    /// The options a voter chose, by number; none takes their vote back. An
    /// older vote never replaces a newer one.
    pub fn poll_vote(
        &self,
        chat: &str,
        poll_id: &str,
        voter: &str,
        ts_ms: i64,
        choices: &[usize],
    ) -> Result<()> {
        let chat = self.resolve(chat)?;
        let voter = if voter == ME {
            ME.to_owned()
        } else {
            self.resolve(voter)?
        };
        let choices = choices
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",");
        self.tx.run(
            "INSERT INTO poll_votes (chat_jid, poll_id, voter, ts, choices) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (chat_jid, poll_id, voter) DO UPDATE
                 SET ts = excluded.ts, choices = excluded.choices
                 WHERE excluded.ts >= poll_votes.ts",
            rusqlite::params![chat, poll_id, voter, ts_ms, choices],
        )?;
        Ok(())
    }

    /// Polls whose options were never kept, with their stored originals.
    pub fn polls_without_options(&self) -> Result<Vec<(String, String, Vec<u8>)>> {
        let mut st = self.tx.prepare_cached(
            "SELECT m.chat_jid, m.msg_id, m.raw FROM messages m
             WHERE m.kind = 'poll' AND m.raw IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM poll_options o
                               WHERE o.chat_jid = m.chat_jid AND o.poll_id = m.msg_id)",
        )?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// A stored poll, for voting on it.
    pub fn poll_source(&self, row: i64) -> Result<Option<(MessageTarget, PollSource)>> {
        let Some(target) = self.message_target(row)? else {
            return Ok(None);
        };
        let raw: Option<Vec<u8>> = self
            .tx
            .one(
                "SELECT raw FROM messages WHERE row = ?1 AND kind = 'poll'",
                [row],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(raw.map(|raw| {
            let source = PollSource {
                raw,
                creator: target.sender_jid.clone(),
                from_me: target.from_me,
            };
            (target, source)
        }))
    }

    /// Keep an encrypted vote until its poll is known and it can be opened.
    pub fn pend_poll_vote(&self, vote: &PendingVote) -> Result<()> {
        let chat = self.resolve(&vote.chat_jid)?;
        let voter = if vote.voter == ME {
            ME.to_owned()
        } else {
            self.resolve(&vote.voter)?
        };
        self.tx.run(
            "INSERT OR IGNORE INTO poll_pending (chat_jid, poll_id, voter, ts, payload, iv)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![chat, vote.poll_id, voter, vote.ts_ms, vote.payload, vote.iv],
        )?;
        Ok(())
    }

    /// Take the pending votes whose polls are stored, with what opening them
    /// needs. Votes for polls not seen yet stay.
    pub fn take_poll_votes(&self) -> Result<Vec<(PendingVote, PollSource)>> {
        let mut st = self.tx.prepare_cached(
            "SELECT p.chat_jid, p.poll_id, p.voter, p.ts, p.payload, p.iv,
                    m.raw, m.sender_jid, m.from_me
             FROM poll_pending p
             -- In this order: there are few votes waiting, and usually none.
             CROSS JOIN messages m ON m.chat_jid = p.chat_jid AND m.msg_id = p.poll_id
                 AND m.kind = 'poll' AND m.raw IS NOT NULL",
        )?;
        let taken = st
            .query_map([], |r| {
                Ok((
                    PendingVote {
                        chat_jid: r.get(0)?,
                        poll_id: r.get(1)?,
                        voter: r.get(2)?,
                        ts_ms: r.get(3)?,
                        payload: r.get(4)?,
                        iv: r.get(5)?,
                    },
                    PollSource {
                        raw: r.get(6)?,
                        creator: r.get(7)?,
                        from_me: r.get(8)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(st);
        for (v, _) in &taken {
            self.tx.run(
                "DELETE FROM poll_pending
                 WHERE chat_jid = ?1 AND poll_id = ?2 AND voter = ?3 AND ts = ?4",
                rusqlite::params![v.chat_jid, v.poll_id, v.voter, v.ts_ms],
            )?;
        }
        Ok(taken)
    }
}
