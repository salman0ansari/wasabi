//! Same-author, exact linked message changes from the authenticated worker.
//! Original message/receipt rows remain immutable; the projection and FTS
//! reflect only the monotonic effective content in this transaction.
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{Attempt, Scope, lower_hex, message_marker};
mod removed_me;
use crate::{ConversationId, Delivery, Error, Message, MessageId, Result};

const EDIT_WINDOW: i64 = 1_200_000;
// Pinned Web receive window: 2d + 12h + 12h receiver margin.
const REVOKE_WINDOW: i64 = 259_200_000;
const MAX_PENDING_REVOKES: usize = 1024;
pub const REVOKED_MESSAGE: &str = "This message was deleted on WhatsApp.";
pub const REMOVED_FOR_ME_MESSAGE: &str = "Removed for you on WhatsApp.";

impl Store {
    /// A transient card is never stored. Check only its already known direct
    /// route and the existing exact lifecycle fences before a private reveal.
    pub(crate) fn can_view_recent_contact_card(
        &self,
        route: super::compose_drafts::Route,
        key: Scope,
    ) -> Result<()> {
        route.validate()?;
        if route.group || key == [0; 32] {
            return Err(Error::MissingReference);
        }
        let allowed: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM whatsapp_text_routes r
             LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
             WHERE r.conversation_id=?1 AND r.account_scope=?2 AND r.peer=?3 AND r.kind=0
              AND coalesce(p.archived,0)=0
              AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle t
                  WHERE t.conversation_id=r.conversation_id AND t.target=?4 AND t.kind=2)
              AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me h
                  WHERE h.conversation_id=r.conversation_id AND h.target=?4)
              AND NOT EXISTS(SELECT 1 FROM whatsapp_lifecycle_events e
                  WHERE e.account_scope=r.account_scope AND e.peer=r.peer AND e.target=?4
                    AND e.group_chat=0 AND e.kind=2 AND e.pending=1))",
            params![route.conversation, route.account, route.peer, key],
            |row| row.get(0),
        )?;
        if allowed {
            Ok(())
        } else {
            Err(Error::MissingReference)
        }
    }
}

pub enum Action {
    Edit(String),
    Revoke,
    RemovedForMe,
}

pub struct Event {
    pub peer: Scope,
    pub key: Scope,
    pub target: Scope,
    pub group: bool,
    pub own: bool,
    pub device_revoke: bool,
    pub group_echo_target: Option<(Scope, bool)>,
    pub server_ms: i64,
    pub authored_ms: i64,
    pub action: Action,
}

impl Event {
    fn kind(&self) -> i64 {
        match self.action {
            Action::Edit(_) => 1,
            Action::Revoke => 2,
            Action::RemovedForMe => 3,
        }
    }

    pub(crate) fn charge(&self) -> usize {
        120 + 32 * usize::from(self.group_echo_target.is_some())
            + match &self.action {
                Action::Edit(body) => body.len(),
                Action::Revoke | Action::RemovedForMe => 0,
            }
    }

    pub(crate) fn valid(&self) -> bool {
        self.peer != [0; 32]
            && self.key != [0; 32]
            && self.target != [0; 32]
            && (!self.own || !self.group || matches!(&self.action, Action::Revoke))
            && (!self.device_revoke
                || (self.own && !self.group && matches!(&self.action, Action::Revoke)))
            && self.group_echo_target.is_none_or(|(key, _)| {
                self.own
                    && self.group
                    && key != self.target
                    && key != [0; 32]
                    && matches!(&self.action, Action::Revoke)
            })
            && self.server_ms > 0
            && self.authored_ms > 0
            && self.authored_ms <= self.server_ms.saturating_add(600_000)
            && match &self.action {
                Action::Edit(text) => crate::validate_message_text(text).is_ok(),
                Action::Revoke => true,
                Action::RemovedForMe => !self.group && self.server_ms == self.authored_ms,
            }
    }
}

/// The authoritative effective visible body, or a terminal local tombstone.
/// Doesn't expose an old body, the source's identity, or delivery state.
pub enum Change {
    Edited(String),
    Revoked,
    RemovedForMe,
}

pub struct Delta {
    pub chat: ConversationId,
    pub message: MessageId,
    pub change: Change,
}

struct Parent {
    chat: ConversationId,
    message: MessageId,
    key: Scope,
    created_ms: i64,
    body: String,
    forwarded: Option<bool>,
    // Some(true) is indexed non-text with caption; Some(false) is an
    // unindexed non-text row. Neither permits a text replacement.
    media: Option<bool>,
}

enum Found {
    Missing,
    Ambiguous,
    Exact(Parent),
}

fn parent(
    tx: &Transaction<'_>,
    scope: &Scope,
    peer: &Scope,
    group: bool,
    target: &Scope,
) -> Result<Found> {
    let mut stmt = tx.prepare_cached(
        "SELECT m.conversation_id,m.id,m.created_ms,m.body,x.forwarded,
             CASE WHEN p.message_id IS NOT NULL
                  OR m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/location'
                  THEN 0 ELSE a.has_caption END,i.stream_key
         FROM whatsapp_text_routes r
         JOIN whatsapp_message_references x ON x.conversation_id=r.conversation_id
         JOIN messages m ON m.id=x.message_id AND m.conversation_id=x.conversation_id
         JOIN inbound_events i ON i.message_id=m.id
         LEFT JOIN whatsapp_received_attachments a ON a.conversation_id=m.conversation_id AND a.message_id=m.id
         LEFT JOIN whatsapp_received_polls p ON p.conversation_id=m.conversation_id AND p.message_id=m.id
         WHERE r.account_scope=?1 AND r.peer=?2 AND r.kind=?3 AND x.own_key=?4
           AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
         LIMIT 2",
    )?;
    let mut rows = stmt.query(params![scope, peer, group, target])?;
    let found = rows
        .next()?
        .map(|r| -> Result<_> {
            let prefix = if group {
                "/whatsapp-group-in/v1"
            } else {
                "/whatsapp-in/v1"
            };
            if r.get::<_, String>(6)? != format!("{prefix}/{}", lower_hex(peer)) {
                return Err(Error::InboundLedger);
            }
            Ok(Parent {
                chat: r.get(0)?,
                message: r.get(1)?,
                key: *target,
                created_ms: r.get(2)?,
                body: r.get(3)?,
                forwarded: r.get(4)?,
                media: r.get(5)?,
            })
        })
        .transpose()?;
    Ok(match found {
        Some(value) if rows.next()?.is_none() => Found::Exact(value),
        Some(_) => Found::Ambiguous,
        None => Found::Missing,
    })
}

fn own_parent(
    tx: &Transaction<'_>,
    scope: &Scope,
    peer: &Scope,
    group: bool,
    key: &Scope,
) -> Result<Found> {
    if scope == peer
        && !group
        && let Some(echo) = super::self_chat::lookup(tx, scope, key)?
    {
        return Ok(Found::Exact(Parent {
            chat: echo.chat,
            message: echo.message,
            key: *key,
            created_ms: echo.created_ms,
            body: echo.body,
            forwarded: Some(false),
            media: None,
        }));
    }
    if !group
        && scope != peer
        && let Some(identity) = super::device_echo::lookup(tx, scope, &(*peer, *key))?
    {
        let original = super::device_echo::original(tx, scope, identity)?;
        return Ok(Found::Exact(Parent {
            chat: identity.conversation,
            message: identity.message,
            key: original.key,
            created_ms: original.created_ms,
            body: original.body,
            forwarded: Some(false),
            media: None,
        }));
    }
    let found = tx.query_row(
        "SELECT m.conversation_id,m.id,m.created_ms,m.body,s.attempt,m.request_key,s.state,b.evidence
         FROM whatsapp_receipt_bindings b
         JOIN whatsapp_text_attempts s ON s.attempt=b.attempt
         JOIN whatsapp_text_routes r ON r.conversation_id=s.conversation_id
              AND r.account_scope=b.account_scope AND r.peer=b.peer AND r.kind=?4
         JOIN messages m ON m.id=s.message_id AND m.conversation_id=s.conversation_id
         WHERE b.account_scope=?1 AND b.peer=?2 AND b.message_key=?3 AND s.state IN (0,1)
            AND (r.kind=0 OR (r.kind=1 AND b.evidence<=1
                 AND EXISTS(SELECT 1 FROM whatsapp_own_targets t WHERE t.attempt=b.attempt)))
            AND NOT EXISTS (SELECT 1 FROM outbox o WHERE o.message_id=m.id)
            AND NOT EXISTS (SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)",
          params![scope,peer,key,group], |r| {
              Ok((
                 Parent{chat:r.get(0)?,message:r.get(1)?,created_ms:r.get(2)?,body:r.get(3)?,
                     key:*key,forwarded:Some(false),media:None},
                 r.get::<_,Attempt>(4)?,r.get::<_,String>(5)?,r.get::<_,i64>(6)?,r.get::<_,i64>(7)?,
              ))
          }).optional()?;
    let Some((row, attempt, marker, state, evidence)) = found else {
        return Ok(Found::Missing);
    };
    let shown = if evidence > 0 { evidence + 2 } else { state };
    if marker != message_marker(&attempt, shown) {
        return Err(Error::InboundLedger);
    }
    Ok(Found::Exact(row))
}

#[derive(Clone, Copy)]
struct Time {
    server: i64,
    authored: i64,
}

fn window(created: i64, time: Time, revoke: bool) -> bool {
    // The sender-provided edit timestamp orders revisions, but cannot
    // expand the eligibility window. Use the authenticated stanza clock.
    let elapsed = time.server.saturating_sub(created);
    created > 0
        && elapsed >= 0
        && if revoke {
            elapsed <= REVOKE_WINDOW
        } else {
            elapsed < EDIT_WINDOW
        }
}

fn change(
    tx: &Transaction<'_>,
    parent: &Parent,
    time: Time,
    action: Action,
) -> Result<Option<Delta>> {
    if removed_me::contains(tx, parent.chat, parent.message)? {
        // Later edits cannot index or republish a body removed for us.
        return Ok(None);
    }
    let previous = tx
        .query_row(
            "SELECT kind, body, server_ms, authored_ms, target FROM whatsapp_message_lifecycle
         WHERE message_id=?1 AND conversation_id=?2",
            params![parent.message, parent.chat],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Scope>(4)?,
                ))
            },
        )
        .optional()?;
    if previous.as_ref().is_some_and(|(kind, body, _, _, target)| {
        target != &parent.key || !matches!((*kind, body), (1, Some(_)) | (2, None))
    }) {
        return Err(Error::InboundLedger);
    }
    let revoke = matches!(action, Action::Revoke);
    if previous
        .as_ref()
        .is_some_and(|(kind, _, server, authored, _)| {
            *kind == 2 || (!revoke && (time.authored, time.server) <= (*authored, *server))
        })
    {
        return Ok(None);
    }
    if !revoke && (parent.media.is_some() || parent.forwarded != Some(false)) {
        return Ok(None);
    }
    let kind = if revoke { 2 } else { 1 };
    let body = match action {
        Action::Edit(body) => Some(body),
        Action::Revoke => None,
        Action::RemovedForMe => return Err(Error::InboundLedger),
    };
    if parent.media != Some(false) {
        let old = previous
            .as_ref()
            .and_then(|p| p.1.as_deref())
            .unwrap_or(&parent.body);
        // Contentless FTS requires removal using the exact previous indexed
        // text and scope. Neither the tombstone nor the original remains
        // searchable. This lives in the same IMMEDIATE transaction.
        tx.execute(
            "INSERT INTO message_fts(message_fts,rowid,body,chat_scope) VALUES('delete',?1,?2,?3)",
            params![parent.message, old, format!("c{}", parent.chat)],
        )?;
    }
    if let Some(body) = &body {
        crate::search::index_text(tx, parent.message, parent.chat, body)?;
    }
    tx.execute(
        "INSERT INTO whatsapp_message_lifecycle
             (message_id,conversation_id,target,server_ms,authored_ms,kind,body)
         VALUES(?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(message_id) DO UPDATE SET
            server_ms=excluded.server_ms,authored_ms=excluded.authored_ms,
            kind=excluded.kind,body=excluded.body",
        params![
            parent.message,
            parent.chat,
            parent.key,
            time.server,
            time.authored,
            kind,
            body
        ],
    )?;
    Ok(Some(Delta {
        chat: parent.chat,
        message: parent.message,
        change: body.map_or(Change::Revoked, Change::Edited),
    }))
}

pub(crate) fn apply(tx: &Transaction<'_>, scope: &Scope, events: Vec<Event>) -> Result<Vec<Delta>> {
    let mut changes = Vec::new();
    for event in events {
        if matches!(event.action, Action::RemovedForMe) {
            let result = if event.own {
                removed_me::apply_own(tx, scope, &event)?
            } else {
                removed_me::apply(tx, scope, &event)?
            };
            if let Some(delta) = result {
                changes.push(delta);
            }
            continue;
        }
        let revoke = matches!(event.action, Action::Revoke);
        let time = Time {
            server: event.server_ms,
            authored: event.authored_ms,
        };
        let mut found = if event.own {
            own_parent(tx, scope, &event.peer, event.group, &event.target)?
        } else {
            parent(tx, scope, &event.peer, event.group, &event.target)?
        };
        let mut target = event.target;
        let mut remember_group = false;
        if matches!(found, Found::Missing)
            && let Some((authored, may_hold)) = event.group_echo_target
        {
            target = authored;
            if let Some(row) = super::group_device_echo::original(
                tx,
                scope,
                &event.peer,
                &event.target,
                &authored,
            )? {
                found = Found::Exact(Parent {
                    chat: row.conversation,
                    message: row.message,
                    key: authored,
                    created_ms: row.created_ms,
                    body: row.body,
                    forwarded: Some(false),
                    media: None,
                });
            } else {
                // This bodyless tombstone can only suppress an identically
                // authored echo in a group we already saved. No new route.
                remember_group =
                    may_hold && super::group_device_echo::known_group(tx, scope, &event.peer)?;
            }
        }
        let own_chat = event.own && !event.group && event.peer == *scope;
        let pending = (!event.own || own_chat || event.device_revoke || remember_group)
            && revoke
            && matches!(found, Found::Missing);
        if !pending && !matches!(found, Found::Exact(_)) {
            // Do not hold replacement text for an unknown target. No lookup
            // or change is made from an ambiguous saved identity.
            continue;
        }
        let inserted = tx.execute(
            "INSERT INTO whatsapp_lifecycle_events
                 (account_scope,peer,event,target,group_chat,server_ms,authored_ms,kind,pending)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(account_scope,peer,event) DO NOTHING",
            params![
                scope,
                event.peer,
                event.key,
                target,
                event.group,
                time.server,
                time.authored,
                event.kind(),
                pending
            ],
        )?;
        if inserted == 0 {
            continue;
        }
        if pending {
            let pending: usize = tx.query_row(
                "SELECT count(*) FROM whatsapp_lifecycle_events WHERE account_scope=?1 AND pending=1",
                [scope], |row| row.get(0),
            )?;
            if pending > MAX_PENDING_REVOKES {
                // Fail the durable batch, rather than acknowledging a
                // revocation we couldn't remember or evicting earlier proof.
                return Err(Error::Invalid("pending linked revocation limit"));
            }
        }
        if let Found::Exact(row) = found
            && window(row.created_ms, time, revoke)
            && let Some(result) = change(tx, &row, time, event.action)?
        {
            changes.push(result);
        }
    }
    Ok(changes)
}

pub(crate) fn on_arrival(
    tx: &Transaction<'_>,
    scope: &Scope,
    peer: &Scope,
    group: bool,
    row: Arrival<'_>,
) -> Result<Option<Delta>> {
    if !group
        && (row.media.is_none()
            || super::media::direct_photo_target(tx, scope, peer, row.chat, row.message)?
                == Some(row.target))
        && let Some(delta) = removed_me::on_arrival(tx, scope, peer, &row)?
    {
        return Ok(Some(delta));
    }
    // A second device envelope for an identity already revoked is never
    // another visible copy. The same actor/chat/id was already attested.
    let prior = tx
        .query_row(
            "SELECT server_ms,authored_ms FROM whatsapp_message_lifecycle
         WHERE conversation_id=?1 AND target=?2 AND kind=2 LIMIT 1",
            params![row.chat, row.target],
            |r| {
                Ok(Time {
                    server: r.get(0)?,
                    authored: r.get(1)?,
                })
            },
        )
        .optional()?;
    if let Some(time) = prior {
        // Project this newly inserted envelope only; never guess among
        // existing rows or rewrite the original target.
        let parent = Parent {
            chat: row.chat,
            message: row.message,
            key: row.target,
            created_ms: row.created_ms,
            body: row.body.to_owned(),
            forwarded: None,
            media: row.media,
        };
        return change(tx, &parent, time, Action::Revoke);
    }
    let approved = tx
        .query_row(
            "SELECT server_ms,authored_ms FROM whatsapp_lifecycle_events
         WHERE account_scope=?1 AND peer=?2 AND target=?3 AND group_chat=?4 AND pending=1
           AND server_ms>=?5 AND server_ms<=?6 ORDER BY server_ms LIMIT 1",
            params![
                scope,
                peer,
                row.target,
                group,
                row.created_ms,
                row.created_ms.saturating_add(REVOKE_WINDOW)
            ],
            |r| {
                Ok(Time {
                    server: r.get(0)?,
                    authored: r.get(1)?,
                })
            },
        )
        .optional()?;
    let mut delta = None;
    if let Some(time) = approved
        && let Found::Exact(parent) = parent(tx, scope, peer, group, &row.target)?
        && parent.message == row.message
        && window(parent.created_ms, time, true)
    {
        delta = change(tx, &parent, time, Action::Revoke)?;
    }
    // The exact original arrived. Retain immutable dedup keys, but no
    // longer count them against unresolved capacity.
    tx.execute(
        "UPDATE whatsapp_lifecycle_events SET pending=0
         WHERE account_scope=?1 AND peer=?2 AND target=?3 AND group_chat=?4 AND pending=1",
        params![scope, peer, row.target, group],
    )?;
    Ok(delta)
}

// An own-device row is not in inbound_events or the peer send ledger.
pub(super) fn on_self_arrival(
    tx: &Transaction<'_>,
    scope: &Scope,
    key: &Scope,
    chat: ConversationId,
    message: MessageId,
) -> Result<Option<Delta>> {
    let Found::Exact(parent) = own_parent(tx, scope, scope, false, key)? else {
        return Err(Error::InboundLedger);
    };
    if parent.chat != chat || parent.message != message {
        return Err(Error::InboundLedger);
    }
    let approved = tx
        .query_row(
            "SELECT server_ms,authored_ms FROM whatsapp_lifecycle_events
         WHERE account_scope=?1 AND peer=?1 AND target=?2 AND group_chat=0 AND pending=1
           AND kind=2 AND server_ms>=?3 AND server_ms<=?4 ORDER BY server_ms LIMIT 1",
            params![
                scope,
                key,
                parent.created_ms,
                parent.created_ms.saturating_add(REVOKE_WINDOW)
            ],
            |r| {
                Ok(Time {
                    server: r.get(0)?,
                    authored: r.get(1)?,
                })
            },
        )
        .optional()?;
    let change = if let Some(time) = approved {
        change(tx, &parent, time, Action::Revoke)?
    } else {
        None
    };
    tx.execute(
        "UPDATE whatsapp_lifecycle_events SET pending=0
         WHERE account_scope=?1 AND peer=?1 AND target=?2 AND group_chat=0 AND pending=1",
        params![scope, key],
    )?;
    Ok(change)
}

pub(super) fn on_device_echo(
    tx: &Transaction<'_>,
    scope: &Scope,
    identity: super::device_echo::Identity,
) -> Result<Option<Delta>> {
    let original = super::device_echo::original(tx, scope, identity)?;
    let parent = Parent {
        chat: identity.conversation,
        message: identity.message,
        key: original.key,
        created_ms: original.created_ms,
        body: original.body,
        forwarded: Some(false),
        media: None,
    };
    let mut approved = None::<Time>;
    for (peer, key) in std::iter::once(identity.pn).chain(identity.lid) {
        let prior = tx
            .query_row(
                "SELECT server_ms,authored_ms FROM whatsapp_lifecycle_events
             WHERE account_scope=?1 AND peer=?2 AND target=?3 AND group_chat=0 AND pending=1
               AND kind=2 AND server_ms>=?4 AND server_ms<=?5 ORDER BY server_ms LIMIT 1",
                params![
                    scope,
                    peer,
                    key,
                    parent.created_ms,
                    parent.created_ms.saturating_add(REVOKE_WINDOW)
                ],
                |r| {
                    Ok(Time {
                        server: r.get(0)?,
                        authored: r.get(1)?,
                    })
                },
            )
            .optional()?;
        if let Some(time) = prior
            && approved.is_none_or(|first| time.server < first.server)
        {
            approved = Some(time);
        }
        tx.execute(
            "UPDATE whatsapp_lifecycle_events SET pending=0
             WHERE account_scope=?1 AND peer=?2 AND target=?3 AND group_chat=0 AND pending=1",
            params![scope, peer, key],
        )?;
    }
    if let Some(time) = approved {
        change(tx, &parent, time, Action::Revoke)
    } else {
        Ok(None)
    }
}

pub(super) fn on_group_device_echo(
    tx: &Transaction<'_>,
    scope: &Scope,
    peer: &Scope,
    row: Arrival<'_>,
) -> Result<Option<Delta>> {
    let approved = tx
        .query_row(
            "SELECT server_ms,authored_ms FROM whatsapp_lifecycle_events
          WHERE account_scope=?1 AND peer=?2 AND target=?3 AND group_chat=1 AND pending=1
            AND kind=2 AND server_ms>=?4 AND server_ms<=?5 ORDER BY server_ms LIMIT 1",
            params![
                scope,
                peer,
                row.target,
                row.created_ms,
                row.created_ms.saturating_add(REVOKE_WINDOW)
            ],
            |r| {
                Ok(Time {
                    server: r.get(0)?,
                    authored: r.get(1)?,
                })
            },
        )
        .optional()?;
    tx.execute(
        "UPDATE whatsapp_lifecycle_events SET pending=0
          WHERE account_scope=?1 AND peer=?2 AND target=?3 AND group_chat=1 AND pending=1",
        params![scope, peer, row.target],
    )?;
    if let Some(time) = approved {
        let parent = Parent {
            chat: row.chat,
            message: row.message,
            key: row.target,
            created_ms: row.created_ms,
            body: row.body.to_owned(),
            forwarded: Some(false),
            media: None,
        };
        change(tx, &parent, time, Action::Revoke)
    } else {
        Ok(None)
    }
}

pub(crate) struct Arrival<'a> {
    pub chat: ConversationId,
    pub message: MessageId,
    pub target: Scope,
    pub created_ms: i64,
    pub body: &'a str,
    pub media: Option<bool>,
}

pub(crate) fn revoked(conn: &Connection, chat: ConversationId, id: MessageId) -> Result<bool> {
    // Generic unavailable-body fence for search, quotes and add-ons. It does
    // not assert why the body was removed or which other people can see it.
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle
         WHERE conversation_id=?1 AND message_id=?2 AND kind=2)
         OR EXISTS(SELECT 1 FROM whatsapp_removed_for_me
         WHERE conversation_id=?1 AND message_id=?2)",
        params![chat, id],
        |r| r.get(0),
    )?)
}

pub(crate) fn decorate(conn: &Connection, rows: &mut [Message]) -> Result<()> {
    let linked = |row: &Message| {
        matches!(
            row.delivery,
            Delivery::WhatsAppReceived
                | Delivery::WhatsAppGroupReceived
                | Delivery::WhatsAppMediaReceived
                | Delivery::WhatsAppGroupMediaReceived
                | Delivery::WhatsAppPollReceived
                | Delivery::WhatsAppGroupPollReceived
                | Delivery::WhatsAppLocationReceived
                | Delivery::WhatsAppGroupLocationReceived
                | Delivery::WhatsAppSubmissionUnknown
                | Delivery::WhatsAppSubmitted
                | Delivery::WhatsAppSent
                | Delivery::WhatsAppDelivered
                | Delivery::WhatsAppRead
                | Delivery::WhatsAppSelfEcho
                | Delivery::WhatsAppOtherDevice
        )
    };
    if !rows.iter().any(linked) {
        return Ok(());
    }
    let mut read = conn.prepare_cached(
        "SELECT CASE WHEN h.message_id IS NOT NULL THEN 3 ELSE l.kind END,
                CASE WHEN h.message_id IS NULL THEN l.body END
         FROM messages m
         LEFT JOIN whatsapp_message_lifecycle l ON l.conversation_id=m.conversation_id AND l.message_id=m.id
         LEFT JOIN whatsapp_removed_for_me h ON h.conversation_id=m.conversation_id AND h.message_id=m.id
         WHERE m.conversation_id=?1 AND m.id=?2 AND (l.message_id IS NOT NULL OR h.message_id IS NOT NULL)",
    )?;
    for row in rows.iter_mut().filter(|r| linked(r)) {
        let effect = read
            .query_row(params![row.conversation, row.id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .optional()?;
        match effect {
            Some((1, Some(body))) => {
                crate::validate_message_text(&body)?;
                row.body = body;
                row.edited_on_whatsapp = true;
            }
            Some((kind @ (2 | 3), None)) => {
                row.body = if kind == 3 {
                    REMOVED_FOR_ME_MESSAGE
                } else {
                    REVOKED_MESSAGE
                }
                .into();
                row.revoked_on_whatsapp = true;
                row.received_media = None;
                row.reply_to = None;
                row.linked_quote = None;
                row.linked_reactions = [0; 7];
            }
            None => {}
            Some(_) => return Err(Error::InboundLedger),
        }
    }
    Ok(())
}
