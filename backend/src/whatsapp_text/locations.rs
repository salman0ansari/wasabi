//! One stationary pin. Never text indexed; read through the exact saved route.
use rusqlite::{OptionalExtension, Transaction, params};

use crate::{ConversationId, Error, MessageId, Result, Store};

use super::{compose_drafts::Route, lower_hex};

pub(super) const MARKER: &str = "[WhatsApp message]";

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Coordinates {
    pub latitude_e5: i32,
    pub longitude_e5: i32,
}

impl Coordinates {
    pub(super) fn valid(self) -> bool {
        (-9_000_000..=9_000_000).contains(&self.latitude_e5)
            && (-18_000_000..=18_000_000).contains(&self.longitude_e5)
    }
}

pub(super) fn attest(
    tx: &Transaction<'_>,
    chat: ConversationId,
    message: MessageId,
    coordinates: Option<Coordinates>,
    applied: bool,
) -> Result<()> {
    if applied {
        if let Some(value) = coordinates {
            tx.execute(
                "INSERT INTO whatsapp_received_locations
                    (message_id,conversation_id,latitude_e5,longitude_e5) VALUES(?1,?2,?3,?4)",
                params![message, chat, value.latitude_e5, value.longitude_e5],
            )?;
        }
        return Ok(());
    }
    let prior = tx
        .query_row(
            "SELECT latitude_e5,longitude_e5 FROM whatsapp_received_locations
             WHERE message_id=?1 AND conversation_id=?2",
            params![message, chat],
            |row| {
                Ok(Coordinates {
                    latitude_e5: row.get(0)?,
                    longitude_e5: row.get(1)?,
                })
            },
        )
        .optional()?;
    if prior != coordinates {
        return Err(Error::Conflict);
    }
    Ok(())
}

impl Store {
    pub(crate) fn whatsapp_location(
        &self,
        route: Route,
        message: MessageId,
    ) -> Result<Coordinates> {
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
        let found = self.conn.query_row(
            "SELECT l.latitude_e5,l.longitude_e5
               FROM whatsapp_received_locations l
               JOIN messages m ON m.conversation_id=l.conversation_id AND m.id=l.message_id
               JOIN whatsapp_text_routes r ON r.conversation_id=m.conversation_id
               JOIN inbound_events i ON i.message_id=m.id
               JOIN whatsapp_message_references x ON x.conversation_id=m.conversation_id AND x.message_id=m.id
               LEFT JOIN conversation_preferences p ON p.conversation_id=m.conversation_id
               LEFT JOIN whatsapp_group_authors g ON g.conversation_id=m.conversation_id AND g.message_id=m.id
               WHERE l.conversation_id=?1 AND l.message_id=?2 AND r.account_scope=?3
                 AND r.peer=?4 AND r.kind=?5 AND i.stream_key=?6 AND i.sequence>0
                 AND length(i.event_key)=64 AND i.event_key NOT GLOB '*[^0-9a-f]*'
                 AND i.event_key GLOB '*[1-9a-f]*'
                 AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/location'
                 AND m.body=?7 AND m.reply_message_id IS NULL AND m.created_ms>0
                 AND length(x.own_key)=32 AND x.own_key<>zeroblob(32)
                 AND x.forwarded=0 AND x.quote_kind IS NULL AND x.quote_key IS NULL AND x.reply_capsule IS NULL
                 AND COALESCE(p.archived,0)=0
                 AND ((?5=0 AND g.message_id IS NULL)
                      OR (?5=1 AND length(g.actor)=32 AND g.actor<>zeroblob(32)))
                 AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle s
                       WHERE s.conversation_id=m.conversation_id AND s.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a
                       WHERE a.conversation_id=m.conversation_id AND a.message_id=m.id)
                 AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls p
                       WHERE p.conversation_id=m.conversation_id AND p.message_id=m.id)",
            params![route.conversation,message,route.account,route.peer,route.group,stream,MARKER],
            |row| Ok(Coordinates { latitude_e5: row.get(0)?, longitude_e5: row.get(1)? }),
        ).optional()?.ok_or(Error::MissingReference)?;
        if !found.valid() {
            return Err(Error::InboundLedger);
        }
        Ok(found)
    }
}
