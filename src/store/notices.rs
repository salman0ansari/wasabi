//! What a notification says.
use super::*;

impl Store {
    /// What to show for a new message, or None if its chat is muted.
    pub fn notice(
        &self,
        chat: &str,
        sender: &str,
        kind: Kind,
        body: Option<&str>,
    ) -> Result<Option<Notice>> {
        if self.is_muted(chat)? {
            return Ok(None);
        }
        let sender_name = chat
            .ends_with("@g.us")
            .then(|| self.chat_name(sender))
            .transpose()?;
        Ok(Some(Notice {
            about: About::Message,
            chat_jid: chat.to_owned(),
            chat_name: self.chat_name(chat)?,
            sender_name,
            text: self.with_names(&preview(kind, body)),
        }))
    }

    pub(super) fn is_muted(&self, chat: &str) -> Result<bool> {
        let muted_until: i64 = self
            .conn
            .one(
                "SELECT muted_until FROM chats WHERE jid = ?1",
                [chat],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(muted_until == -1 || muted_until > chrono::Utc::now().timestamp_millis())
    }

    /// What to show for `reactor`'s reaction, if it is on a message of ours
    /// in a chat that isn't muted, and still there.
    pub fn reaction_notice(
        &self,
        chat: &str,
        msg_id: &str,
        reactor: &str,
        emoji: &str,
    ) -> Result<Option<Notice>> {
        let ours: Option<(String, Option<String>)> = self
            .conn
            .one(
                "SELECT m.kind, m.body FROM messages m
                 JOIN reactions r ON r.chat_jid = m.chat_jid AND r.msg_id = m.msg_id
                 WHERE m.chat_jid = ?1 AND m.msg_id = ?2 AND m.from_me AND m.kind != 'deleted'
                     AND r.reactor = ?3 AND r.emoji = ?4",
                params![chat, msg_id, reactor, emoji],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((kind, body)) = ours else {
            return Ok(None);
        };
        if self.is_muted(chat)? {
            return Ok(None);
        }
        Ok(Some(Notice {
            about: About::Reaction(emoji.to_owned()),
            chat_jid: chat.to_owned(),
            chat_name: self.chat_name(chat)?,
            sender_name: Some(self.chat_name(reactor)?),
            text: self.with_names(&preview(Kind::parse(&kind), body.as_deref())),
        }))
    }

    /// What to show for a contact's new Status post, unless it's gone
    /// already or they are muted.
    pub fn status_notice(&self, sender: &str, msg_id: &str) -> Result<Option<Notice>> {
        let post: Option<(String, Option<String>)> = self
            .conn
            .one(
                "SELECT kind, body FROM messages
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3
                     AND NOT from_me AND kind NOT IN ('deleted', 'unsupported')",
                params![STATUS, sender, msg_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((kind, body)) = post else {
            return Ok(None);
        };
        if self.is_muted(sender)? || self.meta(&status_muted_key(sender))?.as_deref() == Some("1") {
            return Ok(None);
        }
        Ok(Some(Notice {
            about: About::Status,
            chat_jid: STATUS.to_owned(),
            chat_name: self.chat_name(sender)?,
            sender_name: None,
            text: self.with_names(&preview(Kind::parse(&kind), body.as_deref())),
        }))
    }
}
