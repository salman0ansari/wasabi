//! One positive fact from authenticated group text, never a mention list.
use rusqlite::{Transaction, params};

use crate::{ConversationId, Delivery, Message, MessageId, Result};

use super::{compose_drafts::Route, find::stream_key};

pub(super) fn attach(tx: &Transaction<'_>, chat: ConversationId, message: MessageId) -> Result<()> {
    tx.execute(
        "INSERT INTO whatsapp_received_group_mentions(conversation_id,message_id)
         VALUES(?1,?2)",
        params![chat, message],
    )?;
    Ok(())
}

// The exact selected route and the already-bounded latest page are checked
// in one read transaction. No mention metadata enters the generic Message,
// older/search projections, Inbox summaries, notifications, or receipts.
pub(super) fn page_ids(
    tx: &Transaction<'_>,
    route: Route,
    rows: &[Message],
) -> Result<Vec<MessageId>> {
    if !route.group || route.account == route.peer {
        return Ok(Vec::new());
    }
    let stream = stream_key(route);
    let mut find = tx.prepare_cached(
        "SELECT EXISTS(
           SELECT 1 FROM whatsapp_received_group_mentions h
           JOIN messages m ON m.id=h.message_id AND m.conversation_id=h.conversation_id
           JOIN whatsapp_text_routes r ON r.conversation_id=m.conversation_id
           JOIN inbound_events i ON i.message_id=m.id
           JOIN whatsapp_group_authors g ON g.message_id=m.id AND g.conversation_id=m.conversation_id
           JOIN whatsapp_message_references x ON x.message_id=m.id AND x.conversation_id=m.conversation_id
           LEFT JOIN conversation_preferences prefs ON prefs.conversation_id=m.conversation_id
           WHERE h.message_id=?1 AND h.conversation_id=?2
             AND r.account_scope=?3 AND r.peer=?4 AND r.kind=1
             AND length(r.route) BETWEEN 29 AND 96 AND coalesce(prefs.archived,0)=0
             AND i.stream_key=?5 AND length(i.event_key)=64 AND i.event_key NOT GLOB '*[^0-9a-f]*'
             AND i.event_key GLOB '*[1-9a-f]*' AND i.sequence>0
             AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence
             AND m.created_ms>0 AND m.reply_message_id IS NULL
             AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
             AND length(g.actor)=32 AND g.actor<>zeroblob(32)
             AND length(x.own_key)=32 AND x.own_key<>zeroblob(32)
             AND x.forwarded=0 AND x.quote_kind IS NULL AND x.quote_key IS NULL
             AND NOT EXISTS(SELECT 1 FROM whatsapp_message_references y
                 WHERE y.conversation_id=m.conversation_id AND y.own_key=x.own_key AND y.message_id<>m.id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle s WHERE s.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me f WHERE f.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls p WHERE p.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations l WHERE l.message_id=m.id)
        )",
    )?;
    let mut ids = Vec::new();
    for row in rows.iter().filter(|row| {
        row.conversation == route.conversation
            && row.delivery == Delivery::WhatsAppGroupReceived
            && !row.edited_on_whatsapp
            && !row.revoked_on_whatsapp
    }) {
        if find.query_row(
            params![
                row.id,
                route.conversation,
                route.account,
                route.peer,
                stream
            ],
            |r| r.get::<_, bool>(0),
        )? {
            ids.push(row.id);
        }
    }
    Ok(ids)
}
