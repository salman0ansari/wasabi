//! Messages of ours on their way out.
use super::*;

impl Store {
    /// One of our own messages, as plugins see it.
    pub fn sent_message(&self, row: i64) -> Result<Option<SentMessage>> {
        Ok(self
            .conn
            .one(
                "SELECT chat_jid, msg_id, ts, kind, body FROM messages
                 WHERE row = ?1 AND from_me = 1",
                [row],
                |r| {
                    let kind: String = r.get(3)?;
                    Ok(SentMessage {
                        chat: r.get(0)?,
                        id: r.get(1)?,
                        ts: r.get(2)?,
                        kind: Kind::parse(&kind),
                        text: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }
}

impl Writer<'_> {
    /// Save a forward of a stored message, with its outbox entry. False if
    /// it can't be forwarded: deleted, view-once, or media whose original
    /// wasn't kept.
    pub fn queue_forward(&self, chat: &str, msg_id: &str, source: i64, ts: i64) -> Result<bool> {
        let found = self
            .tx
            .one(
                "SELECT kind, body, raw FROM messages WHERE row = ?1
                 AND NOT EXISTS(SELECT 1 FROM uploads WHERE row=?1)",
                [source],
                |r| {
                    Ok((
                        Kind::parse(&r.get::<_, String>(0)?),
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<Vec<u8>>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((kind, body, raw)) = found else {
            return Ok(false);
        };
        let sendable = match kind {
            Kind::Deleted | Kind::ViewOnce | Kind::Album => false,
            Kind::Text => raw.is_some() || body.is_some(),
            _ => raw.is_some(),
        };
        if !sendable {
            return Ok(false);
        }
        self.enqueue(&NewMessage {
            chat_jid: chat.to_owned(),
            sender_jid: ME.to_owned(),
            msg_id: msg_id.to_owned(),
            from_me: true,
            ts,
            kind,
            body,
            status: Status::Queued,
            count_unread: false,
            raw,
            quote: None,
            forwarded: true,
        })
        .map(|row| row.is_some())
    }

    /// Queue a stored sticker to `chat` as a new message (not a forward),
    /// reusing its file on WhatsApp's servers. False if it can't be sent.
    pub fn queue_sticker(&self, chat: &str, msg_id: &str, source: i64, ts: i64) -> Result<bool> {
        let raw = self
            .tx
            .one(
                "SELECT raw FROM messages WHERE row = ?1 AND kind = 'sticker'
                 AND NOT EXISTS(SELECT 1 FROM uploads WHERE row=?1)",
                [source],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()?
            .flatten();
        let Some(raw) = raw.as_deref().and_then(crate::wa::fresh_sticker) else {
            return Ok(false);
        };
        self.enqueue(&NewMessage {
            chat_jid: chat.to_owned(),
            sender_jid: ME.to_owned(),
            msg_id: msg_id.to_owned(),
            from_me: true,
            ts,
            kind: Kind::Sticker,
            body: None,
            status: Status::Queued,
            count_unread: false,
            raw: Some(raw),
            quote: None,
            forwarded: false,
        })
        .map(|row| row.is_some())
    }

    /// Save a text message we're about to send, with its outbox entry.
    pub fn queue_text(
        &self,
        chat: &str,
        msg_id: &str,
        body: &str,
        ts: i64,
        reply_to: Option<i64>,
    ) -> Result<()> {
        self.queue_text_row(chat, msg_id, body, ts, reply_to)
            .map(|_| ())
    }

    pub(super) fn queue_text_row(
        &self,
        chat: &str,
        msg_id: &str,
        body: &str,
        ts: i64,
        reply_to: Option<i64>,
    ) -> Result<Option<i64>> {
        let quote = match reply_to {
            Some(row) => self
                .tx
                .one(
                    "SELECT msg_id, sender_jid, kind, body, raw, chat_jid
                     FROM messages WHERE row = ?1",
                    [row],
                    |r| {
                        let mut kind = Kind::parse(&r.get::<_, String>(2)?);
                        let mut body: Option<String> = r.get(3)?;
                        // A business message stored before wasabi could read it.
                        if kind == Kind::Unsupported
                            && let Some(text) = r
                                .get_ref(4)?
                                .as_blob_or_null()?
                                .and_then(crate::wa::business_body)
                        {
                            (kind, body) = (Kind::Text, Some(text));
                        }
                        Ok(NewQuote {
                            msg_id: r.get(0)?,
                            sender: Some(r.get(1)?),
                            preview: preview(kind, body.as_deref()),
                            chat: Some(r.get(5)?),
                        })
                    },
                )
                .optional()?,
            None => None,
        };
        self.enqueue(&NewMessage {
            chat_jid: chat.to_owned(),
            sender_jid: ME.to_owned(),
            msg_id: msg_id.to_owned(),
            from_me: true,
            ts,
            kind: Kind::Text,
            body: Some(body.to_owned()),
            status: Status::Queued,
            count_unread: false,
            raw: None,
            quote,
            forwarded: false,
        })
    }

    /// Save an answer to the business message at `reply_to`: it shows as the
    /// chosen text and is sent as `response`.
    pub fn queue_response(
        &self,
        chat: &str,
        msg_id: &str,
        label: &str,
        ts: i64,
        reply_to: i64,
        response: &[u8],
    ) -> Result<()> {
        if let Some(row) = self.queue_text_row(chat, msg_id, label, ts, Some(reply_to))? {
            self.tx.run(
                "UPDATE messages SET raw = ?2 WHERE row = ?1",
                params![row, response],
            )?;
        }
        Ok(())
    }

    /// Save a message written here that isn't plain text, such as a business
    /// message or a contact: it shows as `body` and is sent as `raw`.
    pub fn queue_composed(
        &self,
        chat: &str,
        msg_id: &str,
        kind: Kind,
        body: &str,
        ts: i64,
        raw: &[u8],
    ) -> Result<()> {
        if let Some(row) = self.queue_text_row(chat, msg_id, body, ts, None)? {
            self.tx.run(
                "UPDATE messages SET raw = ?2, kind = ?3 WHERE row = ?1",
                params![row, raw, kind.as_str()],
            )?;
        }
        Ok(())
    }

    /// The local bubble, the file and its outbox entry commit together.
    pub fn queue_media(&self, message: &NewMessage, bytes: &[u8]) -> Result<()> {
        anyhow::ensure!(
            message.from_me
                && message.raw.is_some()
                && message.status == Status::Queued
                && matches!(
                    message.kind,
                    Kind::Image
                        | Kind::Album
                        | Kind::Sticker
                        | Kind::Document
                        | Kind::Voice
                        | Kind::Video
                )
                && bytes.is_empty() == (message.kind == Kind::Album),
            "invalid attachment"
        );
        let Some(row) = self.enqueue(message)? else {
            return Ok(());
        };
        if !bytes.is_empty() {
            self.tx.run(
                "INSERT INTO uploads(row,data) VALUES (?1,?2)",
                params![row, bytes],
            )?;
        }
        Ok(())
    }

    /// Only a new local message gets an outbox entry. Acknowledgements
    /// carry no chat, so our outgoing ids must be unique across chats.
    pub(super) fn enqueue(&self, message: &NewMessage) -> Result<Option<i64>> {
        let known: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE sender_jid = 'me' AND msg_id = ?1)",
            [&message.msg_id],
            |r| r.get(0),
        )?;
        if known || !self.insert_message(message)? {
            return Ok(None);
        }
        let row = self.tx.one(
            "INSERT INTO outbox (row) SELECT row FROM messages
             WHERE sender_jid = 'me' AND msg_id = ?1 RETURNING row",
            [&message.msg_id],
            |r| r.get(0),
        )?;
        Ok(Some(row))
    }

    /// Outbox messages not yet handed to WhatsApp, oldest first.
    pub fn outbox_pending(&self) -> Result<Vec<Outgoing>> {
        let mut st = self.tx.prepare_cached(
            "SELECT m.row, m.chat_jid, m.msg_id, COALESCE(m.body, ''),
                    m.reply_id, m.reply_sender, m.reply_preview, q.raw, m.forwarded, m.raw, m.kind,
                    (SELECT value FROM meta WHERE key = 'timer:' || m.chat_jid), m.reply_chat
             FROM outbox o
             CROSS JOIN messages m ON m.row = o.row
             LEFT JOIN messages q ON q.chat_jid = COALESCE(m.reply_chat, m.chat_jid)
                 AND q.sender_jid = m.reply_sender AND q.msg_id = m.reply_id
             WHERE o.attempted = 0 ORDER BY m.row",
        )?;
        let rows = st.query_map([], |r| {
            let reply_id: Option<String> = r.get(4)?;
            let reply_sender: Option<String> = r.get(5)?;
            let quote = match (reply_id, reply_sender) {
                (Some(msg_id), Some(sender)) => Some(OutQuote {
                    msg_id,
                    sender,
                    preview: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    raw: r.get(7)?,
                    chat: r.get(12)?,
                }),
                _ => None,
            };
            let (forward, media, response) =
                match (r.get::<_, bool>(8)?, r.get::<_, Option<Vec<u8>>>(9)?) {
                    // Everything else has a file to upload first.
                    (false, raw)
                        if !matches!(r.get::<_, String>(10)?.as_str(), "text" | "contact") =>
                    {
                        (None, raw, None)
                    }
                    (false, raw) => (None, None, raw),
                    (true, Some(raw)) => (Some(ForwardBody::Raw(raw)), None, None),
                    (true, None) => (Some(ForwardBody::Text), None, None),
                };
            Ok(Outgoing {
                row: r.get(0)?,
                chat_jid: r.get(1)?,
                msg_id: r.get(2)?,
                body: r.get(3)?,
                quote,
                forward,
                media,
                response,
                mentions: Vec::new(),
                expiration: r
                    .get::<_, Option<String>>(11)?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
            })
        })?;
        let mut out: Vec<Outgoing> = rows.collect::<rusqlite::Result<_>>()?;
        drop(st);
        for m in &mut out {
            m.mentions = self.mentioned_members(&m.chat_jid, &m.body)?;
        }
        Ok(out)
    }

    /// Record that a send is being handed to WhatsApp. From here on a crash
    /// leaves its fate unknown, so it's never resent automatically.
    pub fn mark_attempted(&self, row: i64) -> Result<()> {
        self.tx
            .run("UPDATE outbox SET attempted = 1 WHERE row = ?1", [row])?;
        self.start_timer(row)
    }

    /// The server accepted (`ok`) or rejected one of our messages. True if
    /// one that was waiting here has now gone out.
    pub fn server_ack(&self, msg_id: &str, ok: bool) -> Result<bool> {
        let row: Option<i64> = self
            .tx
            .one(
                "SELECT o.row FROM outbox o JOIN messages m ON m.row = o.row
                 WHERE m.sender_jid = 'me' AND m.msg_id = ?1",
                [msg_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(row) = row {
            self.finish(row, if ok { Status::Sent } else { Status::Failed })?;
        }
        Ok(ok && row.is_some())
    }

    /// Take a message out of the outbox with its final status.
    pub fn finish(&self, row: i64, status: Status) -> Result<()> {
        let current: i64 =
            self.tx
                .one("SELECT status FROM messages WHERE row = ?1", [row], |r| {
                    r.get(0)
                })?;
        if Status::from_i64(current).can_advance_to(status) {
            self.tx.run(
                "UPDATE messages SET status = ?2 WHERE row = ?1",
                params![row, status as i64],
            )?;
        }
        self.tx.run("DELETE FROM outbox WHERE row = ?1", [row])?;
        Ok(())
    }

    /// Put a failed or unknown message of ours back in the outbox. It keeps
    /// its id, so if the first send did arrive, recipients see it only once.
    pub fn requeue(&self, row: i64) -> Result<bool> {
        let changed = self.tx.run(
            "UPDATE messages SET status = ?2
             WHERE row = ?1 AND sender_jid = 'me' AND kind IN ('text','image','video','sticker','document','voice','album','audio') AND status IN (?3, ?4)",
            params![
                row,
                Status::Queued as i64,
                Status::Failed as i64,
                Status::Unknown as i64
            ],
        )? == 1;
        if changed {
            self.tx.run(
                "INSERT INTO outbox (row) VALUES (?1)
                 ON CONFLICT (row) DO UPDATE SET attempted = 0",
                [row],
            )?;
        }
        Ok(changed)
    }

    /// After a restart: sends that were handed over but never confirmed
    /// may or may not have gone out. Mark them unknown instead of resending.
    pub fn recover_outbox(&self) -> Result<()> {
        let rows: Vec<i64> = self
            .tx
            .prepare_cached("SELECT row FROM outbox WHERE attempted = 1")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for row in rows {
            self.finish(row, Status::Unknown)?;
        }
        Ok(())
    }
}
