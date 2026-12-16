//! Account-wide view of the existing bounded observed-star ledger. This
//! path never calls the provider or installs a regular chat/reading view.
use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    ConversationId, Delivery, Error, MessageId, Result, Store,
    whatsapp_text::{
        Scope, label_valid, lifecycle,
        relations::{self, Target},
    },
};

use super::{MAX_ACCOUNT_MARKS, PAGE, RADIUS, SCAN, incomplete, resolve_star, target};

#[derive(Clone, Copy, PartialEq, Eq)]
struct ScopeStamp {
    profile: [u8; 16],
    account: Scope,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    stamp: ScopeStamp,
    version_ms: i64,
    peer: Scope,
    target: Target,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    cursor: Cursor,
    chat: ConversationId,
    message: MessageId,
}

pub struct ChatCaption {
    pub chat: ConversationId,
    peer: Scope,
    pub title: String,
    pub group: bool,
    pub archived: bool,
}

pub struct Entry {
    pub choice: Choice,
    pub chat: ChatCaption,
    pub message: MessageId,
    pub preview: String,
}

pub struct Page {
    pub rows: Vec<Entry>,
    pub next: Option<Cursor>,
    pub incomplete: bool,
}

pub struct ReadLine {
    pub message: MessageId,
    pub text: String,
}

pub struct View {
    pub chat: ChatCaption,
    pub anchor: MessageId,
    pub lines: Vec<ReadLine>,
}

fn caption(conn: &Connection, account: Scope, peer: Scope) -> Result<Option<ChatCaption>> {
    if peer == [0; 32] {
        return Err(Error::MissingReference);
    }
    let raw = conn
        .query_row(
            "SELECT r.conversation_id,r.kind,coalesce(p.archived,0),
                CASE WHEN length(CAST(c.label AS BLOB))<=180 THEN c.label ELSE '' END
         FROM whatsapp_text_routes r JOIN conversations c ON c.id=r.conversation_id
         LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
         WHERE r.account_scope=?1 AND r.peer=?2 AND r.conversation_id>0 AND r.kind IN (0,1)
           AND length(r.route) BETWEEN 29 AND 96",
            params![account, peer],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    Ok(raw.map(|(chat, group, archived, label)| {
        let label = label[..label.floor_char_boundary(120)].trim();
        let title = if label.is_empty() || !label_valid(label) {
            format!(
                "Saved WhatsApp {} #{chat}",
                if group { "group" } else { "chat" }
            )
        } else {
            label.to_owned()
        };
        ChatCaption {
            chat,
            peer,
            title,
            group,
            archived,
        }
    }))
}

fn read_incomplete(conn: &Connection, account: Scope) -> Result<bool> {
    if incomplete(conn, account)? {
        return Ok(true);
    }
    // Before using the existing account+peer indexes for an account-wide
    // sort, verify the persisted cap with a bounded account-prefix read.
    // A malformed oversized ledger fails closed instead of yielding a
    // partial list or an unbounded sort. No new schema/index is needed.
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM whatsapp_star_observations WHERE account_scope=?1 LIMIT 1 OFFSET ?2)",
        params![account, MAX_ACCOUNT_MARKS as i64],
        |row| row.get(0),
    )?)
}

fn exact_saved_target(
    conn: &Connection,
    account: Scope,
    chat: &ChatCaption,
    target: Target,
) -> Result<Option<MessageId>> {
    let Some(message) = resolve_star(conn, account, chat.chat, chat.peer, chat.group, target)?
    else {
        return Ok(None);
    };
    if lifecycle::revoked(conn, chat.chat, message)? {
        return Ok(None);
    }
    // A reference must still belong to the corresponding linked message
    // shape, not a detached or local-only row in the same conversation.
    let stream = if chat.group {
        "/whatsapp-group-in/v1/*"
    } else {
        "/whatsapp-in/v1/*"
    };
    let linked: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages m WHERE m.conversation_id=?1 AND m.id=?2
           AND NOT EXISTS (SELECT 1 FROM outbox o WHERE o.message_id=m.id)
           AND ((?3=1 AND EXISTS(SELECT 1 FROM inbound_events i
               WHERE i.message_id=m.id AND i.stream_key GLOB ?4))
             OR (?3=2 AND m.request_key GLOB '/whatsapp-out/v1/*/[01345]'
                 AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id))))",
        params![chat.chat, message, target.kind as i64, stream],
        |row| row.get(0),
    )?;
    Ok(linked.then_some(message))
}

fn linked_delivery(delivery: Delivery) -> bool {
    matches!(
        delivery,
        Delivery::WhatsAppReceived
            | Delivery::WhatsAppGroupReceived
            | Delivery::WhatsAppMediaReceived
            | Delivery::WhatsAppGroupMediaReceived
            | Delivery::WhatsAppPollReceived
            | Delivery::WhatsAppGroupPollReceived
            | Delivery::WhatsAppLocationReceived
            | Delivery::WhatsAppGroupLocationReceived
            | Delivery::WhatsAppSubmitted
            | Delivery::WhatsAppSubmissionUnknown
            | Delivery::WhatsAppSent
            | Delivery::WhatsAppDelivered
            | Delivery::WhatsAppRead
    )
}

impl Store {
    pub(crate) fn whatsapp_account_stars(
        &self,
        account: Scope,
        before: Option<Cursor>,
    ) -> Result<Page> {
        let stamp = ScopeStamp {
            profile: self.profile,
            account,
        };
        if account == [0; 32] || before.is_some_and(|cursor| cursor.stamp != stamp) {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        if read_incomplete(&tx, account)? {
            return Ok(Page {
                rows: Vec::new(),
                next: None,
                incomplete: true,
            });
        }
        let (rows, next) = {
            let mut statement = tx.prepare_cached(
                "SELECT version_ms,peer,target_kind,target FROM whatsapp_star_observations
                 WHERE account_scope=?1 AND starred=1
                   AND (?2 IS NULL OR (version_ms,peer,target_kind,target)<(?2,?3,?4,?5))
                 ORDER BY version_ms DESC,peer DESC,target_kind DESC,target DESC LIMIT ?6",
            )?;
            let mut marks = statement.query(params![
                account,
                before.map(|cursor| cursor.version_ms),
                before.map(|cursor| cursor.peer),
                before.map(|cursor| cursor.target.kind as i64),
                before.map(|cursor| cursor.target.key),
                (SCAN + 1) as i64,
            ])?;
            let mut entries = Vec::new();
            let mut scanned = 0;
            let mut after = None;
            let mut next = None;
            while let Some(mark) = marks.next()? {
                if scanned == SCAN || entries.len() == PAGE {
                    next = after;
                    break;
                }
                scanned += 1;
                let cursor = Cursor {
                    stamp,
                    version_ms: mark.get(0)?,
                    peer: mark.get(1)?,
                    target: target(mark.get(2)?, mark.get(3)?)?,
                };
                after = Some(cursor);
                let Some(chat) = caption(&tx, account, cursor.peer)? else {
                    continue;
                };
                let Some(message) = exact_saved_target(&tx, account, &chat, cursor.target)? else {
                    continue;
                };
                if let Some(preview) = relations::preview(&tx, chat.chat, message)? {
                    entries.push(Entry {
                        choice: Choice {
                            cursor,
                            chat: chat.chat,
                            message,
                        },
                        chat,
                        message,
                        preview: preview.body,
                    });
                }
            }
            (entries, next)
        };
        tx.commit()?;
        Ok(Page {
            rows,
            next,
            incomplete: false,
        })
    }

    pub(crate) fn view_whatsapp_account_star(
        &self,
        account: Scope,
        choice: Choice,
    ) -> Result<View> {
        let cursor = choice.cursor;
        if account == [0; 32]
            || cursor.stamp.profile != self.profile
            || cursor.stamp.account != account
        {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        if read_incomplete(&tx, account)? {
            return Err(Error::MissingReference);
        }
        let chat = caption(&tx, account, cursor.peer)?
            .filter(|caption| caption.chat == choice.chat)
            .ok_or(Error::MissingReference)?;
        let version = tx
            .query_row(
                "SELECT version_ms FROM whatsapp_star_observations
             WHERE account_scope=?1 AND peer=?2 AND target_kind=?3 AND target=?4 AND starred=1",
                params![
                    account,
                    cursor.peer,
                    cursor.target.kind as i64,
                    cursor.target.key
                ],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        if version != Some(cursor.version_ms)
            || exact_saved_target(&tx, account, &chat, cursor.target)? != Some(choice.message)
        {
            return Err(Error::MissingReference);
        }

        // Same read snapshot as the mark, identity and revocation checks.
        // Even the neighboring lines are projected to inert, bounded text.
        let context = self.context_around(choice.chat, choice.message, RADIUS)?;
        let mut lines = Vec::with_capacity(context.rows.len());
        for row in context.rows {
            if row.conversation != choice.chat
                || !linked_delivery(row.delivery)
                || row.revoked_on_whatsapp
                || lifecycle::revoked(&tx, choice.chat, row.id)?
            {
                continue;
            }
            let text = match row.delivery {
                Delivery::WhatsAppLocationReceived | Delivery::WhatsAppGroupLocationReceived => {
                    "Shared location".to_owned()
                }
                Delivery::WhatsAppPollReceived | Delivery::WhatsAppGroupPollReceived => {
                    "WhatsApp poll".to_owned()
                }
                _ if !row.body.is_empty() => row.body.chars().take(600).collect(),
                _ => row
                    .received_media
                    .map_or("Saved WhatsApp message", |media| {
                        media.declared.kind.label()
                    })
                    .to_owned(),
            };
            lines.push(ReadLine {
                message: row.id,
                text,
            });
        }
        if !lines.iter().any(|line| line.message == context.anchor) {
            return Err(Error::MissingReference);
        }
        tx.commit()?;
        Ok(View {
            chat,
            anchor: context.anchor,
            lines,
        })
    }
}
