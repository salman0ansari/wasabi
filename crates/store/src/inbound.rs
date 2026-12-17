//! Encrypted ordinary direct capture, independent of outbox dispatch state,
//! provider history, receipt sending and all desktop/UI operations.

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use wasabi_application::inbound::{
    CaptureError, Committed, CurrentWindow, EligibleText, InboundStore, LocalMessageId, PageCursor,
    ReceivedPage, ReceivedRow, Result,
};
use wasabi_domain::outbox::DirectText;

use crate::CipherStore;

const PAGE: usize = 64;
pub(super) const SCHEMA: &str = include_str!("inbound.sql");

impl InboundStore for CipherStore {
    fn commit_exact(&mut self, text: EligibleText) -> Result<Committed> {
        let route = text.route();
        let generation = self
            .validate(route.scope())
            .map_err(|_| CaptureError::StaleAuthority)?;
        self.ready().map_err(|_| CaptureError::Unavailable)?;
        let scope = route.scope();
        let chat = scope.chat.as_bytes();
        let peer = route.peer();
        let local = route.local();
        let event = text.event();
        let key = event.key();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        tx.execute(
            "INSERT INTO incoming_direct_routes(generation, chat, peer, local)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(generation, chat) DO NOTHING",
            params![generation, chat, peer.as_bytes(), local.as_bytes()],
        )
        .map_err(unavailable)?;
        let bound: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM incoming_direct_routes
                 WHERE generation = ?1 AND chat = ?2 AND peer = ?3 AND local = ?4)",
                params![generation, chat, peer.as_bytes(), local.as_bytes()],
                |row| row.get(0),
            )
            .map_err(unavailable)?;
        if !bound {
            return Err(CaptureError::StaleAuthority);
        }
        let existing = tx
            .query_row(
                "SELECT seq, created_ms, body FROM incoming_direct
                 WHERE generation = ?1 AND chat = ?2 AND sender = ?3
                   AND recipient = ?4 AND remote_key = ?5",
                params![
                    generation,
                    chat,
                    peer.as_bytes(),
                    local.as_bytes(),
                    key.message.as_bytes()
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(unavailable)?;
        if let Some((seq, created_ms, body)) = existing {
            if created_ms != event.created_ms() || body != event.body().as_str() {
                return Err(CaptureError::Conflict);
            }
            // A matching immutable row was already committed. The schema's
            // capture transaction added its projection in the same commit.
            let id = LocalMessageId::new(seq).ok_or(CaptureError::Unavailable)?;
            tx.commit().map_err(unavailable)?;
            return Ok(Committed::Replay(id));
        }

        tx.execute(
            "INSERT INTO incoming_direct
                 (generation, chat, sender, recipient, remote_key, created_ms, body)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                generation,
                chat,
                peer.as_bytes(),
                local.as_bytes(),
                key.message.as_bytes(),
                event.created_ms(),
                event.body().as_str()
            ],
        )
        .map_err(unavailable)?;
        let seq = tx.last_insert_rowid();
        let id = LocalMessageId::new(seq).ok_or(CaptureError::Unavailable)?;
        tx.execute(
            "INSERT INTO incoming_recent(generation, chat, sender, recipient, latest, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(generation, chat) DO UPDATE SET latest = ?5, created_ms = ?6
             WHERE (incoming_recent.created_ms, incoming_recent.latest) < (?6, ?5)",
            params![
                generation,
                chat,
                peer.as_bytes(),
                local.as_bytes(),
                seq,
                event.created_ms()
            ],
        )
        .map_err(unavailable)?;
        tx.commit().map_err(unavailable)?;
        Ok(Committed::Stored(id))
    }

    fn read_current(&mut self, window: CurrentWindow) -> Result<ReceivedPage> {
        let route = window.route();
        let generation = self
            .validate(route.scope())
            .map_err(|_| CaptureError::StaleAuthority)?;
        self.ready().map_err(|_| CaptureError::Unavailable)?;
        let scope = route.scope();
        let chat = scope.chat.as_bytes();
        let peer = route.peer();
        let local = route.local();
        let tx = self.conn.transaction().map_err(unavailable)?;
        let bound: Option<bool> = tx
            .query_row(
                "SELECT peer = ?3 AND local = ?4 FROM incoming_direct_routes
                 WHERE generation = ?1 AND chat = ?2",
                params![generation, chat, peer.as_bytes(), local.as_bytes()],
                |row| row.get(0),
            )
            .optional()
            .map_err(unavailable)?;
        if bound == Some(false) || (window.requires_saved_route() && bound != Some(true)) {
            return Err(CaptureError::StaleAuthority);
        }
        let ceiling = if let Some(cursor) = window.cursor() {
            cursor.ceiling()
        } else {
            let seq: Option<i64> = tx
                .query_row(
                    "SELECT seq FROM incoming_direct
                     WHERE generation = ?1 AND chat = ?2 AND sender = ?3 AND recipient = ?4
                     ORDER BY seq DESC LIMIT 1",
                    params![generation, chat, peer.as_bytes(), local.as_bytes()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(unavailable)?;
            let Some(seq) = seq else {
                return Ok(ReceivedPage {
                    rows: vec![],
                    older: None,
                });
            };
            LocalMessageId::new(seq).ok_or(CaptureError::Unavailable)?
        };

        const NEWEST: &str = "SELECT seq, created_ms, body FROM incoming_direct
             WHERE generation = ?1 AND chat = ?2 AND sender = ?3 AND recipient = ?4 AND seq <= ?5
             ORDER BY created_ms DESC, seq DESC LIMIT ?6";
        const BEFORE: &str = "SELECT seq, created_ms, body FROM incoming_direct
             WHERE generation = ?1 AND chat = ?2 AND sender = ?3 AND recipient = ?4 AND seq <= ?5
               AND (created_ms, seq) < (?7, ?8)
             ORDER BY created_ms DESC, seq DESC LIMIT ?6";
        let limit = i64::try_from(PAGE + 1).map_err(|_| CaptureError::Unavailable)?;
        let mut stmt = tx
            .prepare(if window.cursor().is_some() {
                BEFORE
            } else {
                NEWEST
            })
            .map_err(unavailable)?;
        let mut rows = if let Some(cursor) = window.cursor() {
            let (created_ms, id) = cursor.before();
            stmt.query(params![
                generation,
                chat,
                peer.as_bytes(),
                local.as_bytes(),
                ceiling.get(),
                limit,
                created_ms,
                id.get()
            ])
            .map_err(unavailable)?
        } else {
            stmt.query(params![
                generation,
                chat,
                peer.as_bytes(),
                local.as_bytes(),
                ceiling.get(),
                limit
            ])
            .map_err(unavailable)?
        };
        let mut messages: Vec<ReceivedRow> = Vec::with_capacity(PAGE);
        let mut older = None;
        while let Some(row) = rows.next().map_err(unavailable)? {
            if messages.len() == PAGE {
                let edge = messages.last().ok_or(CaptureError::Unavailable)?;
                older = Some(
                    PageCursor::new(route, ceiling, edge.created_ms, edge.id)
                        .ok_or(CaptureError::Unavailable)?,
                );
                break;
            }
            let id = LocalMessageId::new(row.get(0).map_err(unavailable)?)
                .ok_or(CaptureError::Unavailable)?;
            let created_ms = row.get(1).map_err(unavailable)?;
            let body = DirectText::new(row.get(2).map_err(unavailable)?)
                .ok_or(CaptureError::Unavailable)?;
            messages.push(ReceivedRow {
                id,
                created_ms,
                body,
            });
        }
        messages.reverse();
        Ok(ReceivedPage {
            rows: messages,
            older,
        })
    }
}

fn unavailable(_: rusqlite::Error) -> CaptureError {
    CaptureError::Unavailable
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};

    use rusqlite::Connection;
    use wasabi_application::{
        inbound::{capture, read_current},
        outbox::OutboxStore,
        session::{LinkOwner, SessionGate},
    };
    use wasabi_domain::{
        inbound::{AuthorId, DirectRoute, OriginalKey, ReceivedDirectText, RemoteMessageId},
        outbox::{AccountId, ChatId, LinkGeneration, Scope},
    };

    use super::*;
    use crate::{SCHEMA as OUTBOX_SCHEMA, configure, connect};

    const KEY: [u8; 32] = [41; 32];

    fn route() -> DirectRoute {
        DirectRoute::new(
            Scope {
                account: AccountId::new([1; 16]).unwrap(),
                generation: LinkGeneration::new(2).unwrap(),
                chat: ChatId::new([3; 16]).unwrap(),
            },
            AuthorId::new([4; 16]).unwrap(),
            AuthorId::new([5; 16]).unwrap(),
        )
        .unwrap()
    }

    fn private() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    #[test]
    fn no_durable_result_if_timeline_projection_fails_after_inserting_the_message() {
        let dir = private();
        let route = route();
        let Scope {
            account,
            generation,
            ..
        } = route.scope();
        let owner = LinkOwner {
            account,
            generation,
        };
        let mut db =
            CipherStore::create(&dir.path().join("app.db"), &KEY, account, generation).unwrap();
        let mut gate = SessionGate::new(owner);
        gate.unlock();
        let ticket = gate.begin_reconnect().unwrap();
        assert!(gate.observe_authenticated(&ticket, owner));

        db.conn.execute_batch(
            "CREATE TEMP TRIGGER reject_incoming_projection BEFORE INSERT ON main.incoming_recent
               BEGIN SELECT RAISE(ABORT, 'project fixture fault'); END;"
        ).unwrap();
        let event = ReceivedDirectText::new_primary_ordinary(
            OriginalKey {
                scope: route.scope(),
                sender: route.peer(),
                recipient: route.local(),
                message: RemoteMessageId::new([8; 16]).unwrap(),
            },
            DirectText::new("private transaction failure".into()).unwrap(),
            10,
        )
        .unwrap();
        assert!(matches!(
            capture(&mut db, &gate, &ticket, route, event.clone()),
            Err(CaptureError::Unavailable)
        ));
        for table in [
            "incoming_direct_routes",
            "incoming_direct",
            "incoming_recent",
        ] {
            let count: i64 = db
                .conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0);
        }
        assert!(
            read_current(&mut db, &gate, &ticket, route, None)
                .unwrap()
                .rows
                .is_empty()
        );
        db.conn
            .execute_batch("DROP TRIGGER reject_incoming_projection")
            .unwrap();
        assert!(matches!(
            capture(&mut db, &gate, &ticket, route, event)
                .unwrap()
                .committed(),
            Committed::Stored(_)
        ));
    }

    fn install_v1(path: &Path, route: DirectRoute) -> (Connection, fs::File) {
        let (conn, lease) = connect(path, &KEY, true).unwrap();
        configure(&conn).unwrap();
        conn.execute_batch(OUTBOX_SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO profile(slot, account, generation) VALUES(1, ?1, ?2)",
            params![route.scope().account.as_bytes(), 2],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO drafts(generation, chat, revision, body) VALUES(2, ?1, 1, 'prior secure draft')",
            [route.scope().chat.as_bytes()],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        (conn, lease)
    }

    #[test]
    fn encrypted_v1_upgrade_and_schema_failure_are_atomic_and_never_replace_private_state() {
        let dir = private();
        let db = dir.path().join("app.db");
        let route = route();
        let (conn, lease) = install_v1(&db, route);
        // This table deliberately obstructs the final migration statement; its
        // presence must not make partially installed earlier tables usable.
        conn.execute_batch("CREATE TABLE incoming_recent(existing_fixture INTEGER) STRICT")
            .unwrap();
        drop(conn);
        drop(lease);
        assert!(matches!(
            CipherStore::open(&db, &KEY, route.scope().account),
            Err(wasabi_application::outbox::OutboxError::CannotOpen)
        ));
        let (conn, lease) = connect(&db, &KEY, false).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 1);
        let partial: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name IN ('incoming_direct_routes', 'incoming_direct')",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(partial, 0);
        conn.execute_batch("DROP TABLE incoming_recent").unwrap();
        drop(conn);
        drop(lease);
        let mut db = CipherStore::open(&db, &KEY, route.scope().account).unwrap();
        let version: i64 = db
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 2);
        db.recover_interrupted().unwrap();
        assert_eq!(
            db.snapshot(route.scope())
                .unwrap()
                .draft
                .unwrap()
                .body
                .unwrap()
                .as_str(),
            "prior secure draft"
        );
    }
}
