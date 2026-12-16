//! Private preview sidecar. A real same-route original, not the presence of
//! a link in the body or a UI hint, authorizes reveal.
use rusqlite::{OptionalExtension, Transaction, params};

use crate::{ConversationId, Delivery, Error, Message, MessageId, Result, Store};

use super::{
    Scope,
    compose_drafts::Route,
    link_preview_text::{SUMMARY_LIMIT, TITLE_LIMIT, body_has_host, host_valid, phrase_valid},
    lower_hex,
};

pub struct Preview {
    pub host: String,
    pub title: String,
    pub summary: Option<String>,
}

pub struct TimelinePage {
    pub rows: Vec<Message>,
    pub preview_ids: Vec<MessageId>,
}

impl Preview {
    pub(super) fn belongs_to(&self, body: &str) -> bool {
        host_valid(&self.host)
            && phrase_valid(&self.title, TITLE_LIMIT)
            && self
                .summary
                .as_deref()
                .is_none_or(|text| phrase_valid(text, SUMMARY_LIMIT))
            && body_has_host(body, &self.host)
    }

    pub(super) fn charge(&self) -> usize {
        6 + self.host.len() + self.title.len() + self.summary.as_ref().map_or(0, String::len)
    }
}

pub(super) fn attach(
    tx: &Transaction<'_>,
    chat: ConversationId,
    message: MessageId,
    original_key: Scope,
    author: Option<Scope>,
    preview: &Preview,
) -> Result<()> {
    // Only the first exact committed intake calls this. A redelivery may
    // confirm the original body but cannot install or replace a preview.
    tx.execute(
        "INSERT INTO whatsapp_received_link_previews
         (conversation_id,message_id,original_key,group_author,host,title,summary)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            chat,
            message,
            original_key,
            author,
            preview.host,
            preview.title,
            preview.summary
        ],
    )?;
    Ok(())
}

impl Store {
    /// Only a normal linked timeline page requests presence hints. Inbox,
    /// FTS, other message contexts, notifications and old readers are unchanged.
    pub(crate) fn whatsapp_page_with_previews(
        &self,
        route: Route,
        limit: usize,
    ) -> Result<TimelinePage> {
        route.validate()?;
        let tx = self.conn.unchecked_transaction()?;
        let current: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM whatsapp_text_routes r WHERE r.conversation_id=?1 AND
               r.account_scope=?2 AND r.peer=?3 AND r.kind=?4 AND length(r.route) BETWEEN 29 AND 96)",
            params![route.conversation, route.account, route.peer, route.group],
            |row| row.get(0),
        )?;
        if !current {
            return Err(Error::MissingReference);
        }
        let rows = self.page(route.conversation, None, limit)?;
        let mut preview_ids = Vec::new();
        let delivery = if route.group {
            Delivery::WhatsAppGroupReceived
        } else {
            Delivery::WhatsAppReceived
        };
        let mut present = tx.prepare_cached(
            "SELECT EXISTS(
                 SELECT 1 FROM whatsapp_received_link_previews p
                 JOIN whatsapp_message_references x
                   ON x.conversation_id=p.conversation_id AND x.message_id=p.message_id
                 LEFT JOIN conversation_preferences prefs ON prefs.conversation_id=p.conversation_id
                 WHERE p.conversation_id=?1 AND p.message_id=?2 AND p.original_key=x.own_key AND x.forwarded=0
                   AND coalesce(prefs.archived,0)=0
                   AND NOT EXISTS(SELECT 1 FROM whatsapp_message_references y
                        WHERE y.conversation_id=p.conversation_id AND y.own_key=x.own_key AND y.message_id<>p.message_id))",
        )?;
        for row in rows.iter().filter(|row| {
            row.delivery == delivery
                && !row.revoked_on_whatsapp
                && !row.edited_on_whatsapp
                && row.body.contains("https://")
        }) {
            let exists: bool =
                present.query_row(params![route.conversation, row.id], |r| r.get(0))?;
            if exists {
                preview_ids.push(row.id);
            }
        }
        drop(present);
        tx.commit()?;
        Ok(TimelinePage { rows, preview_ids })
    }

    pub(crate) fn whatsapp_link_preview(
        &self,
        route: Route,
        message: MessageId,
    ) -> Result<Preview> {
        route.validate()?;
        if message <= 0 {
            return Err(Error::MissingReference);
        }
        let prefix = if route.group {
            "/whatsapp-group-in/v1"
        } else {
            "/whatsapp-in/v1"
        };
        let stream = format!("{prefix}/{}", lower_hex(&route.peer));
        let (preview, body) = self.conn.query_row(
            "SELECT p.host,p.title,p.summary,m.body
               FROM whatsapp_received_link_previews p
               JOIN messages m ON m.conversation_id=p.conversation_id AND m.id=p.message_id
               JOIN whatsapp_text_routes r ON r.conversation_id=m.conversation_id
               JOIN inbound_events i ON i.message_id=m.id
               JOIN whatsapp_message_references x ON x.conversation_id=m.conversation_id AND x.message_id=m.id
               LEFT JOIN conversation_preferences prefs ON prefs.conversation_id=m.conversation_id
               LEFT JOIN whatsapp_group_authors g ON g.conversation_id=m.conversation_id AND g.message_id=m.id
               WHERE p.conversation_id=?1 AND p.message_id=?2 AND r.account_scope=?3
                 AND r.peer=?4 AND r.kind=?5 AND length(r.route) BETWEEN 29 AND 96
                 AND i.stream_key=?6 AND i.sequence>0
                 AND length(i.event_key)=64 AND i.event_key NOT GLOB '*[^0-9a-f]*'
                 AND i.event_key GLOB '*[1-9a-f]*'
                 AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence
                 AND m.created_ms>0 AND m.reply_message_id IS NULL
                 AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
                 AND length(p.original_key)=32 AND p.original_key<>zeroblob(32) AND p.original_key=x.own_key
                 AND x.forwarded=0 AND x.quote_kind IS NULL AND x.quote_key IS NULL
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_message_references y
                      WHERE y.conversation_id=m.conversation_id AND y.own_key=x.own_key AND y.message_id<>m.id)
                 AND coalesce(prefs.archived,0)=0
                 AND ((?5=0 AND g.message_id IS NULL AND p.group_author IS NULL)
                      OR (?5=1 AND length(p.group_author)=32 AND p.group_author<>zeroblob(32) AND p.group_author=g.actor))
                 AND length(CAST(p.host AS BLOB)) BETWEEN 3 AND 253
                 AND length(CAST(p.title AS BLOB)) BETWEEN 1 AND 160
                 AND (p.summary IS NULL OR length(CAST(p.summary AS BLOB)) BETWEEN 1 AND 320)
                 AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle s WHERE s.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me f WHERE f.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls t WHERE t.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations l WHERE l.message_id=m.id)",
            params![route.conversation,message,route.account,route.peer,route.group,stream],
            |row| Ok((Preview { host: row.get(0)?, title: row.get(1)?, summary: row.get(2)? }, row.get::<_,String>(3)?)),
        ).optional()?.ok_or(Error::MissingReference)?;
        if !preview.belongs_to(&body) {
            return Err(Error::InboundLedger);
        }
        Ok(preview)
    }
}
