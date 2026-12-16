//! Linked message metadata only. A reference is never resolved by displayed
//! name, message text, account alias, or an embedded quote.
use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::{ConversationId, Delivery, Error, Message, MessageId, Result};

use super::Scope;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum TargetKind {
    Incoming = 1,
    Outgoing = 2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub kind: TargetKind,
    pub key: Scope,
}

pub struct Reference {
    pub identity: Scope,
    pub quote: Option<Target>,
    pub reply_capsule: Option<Vec<u8>>,
    pub forwarded: bool,
}

pub struct Reaction {
    pub peer: Scope,
    pub event: Scope,
    pub group: bool,
    pub actor: Scope,
    pub target: Target,
    pub server_ms: i64,
    pub authored_ms: i64,
    // Fixed supported glyphs 1..=7; 0 is remove, 8 unrendered/conflicting.
    pub glyph: u8,
}

pub(crate) fn valid_reference(reference: &Reference) -> bool {
    reference.identity != [0; 32]
        && reference.quote.is_none_or(|target| target.key != [0; 32])
        && reference
            .reply_capsule
            .as_ref()
            .is_none_or(|cap| (29..=156).contains(&cap.len()))
}

pub(crate) fn valid_reaction(reaction: &Reaction) -> bool {
    reaction.peer != [0; 32]
        && reaction.event != [0; 32]
        && reaction.actor != [0; 32]
        && reaction.target.key != [0; 32]
        && reaction.server_ms > 0
        && reaction.authored_ms > 0
        && reaction.authored_ms <= reaction.server_ms.saturating_add(600_000)
        && reaction.glyph <= 8
}

pub(crate) fn attest(
    tx: &Transaction<'_>,
    chat: ConversationId,
    message: MessageId,
    reference: Option<&Reference>,
    applied: bool,
) -> Result<()> {
    let wanted = reference.map(|r| {
        (
            r.identity,
            r.quote.map(|t| t.kind as i64),
            r.quote.map(|t| t.key),
            r.forwarded,
        )
    });
    if applied {
        if let Some((key, kind, quote, forwarded)) = wanted {
            tx.execute(
                "INSERT INTO whatsapp_message_references
                (message_id,conversation_id,own_key,quote_kind,quote_key,reply_capsule,forwarded)
                VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![
                    message,
                    chat,
                    key,
                    kind,
                    quote,
                    reference.and_then(|r| r.reply_capsule.as_deref()),
                    forwarded
                ],
            )?;
        }
        return Ok(());
    }
    let prior = tx
        .query_row(
            "SELECT own_key,quote_kind,quote_key,forwarded
         FROM whatsapp_message_references WHERE conversation_id=?1 AND message_id=?2",
            params![chat, message],
            |r| {
                Ok((
                    r.get::<_, Scope>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<Scope>>(2)?,
                    r.get::<_, Option<bool>>(3)?,
                ))
            },
        )
        .optional()?;
    // Before v30 there were no references. An older ledger replay stays
    // backward compatible and cannot fill a previously absent identity.
    if let Some((key, kind, quote, forwarded)) = prior
        && !wanted.is_some_and(|w| {
            (w.0, w.1, w.2) == (key, kind, quote) && forwarded.is_none_or(|known| known == w.3)
        })
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(crate) fn resolve(
    conn: &Connection,
    chat: ConversationId,
    scope: &Scope,
    target: Target,
) -> Result<Option<MessageId>> {
    let sql = match target.kind {
        TargetKind::Incoming => {
            "SELECT x.message_id
           FROM whatsapp_message_references x
           JOIN whatsapp_text_routes r ON r.conversation_id=x.conversation_id
           WHERE x.conversation_id=?1 AND r.account_scope=?2 AND x.own_key=?3 LIMIT 2"
        }
        TargetKind::Outgoing => {
            "SELECT a.message_id
           FROM whatsapp_receipt_bindings b
           JOIN whatsapp_text_attempts a ON a.attempt=b.attempt
           JOIN whatsapp_text_routes r ON r.conversation_id=a.conversation_id
           WHERE a.conversation_id=?1 AND r.account_scope=?2 AND b.account_scope=r.account_scope
             AND b.peer=r.peer AND r.kind=0 AND b.message_key=?3
             AND (a.state=1 OR (a.state=0 AND b.evidence>0)) LIMIT 2"
        }
    };
    let mut stmt = conn.prepare_cached(sql)?;
    let mut matches = stmt.query(params![chat, scope, target.key])?;
    let first = matches.next()?.map(|r| r.get(0)).transpose()?;
    Ok(if matches.next()?.is_none() {
        first
    } else {
        None
    })
}

pub(crate) fn apply(
    tx: &Transaction<'_>,
    scope: &Scope,
    reactions: Vec<Reaction>,
) -> Result<Vec<ConversationId>> {
    let mut changed = BTreeSet::new();
    for reaction in reactions {
        let chat = tx
            .query_row(
                "SELECT conversation_id FROM whatsapp_text_routes
             WHERE account_scope=?1 AND peer=?2 AND kind=?3",
                params![scope, reaction.peer, reaction.group],
                |r| r.get::<_, ConversationId>(0),
            )
            .optional()?;
        let Some(chat) = chat else {
            continue;
        };
        let Some(id) = resolve(tx, chat, scope, reaction.target)? else {
            continue;
        };
        if super::lifecycle::revoked(tx, chat, id)? {
            continue;
        }
        let seen = tx.execute(
            "INSERT INTO whatsapp_reaction_events
                (conversation_id,event,message_id,actor,server_ms,authored_ms,glyph)
             VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(conversation_id,event) DO NOTHING",
            params![
                chat,
                reaction.event,
                id,
                reaction.actor,
                reaction.server_ms,
                reaction.authored_ms,
                reaction.glyph
            ],
        )?;
        if seen == 0 {
            continue;
        }
        let modified = tx.execute(
            "INSERT INTO whatsapp_active_reactions
                 (conversation_id,message_id,actor,server_ms,authored_ms,glyph)
             VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(conversation_id,message_id,actor) DO UPDATE SET
                 server_ms=excluded.server_ms,authored_ms=excluded.authored_ms,
                 glyph=CASE
                   WHEN (excluded.authored_ms,excluded.server_ms) >
                        (authored_ms,server_ms) THEN excluded.glyph
                   WHEN excluded.glyph=0 OR glyph=0 THEN 0
                   ELSE 8 END
             WHERE (excluded.authored_ms,excluded.server_ms) > (authored_ms,server_ms)
                OR ((excluded.authored_ms,excluded.server_ms) = (authored_ms,server_ms)
                    AND glyph<>excluded.glyph AND glyph<>0
                    AND (excluded.glyph=0 OR glyph<>8))",
            params![
                chat,
                id,
                reaction.actor,
                reaction.server_ms,
                reaction.authored_ms,
                reaction.glyph
            ],
        )?;
        if modified != 0 {
            changed.insert(chat);
        }
    }
    Ok(changed.into_iter().collect())
}

#[derive(Clone, PartialEq, Eq)]
pub struct QuoteSnippet {
    pub body: String,
}

pub(super) fn preview(
    conn: &Connection,
    chat: ConversationId,
    target: MessageId,
) -> Result<Option<QuoteSnippet>> {
    let body = conn
        .query_row(
            "SELECT CASE
               WHEN h.message_id IS NOT NULL THEN 'Removed for you on WhatsApp.'
               WHEN l.kind=2 THEN 'This message was deleted on WhatsApp.'
               WHEN l.kind=1 THEN substr(l.body,1,180)
               WHEN a.content_kind=1 THEN 'JPEG image attachment'
               WHEN a.content_kind=2 THEN 'PNG image attachment'
               WHEN a.content_kind=3 THEN 'PDF attachment'
               WHEN a.content_kind=4 THEN 'Opus audio attachment'
               WHEN a.content_kind=5 THEN 'WhatsApp voice note'
               ELSE substr(m.body,1,180)
             END
         FROM messages m LEFT JOIN whatsapp_received_attachments a
            ON a.message_id=m.id AND a.conversation_id=m.conversation_id
         LEFT JOIN whatsapp_message_lifecycle l
            ON l.message_id=m.id AND l.conversation_id=m.conversation_id
         LEFT JOIN whatsapp_removed_for_me h
            ON h.message_id=m.id AND h.conversation_id=m.conversation_id
         WHERE m.conversation_id=?1 AND m.id=?2",
            params![chat, target],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    Ok(body.map(|body| QuoteSnippet { body }))
}

pub(crate) fn decorate(conn: &Connection, rows: &mut [Message]) -> Result<()> {
    use Delivery::*;
    let linked = |row: &Message| {
        matches!(
            row.delivery,
            WhatsAppReceived
                | WhatsAppGroupReceived
                | WhatsAppMediaReceived
                | WhatsAppGroupMediaReceived
                | WhatsAppSubmissionUnknown
                | WhatsAppSubmitted
                | WhatsAppNotStarted
                | WhatsAppSent
                | WhatsAppDelivered
                | WhatsAppRead
        )
    };
    if !rows.iter().any(linked) {
        return Ok(());
    }
    let mut stored = conn.prepare_cached(
        "SELECT r.account_scope, x.own_key,x.quote_kind,x.quote_key,
           coalesce(length(x.reply_capsule) BETWEEN 31 AND 156,0)
         FROM whatsapp_text_routes r LEFT JOIN whatsapp_message_references x
            ON x.conversation_id=r.conversation_id AND x.message_id=?2
         WHERE r.conversation_id=?1",
    )?;
    let mut aggregate = conn.prepare_cached(
        "SELECT glyph, min(count(*), 4294967295) FROM whatsapp_active_reactions
         WHERE conversation_id=?1 AND message_id=?2 AND glyph BETWEEN 1 AND 7 GROUP BY glyph",
    )?;
    for row in rows.iter_mut().filter(|row| linked(row)) {
        let (scope, own, quote_kind, quote_key, has_group_quote) =
            stored.query_row(params![row.conversation, row.id], |r| {
                Ok((
                    r.get::<_, Scope>(0)?,
                    r.get::<_, Option<Scope>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<Scope>>(3)?,
                    r.get::<_, bool>(4)?,
                ))
            })?;
        let target = match (quote_kind, quote_key) {
            (Some(1), Some(key)) => Some(Target {
                kind: TargetKind::Incoming,
                key,
            }),
            (Some(2), Some(key)) => Some(Target {
                kind: TargetKind::Outgoing,
                key,
            }),
            (None, None) => None,
            _ => return Err(Error::InboundLedger),
        };
        if let Some(target) = target
            && let Some(id) =
                resolve(conn, row.conversation, &scope, target)?.filter(|id| *id != row.id)
        {
            row.reply_to = Some(id);
            row.linked_quote = preview(conn, row.conversation, id)?;
        } else if let Some(id) = row.reply_to {
            row.linked_quote = preview(conn, row.conversation, id)?;
        }
        if let Some(key) = own
            && resolve(
                conn,
                row.conversation,
                &scope,
                Target {
                    kind: TargetKind::Incoming,
                    key,
                },
            )? != Some(row.id)
        {
            continue;
        }
        if row.delivery == WhatsAppGroupReceived
            && let Some(author) = &mut row.group_author
        {
            author.replyable = own.is_some() && has_group_quote;
        }
        let mut found = aggregate.query(params![row.conversation, row.id])?;
        while let Some(entry) = found.next()? {
            let glyph: usize = entry.get(0)?;
            if let Some(count) = glyph
                .checked_sub(1)
                .and_then(|i| row.linked_reactions.get_mut(i))
            {
                *count = entry.get(1)?;
            }
        }
    }
    Ok(())
}

/// Proof carried unchanged between the read-only review and the existing
/// single write that reserves an outbound attempt.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct QuoteChoice {
    chat: ConversationId,
    message: MessageId,
    identity: Scope,
    group_actor: Option<Scope>,
}

impl QuoteChoice {
    pub(super) fn is_group(self) -> bool {
        self.group_actor.is_some()
    }
}

pub struct QuoteReview {
    pub choice: QuoteChoice,
    pub message: MessageId,
    pub body: String,
    pub group_caption: Option<String>,
}

pub struct AuthorizedQuote {
    pub identity: Scope,
    pub capsule: Vec<u8>,
    pub body: String,
    // Private opaque actor binding, not an address or a display name.
    pub group_actor: Option<Scope>,
}

pub(super) fn reviewed(
    conn: &Connection,
    account: Scope,
    chat: ConversationId,
    id: MessageId,
) -> Result<(QuoteChoice, AuthorizedQuote)> {
    reviewed_in(conn, account, chat, id, false)
}

pub(super) fn reviewed_in(
    conn: &Connection,
    account: Scope,
    chat: ConversationId,
    id: MessageId,
    group: bool,
) -> Result<(QuoteChoice, AuthorizedQuote)> {
    let (identity, capsule, body, stream, peer, group_actor) = conn
        .query_row(
            "SELECT x.own_key,x.reply_capsule,m.body,e.stream_key,r.peer,g.actor
         FROM whatsapp_message_references x
         JOIN whatsapp_text_routes r ON r.conversation_id=x.conversation_id
         JOIN messages m ON m.conversation_id=x.conversation_id AND m.id=x.message_id
         JOIN inbound_events e ON e.message_id=m.id
         LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
         LEFT JOIN whatsapp_group_authors g ON g.message_id=m.id AND g.conversation_id=m.conversation_id
         WHERE x.conversation_id=?1 AND x.message_id=?2 AND r.account_scope=?3
             AND r.kind=?4 AND coalesce(p.archived,0)=0
             AND ((r.kind=0 AND g.actor IS NULL) OR (r.kind=1 AND length(g.actor)=32))
             AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
                    WHERE l.message_id=m.id AND l.conversation_id=m.conversation_id)
             AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me h
                    WHERE h.message_id=m.id AND h.conversation_id=m.conversation_id)
             AND length(x.reply_capsule) BETWEEN CASE r.kind WHEN 1 THEN 31 ELSE 29 END AND 156
             AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
             AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
             AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)",
            params![chat, id, account, group],
            |r| {
                Ok((
                    r.get::<_, Scope>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Scope>(4)?,
                    r.get::<_, Option<Scope>>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    let prefix = if group {
        "/whatsapp-group-in/v1"
    } else {
        "/whatsapp-in/v1"
    };
    if identity == [0; 32]
        || group_actor.is_some() != group
        || group_actor == Some([0; 32])
        || stream != format!("{prefix}/{}", super::lower_hex(&peer))
        || resolve(
            conn,
            chat,
            &account,
            Target {
                kind: TargetKind::Incoming,
                key: identity,
            },
        )? != Some(id)
    {
        return Err(Error::MissingReference);
    }
    crate::validate_message_text(&body)?;
    Ok((
        QuoteChoice {
            chat,
            message: id,
            identity,
            group_actor,
        },
        AuthorizedQuote {
            identity,
            capsule,
            body,
            group_actor,
        },
    ))
}

pub(crate) fn authorize_reply(
    tx: &Transaction<'_>,
    account: Scope,
    chat: ConversationId,
    choice: QuoteChoice,
) -> Result<(MessageId, AuthorizedQuote)> {
    authorize_linked_reply(tx, account, chat, choice, false)
}

pub(crate) fn authorize_linked_reply(
    tx: &Transaction<'_>,
    account: Scope,
    chat: ConversationId,
    choice: QuoteChoice,
    group: bool,
) -> Result<(MessageId, AuthorizedQuote)> {
    if chat != choice.chat || choice.is_group() != group {
        return Err(Error::MissingReference);
    }
    let (verified, quote) = reviewed_in(tx, account, chat, choice.message, group)?;
    if choice != verified {
        return Err(Error::Conflict);
    }
    Ok((choice.message, quote))
}

pub(super) fn group_caption(conn: &Connection, choice: QuoteChoice) -> Result<Option<String>> {
    let Some(actor) = choice.group_actor else {
        return Ok(None);
    };
    let label: Option<String> = conn.query_row(
        "SELECT display_name FROM whatsapp_group_authors WHERE message_id=?1
            AND conversation_id=?2 AND actor=?3",
        params![choice.message, choice.chat, actor],
        |r| r.get(0),
    )?;
    let name = label
        .as_deref()
        .filter(|name| !name.is_empty() && super::label_valid(name))
        .unwrap_or("Participant");
    let code = u32::from_be_bytes(actor[..4].try_into().expect("fixed author fingerprint"));
    Ok(Some(format!("{name} · {code:08X}")))
}

impl crate::Store {
    pub(crate) fn review_whatsapp_quote(
        &self,
        account: Scope,
        chat: ConversationId,
        id: MessageId,
        group: bool,
    ) -> Result<QuoteReview> {
        let tx = self.conn.unchecked_transaction()?;
        let (choice, quote) = reviewed_in(&tx, account, chat, id, group)?;
        let group_caption = group_caption(&tx, choice)?;
        tx.commit()?;
        Ok(QuoteReview {
            choice,
            message: id,
            body: quote.body,
            group_caption,
        })
    }
}
