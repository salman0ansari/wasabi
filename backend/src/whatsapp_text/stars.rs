//! Observed linked stars and exact proof for an explicit app-state action.
//! These are never local stars or a claim to a complete account history.

pub mod account;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{
    Scope, lifecycle,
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    profile: [u8; 16],
    account: Scope,
    chat: ConversationId,
    peer: Scope,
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
        && observations
            .iter()
            .all(|o| o.peer != [0; 32] && o.target.key != [0; 32] && o.version_ms > 0)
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
    let peer = conn
        .query_row(
            "SELECT peer FROM whatsapp_text_routes WHERE account_scope=?1 AND conversation_id=?2",
            params![account, chat],
            |r| r.get::<_, Scope>(0),
        )
        .optional()?
        .filter(|peer| *peer != [0; 32])
        .ok_or(Error::MissingReference)?;
    Ok(Stamp {
        profile,
        account,
        chat,
        peer,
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
                let Some(id) = relations::resolve(&tx, chat, &scope, cursor.target)? else {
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
            || relations::resolve(&tx, chat, &scope, wanted.target)? != Some(choice.message)
            || lifecycle::revoked(&tx, chat, choice.message)?
        {
            return Err(Error::MissingReference);
        }
        let context = self.context_around(chat, choice.message, RADIUS)?;
        tx.commit()?;
        Ok(context)
    }
}
