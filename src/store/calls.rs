//! Every call, whichever chat it was in.
use super::*;

/// A call, for the list of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallEntry {
    pub row: i64,
    pub ts: i64,
    pub chat_jid: String,
    pub chat_name: String,
    pub from_me: bool,
    /// Who rang, in a group.
    pub caller: Option<String>,
    /// What became of it, as in the chat.
    pub line: String,
}

impl CallEntry {
    pub fn missed(&self) -> bool {
        !self.from_me && crate::calls::is_missed(&self.line)
    }
}

impl Store {
    /// Calls from the newest, or from the one `before` names by its time and
    /// row; only those missed, if asked.
    pub fn calls(
        &self,
        missed: bool,
        before: Option<(i64, i64)>,
        limit: usize,
    ) -> Result<Vec<CallEntry>> {
        let (ts, row) = before.unwrap_or((i64::MAX, i64::MAX));
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.row, m.ts, m.chat_jid,
                    COALESCE(c.name, cc.full_name, cc.push_name),
                    m.from_me, m.sender_jid, COALESCE(ct.full_name, ct.push_name), m.body
             FROM messages m
             LEFT JOIN chats c ON c.jid = m.chat_jid
             LEFT JOIN contacts cc ON cc.jid = m.chat_jid
             LEFT JOIN contacts ct ON ct.jid = m.sender_jid
             WHERE m.kind = 'call' AND (m.ts, m.row) < (?1, ?2)
               AND (NOT ?3 OR m.from_me = 0 AND m.body LIKE 'Missed %')
             ORDER BY m.ts DESC, m.row DESC
             LIMIT ?4",
        )?;
        let calls = stmt.query_map(params![ts, row, missed, limit as i64], |r| {
            let chat_jid: String = r.get(2)?;
            let from_me: bool = r.get(4)?;
            let sender: String = r.get(5)?;
            let name: Option<String> = r.get(6)?;
            let in_group = !from_me && chat_jid.ends_with("@g.us") && sender != chat_jid;
            Ok(CallEntry {
                row: r.get(0)?,
                ts: r.get(1)?,
                chat_name: r
                    .get::<_, Option<String>>(3)?
                    .unwrap_or_else(|| display_jid(&chat_jid)),
                caller: in_group.then(|| name.unwrap_or_else(|| display_jid(&sender))),
                chat_jid,
                from_me,
                line: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
            })
        })?;
        Ok(calls.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{A, msg, store};
    use super::*;
    use crate::calls::{Outcome, describe};

    #[test]
    fn calls_of_every_chat_are_listed_in_order_and_by_page() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "text", 5, "Missed voice call"))?;
            for i in 0..25 {
                let outcome = if i % 5 == 0 {
                    Outcome::Missed
                } else {
                    Outcome::Answered(60)
                };
                let chat = if i % 2 == 0 { A } else { "1-2@g.us" };
                // Far enough apart that none counts as another's record.
                let mut call = msg(chat, A, &format!("c{i}"), 1000 * (i + 1), "");
                call.kind = Kind::Call;
                call.body = Some(describe(i % 3 == 0, outcome));
                w.insert_message(&call)?;
            }
            // Theirs to miss, not ours.
            let mut ours = msg(A, ME, "ours", 90_000, "");
            ours.kind = Kind::Call;
            ours.from_me = true;
            ours.body = Some(describe(false, Outcome::NoAnswer));
            w.insert_message(&ours)?;
            Ok(())
        })
        .unwrap();
        let all = s.calls(false, None, 100).unwrap();
        assert_eq!(all.len(), 26, "a text about a call is no call");
        assert!(all.is_sorted_by(|a, b| a.ts > b.ts));
        let first = s.calls(false, None, 10).unwrap();
        let last = first.last().unwrap();
        let next = s.calls(false, Some((last.ts, last.row)), 10).unwrap();
        assert_eq!([first, next].concat(), all[..20]);
        let missed = s.calls(true, None, 100).unwrap();
        assert_eq!(missed.len(), 5);
        assert!(missed.iter().all(CallEntry::missed));
        assert_eq!(all.iter().filter(|c| c.missed()).count(), 5);
        assert!(all.iter().all(|c| c.caller.is_some() == (c.chat_jid != A)));
    }

    #[test]
    fn listing_calls_does_not_read_every_message() {
        let s = store();
        let plan: Vec<String> = s
            .conn
            .prepare(
                "EXPLAIN QUERY PLAN SELECT row FROM messages m WHERE m.kind = 'call'
                 AND (m.ts, m.row) < (5, 5) ORDER BY m.ts DESC, m.row DESC LIMIT 9",
            )
            .unwrap()
            .query_map([], |r| r.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(plan.iter().all(|p| p.contains("calls_by_time")), "{plan:?}");
    }
}
