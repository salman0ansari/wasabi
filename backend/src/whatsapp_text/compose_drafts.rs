//! Linked Workspace UI state. Reading it never starts a transport, mutates
//! unread state, or reads any previous outbound attempt.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::{ConversationId, Error, MessageId, Result, Store};

use super::{
    Scope,
    relations::{self, QuoteChoice},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub conversation: ConversationId,
    pub account: Scope,
    pub peer: Scope,
    pub group: bool,
}

impl Route {
    pub(crate) fn validate(self) -> Result<()> {
        if self.conversation <= 0 || self.account == [0; 32] || self.peer == [0; 32] {
            return Err(Error::MissingReference);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Version {
    profile: [u8; 16],
    route: Route,
    revision: i64,
}

impl Version {
    pub fn route(self) -> Route {
        self.route
    }

    pub(crate) fn validate(self) -> Result<()> {
        self.route.validate()?;
        if self.revision < 0 {
            return Err(Error::Invalid("linked draft version"));
        }
        Ok(())
    }
}

pub struct Snapshot {
    pub version: Version,
    pub body: String,
    pub quote: Option<MessageId>,
}

pub(crate) fn validate_body(body: &str) -> Result<()> {
    if body.len() > crate::MAX_MESSAGE_TEXT_BYTES || body.contains('\0') {
        return Err(Error::Invalid("linked draft text"));
    }
    Ok(())
}

pub(super) fn current_route(conn: &Connection, route: Route) -> Result<()> {
    route.validate()?;
    let present: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM whatsapp_text_routes r
         LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
         WHERE r.conversation_id=?1 AND r.account_scope=?2 AND r.peer=?3
           AND r.kind=?4 AND coalesce(p.archived,0)=0)",
        params![route.conversation, route.account, route.peer, route.group],
        |row| row.get(0),
    )?;
    if !present {
        return Err(Error::MissingReference);
    }
    Ok(())
}

fn snapshot(conn: &Connection, profile: [u8; 16], route: Route) -> Result<Snapshot> {
    current_route(conn, route)?;
    let saved = conn
        .query_row(
            "SELECT revision,account_scope,peer,kind,
                    CASE WHEN length(CAST(body AS BLOB))<=16384 THEN body END,quote_message_id
             FROM whatsapp_compose_drafts WHERE conversation_id=?1",
            [route.conversation],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Scope>(1)?,
                    row.get::<_, Scope>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<MessageId>>(5)?,
                ))
            },
        )
        .optional()?;
    let (revision, body, quote) = match saved {
        None => (0, String::new(), None),
        Some((revision, account, peer, group, body, quote))
            if revision > 0
                && account == route.account
                && peer == route.peer
                && group == route.group
                && quote.is_none_or(|id| id > 0) =>
        {
            validate_body(&body)?;
            (revision, body, quote)
        }
        Some(_) => return Err(Error::Conflict),
    };
    Ok(Snapshot {
        version: Version {
            profile,
            route,
            revision,
        },
        body,
        quote,
    })
}

fn write(
    conn: &Connection,
    expected: Version,
    body: &str,
    quote: Option<MessageId>,
) -> Result<Version> {
    let revision = expected.revision.checked_add(1).ok_or(Error::Conflict)?;
    let route = expected.route;
    let written = conn.execute(
        "INSERT INTO whatsapp_compose_drafts(conversation_id,account_scope,peer,kind,revision,body,quote_message_id)
         VALUES (?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(conversation_id) DO UPDATE SET revision=excluded.revision,
           body=excluded.body,quote_message_id=excluded.quote_message_id
         WHERE revision=?8 AND account_scope=excluded.account_scope
           AND peer=excluded.peer AND kind=excluded.kind",
        params![route.conversation, route.account, route.peer, route.group, revision, body, quote, expected.revision],
    )?;
    if written != 1 {
        return Err(Error::Conflict);
    }
    Ok(Version {
        revision,
        ..expected
    })
}

// Called only inside the same IMMEDIATE transaction that reserves a genuine
// one-shot attempt. A rollback retains the draft; a restart never
// implicitly rehydrates an admitted attempt as a fresh draft.
pub(super) fn consume(conn: &Connection, profile: [u8; 16], expected: Version) -> Result<()> {
    expected.validate()?;
    if expected.profile != profile || snapshot(conn, profile, expected.route)?.version != expected {
        return Err(Error::Conflict);
    }
    write(conn, expected, "", None)?;
    Ok(())
}

// Only metadata is read: an unrelated saved body or quote is not loaded.
pub(super) fn empty_version(
    conn: &Connection,
    profile: [u8; 16],
    route: Route,
) -> Result<Option<Version>> {
    current_route(conn, route)?;
    let current = conn
        .query_row(
            "SELECT revision,account_scope,peer,kind,body='' AND quote_message_id IS NULL
             FROM whatsapp_compose_drafts WHERE conversation_id=?1",
            [route.conversation],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Scope>(1)?,
                    row.get::<_, Scope>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            },
        )
        .optional()?;
    match current {
        None => Ok(Some(Version {
            profile,
            route,
            revision: 0,
        })),
        Some((revision, account, peer, group, empty))
            if revision > 0
                && account == route.account
                && peer == route.peer
                && group == route.group =>
        {
            Ok(empty.then_some(Version {
                profile,
                route,
                revision,
            }))
        }
        Some(_) => Err(Error::Conflict),
    }
}

pub(super) fn write_restored_body(
    tx: &Transaction<'_>,
    profile: [u8; 16],
    expected: Version,
    body: &str,
) -> Result<bool> {
    crate::validate_message_text(body)?;
    if expected.profile != profile || empty_version(tx, profile, expected.route)? != Some(expected)
    {
        return Ok(false);
    }
    write(tx, expected, body, None)?;
    Ok(true)
}

impl Store {
    /// Return presence for exact linked routes only; neither draft text nor
    /// a reply target is selected. An authorized attempt clears this row's
    /// content atomically and never contributes a marker of its own.
    pub(crate) fn whatsapp_draft_presence(&self) -> Result<Vec<Route>> {
        let mut read = self.conn.prepare_cached(
            "SELECT r.conversation_id,r.account_scope,r.peer,r.kind
               FROM whatsapp_compose_drafts d
               JOIN whatsapp_text_routes r ON r.conversation_id=d.conversation_id
                 AND r.account_scope=d.account_scope AND r.peer=d.peer AND r.kind=d.kind
               WHERE d.revision>0 AND length(CAST(d.body AS BLOB))<=16384
                 AND instr(CAST(d.body AS BLOB),x'00')=0
                 AND (d.body<>'' OR d.quote_message_id IS NOT NULL)
                 AND (d.quote_message_id IS NULL OR EXISTS(SELECT 1 FROM messages q
                      WHERE q.id=d.quote_message_id AND q.conversation_id=d.conversation_id))
               ORDER BY r.conversation_id LIMIT ?1",
        )?;
        let mut rows = read.query([super::MAX_ROUTES + 1])?;
        let mut routes = Vec::new();
        while let Some(row) = rows.next()? {
            if routes.len() == super::MAX_ROUTES {
                return Err(Error::Invalid("linked draft presence limit"));
            }
            let route = Route {
                conversation: row.get(0)?,
                account: row.get(1)?,
                peer: row.get(2)?,
                group: row.get(3)?,
            };
            route.validate()?;
            routes.push(route);
        }
        Ok(routes)
    }

    pub(crate) fn whatsapp_recent_chat(&self) -> Result<Option<Route>> {
        let result = self.conn
            .query_row(
                "SELECT r.conversation_id,r.account_scope,r.peer,r.kind
                 FROM whatsapp_recent_chat recent JOIN whatsapp_text_routes r
                   ON r.conversation_id=recent.conversation_id AND r.account_scope=recent.account_scope
                   AND r.peer=recent.peer AND r.kind=recent.kind
                 LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
                 WHERE recent.singleton=1 AND coalesce(p.archived,0)=0",
                [],
                |row| {
                    Ok(Route {
                        conversation: row.get(0)?,
                        account: row.get(1)?,
                        peer: row.get(2)?,
                        group: row.get(3)?,
                    })
                },
            )
            .optional()?;
        if let Some(route) = result {
            route.validate()?;
        }
        Ok(result)
    }

    pub(crate) fn remember_whatsapp_chat(&mut self, route: Option<Route>) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(route) = route {
            current_route(&tx, route)?;
            tx.execute(
                "INSERT INTO whatsapp_recent_chat(singleton,conversation_id,account_scope,peer,kind)
                 VALUES (1,?1,?2,?3,?4)
                 ON CONFLICT(singleton) DO UPDATE SET conversation_id=excluded.conversation_id,
                    account_scope=excluded.account_scope,peer=excluded.peer,kind=excluded.kind
                 WHERE conversation_id<>excluded.conversation_id OR account_scope<>excluded.account_scope
                    OR peer<>excluded.peer OR kind<>excluded.kind",
                params![route.conversation, route.account, route.peer, route.group],
            )?;
        } else {
            tx.execute("DELETE FROM whatsapp_recent_chat WHERE singleton=1", [])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn whatsapp_compose_draft(&self, route: Route) -> Result<Snapshot> {
        let tx = self.conn.unchecked_transaction()?;
        let saved = snapshot(&tx, self.profile, route)?;
        tx.commit()?;
        Ok(saved)
    }

    pub(crate) fn save_whatsapp_compose(
        &mut self,
        expected: Version,
        body: &str,
        quote: Option<QuoteChoice>,
    ) -> Result<Version> {
        expected.validate()?;
        validate_body(body)?;
        let profile = self.profile;
        if expected.profile != profile {
            return Err(Error::Conflict);
        }
        let route = expected.route;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let saved = snapshot(&tx, profile, route)?;
        if saved.version != expected {
            return Err(Error::Conflict);
        }
        let quote = quote
            .map(|choice| {
                relations::authorize_linked_reply(
                    &tx,
                    route.account,
                    route.conversation,
                    choice,
                    route.group,
                )
                .map(|(message, _)| message)
            })
            .transpose()?;
        let result = if saved.body == body && saved.quote == quote {
            expected
        } else {
            write(&tx, expected, body, quote)?
        };
        tx.commit()?;
        Ok(result)
    }
}
