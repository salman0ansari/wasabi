//! Observed linked stars and exact proof for an explicit app-state action.
//! These are never local stars or a claim to a complete account history.

pub mod account;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{
    Attempt, Scope, lifecycle, message_marker,
    relations::{self, AuthorizedQuote, Target, TargetKind},
};
use crate::{ConversationId, Error, MessageContext, MessageId, Result, Store};

pub const MAX_BATCH: usize = 64;
const MAX_ACCOUNT_MARKS: usize = 2048;
const SCAN: usize = 64;
const PAGE: usize = 24;
const RADIUS: usize = 5;

pub struct Observation {
    pub peer: Scope,
    pub target: Target,
    pub version_ms: i64,
    pub starred: bool,
    pub group_own: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    profile: [u8; 16],
    account: Scope,
    chat: ConversationId,
    peer: Scope,
    group: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    stamp: Stamp,
    version_ms: i64,
    target: Target,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    cursor: Cursor,
    message: MessageId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StarChoice {
    stamp: Stamp,
    message: MessageId,
    target: Target,
    last: Option<(i64, bool)>,
}

impl StarChoice {
    pub fn newer_observation(self, older: Self) -> bool {
        self.stamp == older.stamp
            && self.message == older.message
            && self.target == older.target
            && self
                .last
                .is_some_and(|(version, _)| older.last.is_none_or(|(was, _)| version > was))
    }
}

pub struct StarReview {
    pub choice: StarChoice,
    pub message: MessageId,
    pub body: String,
    pub starred: Option<bool>,
}

pub struct AuthorizedStar {
    pub peer: Scope,
    pub route: Vec<u8>,
    pub proof: AuthorizedQuote,
    pub starred: bool,
}

pub struct Entry {
    pub choice: Choice,
    pub message: MessageId,
    pub preview: String,
}

pub struct Page {
    pub rows: Vec<Entry>,
    pub next: Option<Cursor>,
    pub incomplete: bool,
}

pub(crate) fn valid(scope: Scope, observations: &[Observation]) -> Result<()> {
    if scope != [0; 32]
        && (1..=MAX_BATCH).contains(&observations.len())
        && observations.iter().all(|o| {
            o.peer != [0; 32]
                && o.target.key != [0; 32]
                && o.version_ms > 0
                && (!o.group_own || o.target.kind == TargetKind::Outgoing)
        })
    {
        Ok(())
    } else {
        Err(Error::Invalid("linked star observations"))
    }
}

fn stamp(
    conn: &Connection,
    profile: [u8; 16],
    account: Scope,
    chat: ConversationId,
) -> Result<Stamp> {
    let (peer, group) = conn
        .query_row(
            "SELECT peer,kind FROM whatsapp_text_routes WHERE account_scope=?1 AND conversation_id=?2",
            params![account, chat],
            |row| Ok((row.get::<_, Scope>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?
        .filter(|(peer, _)| *peer != [0; 32])
        .ok_or(Error::MissingReference)?;
    Ok(Stamp {
        profile,
        account,
        chat,
        peer,
        group,
    })
}

fn incomplete(conn: &Connection, scope: Scope) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM whatsapp_observed_star_gap WHERE account_scope=?1)",
        [scope],
        |r| r.get(0),
    )?)
}

fn target(kind: i64, key: Scope) -> Result<Target> {
    if key == [0; 32] {
        return Err(Error::InboundLedger);
    }
    let kind = match kind {
        1 => TargetKind::Incoming,
        2 => TargetKind::Outgoing,
        _ => return Err(Error::InboundLedger),
    };
    Ok(Target { kind, key })
}

struct GroupOwn {
    chat: ConversationId,
    message: MessageId,
    visible: bool,
}

fn own_group_target(
    conn: &Connection,
    account: Scope,
    peer: Scope,
    key: Scope,
) -> Result<Option<GroupOwn>> {
    // The native text attempt reserved this opaque group+stanza key before
    // its handoff. Retain exact unstars that arrive before acknowledgment;
    // app-state never supplies delivery evidence or resolves body matches.
    let row = conn.query_row(
        "SELECT r.conversation_id,m.id,s.attempt,m.request_key,s.state,b.evidence,
                coalesce(p.archived,0)=0 AND coalesce(g.expiration,0)=0
                    AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
                        WHERE l.conversation_id=m.conversation_id AND l.message_id=m.id)
         FROM whatsapp_receipt_bindings b
         JOIN whatsapp_text_attempts s ON s.attempt=b.attempt
         JOIN whatsapp_own_targets t ON t.attempt=b.attempt
         JOIN whatsapp_text_routes r ON r.conversation_id=s.conversation_id
            AND r.account_scope=b.account_scope AND r.peer=b.peer AND r.kind=1
         JOIN messages m ON m.conversation_id=r.conversation_id AND m.id=s.message_id
         LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
         LEFT JOIN whatsapp_group_observations g ON g.account_scope=r.account_scope AND g.peer=r.peer
         WHERE b.account_scope=?1 AND b.peer=?2 AND b.message_key=?3
           AND r.peer<>r.account_scope AND length(r.route) BETWEEN 29 AND 96
           AND s.state IN (0,1) AND b.evidence IN (0,1)
           AND m.created_ms>0 AND m.reply_message_id IS NULL
           AND length(m.request_key)<=82 AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384
           AND NOT EXISTS(SELECT 1 FROM inbound_events i WHERE i.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_group_device_echoes e WHERE e.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_attachments a WHERE a.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls q WHERE q.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations l WHERE l.message_id=m.id)",
        params![account, peer, key],
        |row| Ok((
            row.get::<_, ConversationId>(0)?, row.get::<_, MessageId>(1)?,
            row.get::<_, Attempt>(2)?, row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?, row.get::<_, i64>(5)?, row.get::<_, bool>(6)?,
        )),
    ).optional()?;
    let Some((chat, message, attempt, marker, state, evidence, allowed)) = row else {
        return Ok(None);
    };
    if attempt == [0; 16]
        || marker != message_marker(&attempt, if evidence == 0 { state } else { 3 })
    {
        return Ok(None);
    }
    // The original group preflight rejects expiring sends. A later positive
    // disappearing-mode observation is a veto, not a current-state claim.
    Ok(Some(GroupOwn {
        chat,
        message,
        visible: allowed && evidence == 1,
    }))
}

// Keep the additional lookup private to the observed-star read paths. The
// generic quote, reaction, receipt and mutation resolvers are unchanged.
fn resolve_star(
    conn: &Connection,
    account: Scope,
    chat: ConversationId,
    peer: Scope,
    group: bool,
    target: Target,
) -> Result<Option<MessageId>> {
    if group && target.kind == TargetKind::Outgoing {
        return Ok(own_group_target(conn, account, peer, target.key)?
            .filter(|row| row.chat == chat && row.visible)
            .map(|row| row.message));
    }
    relations::resolve(conn, chat, &account, target)
}

fn review_exact(
    conn: &Connection,
    profile: [u8; 16],
    account: Scope,
    chat: ConversationId,
    message: MessageId,
) -> Result<(StarChoice, AuthorizedQuote)> {
    if account == [0; 32] || chat <= 0 || message <= 0 || incomplete(conn, account)? {
        return Err(Error::MissingReference);
    }
    // The existing protected received-direct reference binds the actual
    // sender, same-chat message ID and original unedited body. It is not
    // available for groups, old disconnected rows, images or outgoing IDs.
    let (_, proof) = relations::reviewed(conn, account, chat, message)?;
    let stamp = stamp(conn, profile, account, chat)?;
    let target = Target {
        kind: TargetKind::Incoming,
        key: proof.identity,
    };
    let last = conn
        .query_row(
            "SELECT version_ms,starred FROM whatsapp_star_observations
         WHERE account_scope=?1 AND peer=?2 AND target_kind=?3 AND target=?4",
            params![account, stamp.peer, target.kind as i64, target.key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok((
        StarChoice {
            stamp,
            message,
            target,
            last,
        },
        proof,
    ))
}

impl Store {
    pub(crate) fn review_whatsapp_star(
        &self,
        account: Scope,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<StarReview> {
        let tx = self.conn.unchecked_transaction()?;
        let (choice, proof) = review_exact(&tx, self.profile, account, chat, message)?;
        tx.commit()?;
        Ok(StarReview {
            choice,
            message,
            body: proof.body,
            starred: choice.last.map(|(_, value)| value),
        })
    }

    pub(crate) fn authorize_whatsapp_star(
        &self,
        account: Scope,
        chat: ConversationId,
        choice: StarChoice,
        starred: bool,
    ) -> Result<AuthorizedStar> {
        if choice.stamp.profile != self.profile
            || choice.stamp.account != account
            || choice.stamp.chat != chat
        {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let (verified, proof) = review_exact(&tx, self.profile, account, chat, choice.message)?;
        if verified != choice || verified.last.is_some_and(|(_, current)| current == starred) {
            return Err(Error::Conflict);
        }
        let route: Vec<u8> = tx
            .query_row(
                "SELECT route FROM whatsapp_text_routes WHERE account_scope=?1 AND peer=?2
             AND conversation_id=?3 AND kind=0 AND length(route) BETWEEN 29 AND 96",
                params![account, verified.stamp.peer, chat],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::MissingReference)?;
        tx.commit()?;
        Ok(AuthorizedStar {
            peer: verified.stamp.peer,
            route,
            proof,
            starred,
        })
    }

    pub(crate) fn store_whatsapp_stars(
        &mut self,
        scope: Scope,
        observations: Vec<Observation>,
    ) -> Result<()> {
        valid(scope, &observations)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if incomplete(&tx, scope)? {
            return Err(Error::MissingReference);
        }
        for item in observations {
            if item.target.kind == TargetKind::Outgoing {
                if item.group_own {
                    // Ignore unknown groups and IDs before using any of the
                    // bounded observed-star ledger.
                    if own_group_target(&tx, scope, item.peer, item.target.key)?.is_none() {
                        continue;
                    }
                } else if tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM whatsapp_text_routes
                     WHERE account_scope=?1 AND peer=?2 AND kind=1)",
                    params![scope, item.peer],
                    |row| row.get::<_, bool>(0),
                )? {
                    // Do not grant new group visibility to a direct proof.
                    continue;
                }
            }
            tx.execute(
                "INSERT INTO whatsapp_star_observations
                    (account_scope,peer,target_kind,target,version_ms,starred)
                 VALUES(?1,?2,?3,?4,?5,?6)
                 ON CONFLICT(account_scope,peer,target_kind,target) DO UPDATE SET
                    version_ms=excluded.version_ms,starred=excluded.starred
                 WHERE excluded.version_ms>version_ms
                    OR (excluded.version_ms=version_ms AND starred=1 AND excluded.starred=0)",
                params![
                    scope,
                    item.peer,
                    item.target.kind as i64,
                    item.target.key,
                    item.version_ms,
                    item.starred
                ],
            )?;
        }
        let count: usize = tx.query_row(
            "SELECT count(*) FROM (SELECT 1 FROM whatsapp_star_observations WHERE account_scope=?1 LIMIT ?2)",
            params![scope, (MAX_ACCOUNT_MARKS + 1) as i64], |r| r.get(0),
        )?;
        if count > MAX_ACCOUNT_MARKS {
            // Never drop an unstar tombstone to make an older mark visible.
            return Err(Error::Invalid("linked star storage limit"));
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn mark_whatsapp_star_gap(&mut self, scope: Scope) -> Result<()> {
        if scope == [0; 32] {
            return Err(Error::Invalid("linked star account"));
        }
        self.conn.execute(
            "INSERT INTO whatsapp_observed_star_gap(account_scope) VALUES(?1) ON CONFLICT DO NOTHING",
            [scope],
        )?;
        Ok(())
    }

    pub(crate) fn whatsapp_stars(
        &self,
        scope: Scope,
        chat: ConversationId,
        before: Option<Cursor>,
    ) -> Result<Page> {
        let tx = self.conn.unchecked_transaction()?;
        let stamp = stamp(&tx, self.profile, scope, chat)?;
        if before.is_some_and(|cursor| cursor.stamp != stamp) {
            return Err(Error::MissingReference);
        }
        if incomplete(&tx, scope)? {
            return Ok(Page {
                rows: Vec::new(),
                next: None,
                incomplete: true,
            });
        }
        let (rows, next) = {
            let mut statement = tx.prepare_cached(
                "SELECT version_ms,target_kind,target FROM whatsapp_star_observations
                 WHERE account_scope=?1 AND peer=?2 AND starred=1
                   AND (?3 IS NULL OR (version_ms,target_kind,target)<(?3,?4,?5))
                 ORDER BY version_ms DESC,target_kind DESC,target DESC LIMIT ?6",
            )?;
            let mut marks = statement.query(params![
                scope,
                stamp.peer,
                before.map(|c| c.version_ms),
                before.map(|c| c.target.kind as i64),
                before.map(|c| c.target.key),
                (SCAN + 1) as i64
            ])?;
            let mut entries = Vec::new();
            let mut after = None;
            let mut scanned = 0;
            let mut next = None;
            while let Some(mark) = marks.next()? {
                // Scan a bounded set even if none of the account's marks can
                // resolve to messages held by this local workspace.
                if scanned == SCAN || entries.len() == PAGE {
                    next = after;
                    break;
                }
                scanned += 1;
                let cursor = Cursor {
                    stamp,
                    version_ms: mark.get(0)?,
                    target: target(mark.get(1)?, mark.get(2)?)?,
                };
                after = Some(cursor);
                let Some(id) =
                    resolve_star(&tx, scope, chat, stamp.peer, stamp.group, cursor.target)?
                else {
                    continue;
                };
                if lifecycle::revoked(&tx, chat, id)? {
                    continue;
                }
                if let Some(preview) = relations::preview(&tx, chat, id)? {
                    entries.push(Entry {
                        choice: Choice {
                            cursor,
                            message: id,
                        },
                        message: id,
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

    pub(crate) fn view_whatsapp_star(
        &self,
        scope: Scope,
        chat: ConversationId,
        choice: Choice,
    ) -> Result<MessageContext> {
        let tx = self.conn.unchecked_transaction()?;
        let current = stamp(&tx, self.profile, scope, chat)?;
        let wanted = choice.cursor;
        if current != wanted.stamp || incomplete(&tx, scope)? {
            return Err(Error::MissingReference);
        }
        let version = tx
            .query_row(
                "SELECT version_ms FROM whatsapp_star_observations
             WHERE account_scope=?1 AND peer=?2 AND target_kind=?3 AND target=?4 AND starred=1",
                params![
                    scope,
                    current.peer,
                    wanted.target.kind as i64,
                    wanted.target.key
                ],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        if version != Some(wanted.version_ms)
            || resolve_star(&tx, scope, chat, current.peer, current.group, wanted.target)?
                != Some(choice.message)
            || lifecycle::revoked(&tx, chat, choice.message)?
        {
            return Err(Error::MissingReference);
        }
        let context = self.context_around(chat, choice.message, RADIUS)?;
        tx.commit()?;
        Ok(context)
    }
}
