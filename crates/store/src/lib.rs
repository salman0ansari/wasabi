//! Per-account encrypted application storage for the greenfield outbox. This
//! does not open the SDK's protocol database or use the incumbent Studio schema.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::OnceLock,
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use wasabi_application::{
    outbox::{
        Bubble, DispatchClaim, Draft, EnqueueOutcome, OutboxError, OutboxStore, Result, Snapshot,
    },
    session::LinkOwner,
};
use wasabi_domain::{
    AccountId, ContentId, DirectText, DraftRevision, Enqueue, FixedDispatchKey, LinkGeneration,
    Observation, OperationId, ProvenRefusal, Scope, State,
};

const SCHEMA: &str = include_str!("outbox.sql");
mod desktop_draft;
mod inbound;
mod local_workspace;
mod saved_inbox;

const FORMAT: i64 = 2;
const FIRST_FORMAT: i64 = 1;
const PAGE: usize = 128;
const MAX_INT: u64 = i64::MAX as u64;
static CIPHER_LOG_POLICY: OnceLock<Result<()>> = OnceLock::new();

pub struct CipherStore {
    // The connection (including WAL cleanup) closes before the owner lease.
    conn: Connection,
    _lease: File,
    account: AccountId,
    generation: LinkGeneration,
    needs_recovery: bool,
}

impl CipherStore {
    /// Key belongs to the composition root and must be a high-entropy
    /// application-store key. No create-on-open or plaintext fallback.
    pub fn create(
        path: &Path,
        key: &[u8; 32],
        account: AccountId,
        generation: LinkGeneration,
    ) -> Result<Self> {
        let (mut conn, lease) = connect(path, key, true)?;
        configure(&conn)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        tx.execute_batch(SCHEMA).map_err(unavailable)?;
        tx.execute_batch(inbound::SCHEMA).map_err(unavailable)?;
        tx.execute(
            "INSERT INTO profile(slot, account, generation) VALUES (1, ?1, ?2)",
            params![account.as_bytes(), db_int(generation.get())],
        )
        .map_err(unavailable)?;
        tx.pragma_update(None, "user_version", FORMAT)
            .map_err(unavailable)?;
        tx.commit().map_err(unavailable)?;
        Ok(Self {
            conn,
            _lease: lease,
            account,
            generation,
            needs_recovery: false,
        })
    }

    /// Compatibility open for callers that do not yet hold a selected
    /// account and generation. New explicit vault unlock must use open_exact.
    pub fn open(path: &Path, key: &[u8; 32], account: AccountId) -> Result<Self> {
        let (conn, lease) = connect(path, key, false)?;
        let profile = read_open_profile(&conn, account, None)?;
        Self::finish_existing_open(conn, lease, account, profile)
    }

    /// Open the existing encrypted profile selected for this explicit vault
    /// action. Before the application applies its write configuration or
    /// migrates the schema, prove both account and generation on a keyed
    /// read-only connection. SQLite may still need WAL bookkeeping during
    /// that read. Keep the same validated app lease and recheck on the
    /// read-write connection before any application configuration/migration.
    /// Returning a store is not recovery or read authority.
    pub fn open_exact(path: &Path, key: &[u8; 32], expected: LinkOwner) -> Result<Self> {
        let lease = acquire_lease(path, key, false)?;
        let preflight = {
            check_selected_lease(path, &lease)?;
            let probe = keyed_connection(
                path,
                key,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )?;
            read_open_profile(&probe, expected.account, Some(expected.generation))?
        };
        check_selected_lease(path, &lease)?;
        let conn = keyed_connection(
            path,
            key,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        let profile = read_open_profile(&conn, expected.account, Some(expected.generation))?;
        check_selected_lease(path, &lease)?;
        if profile != preflight {
            return Err(OutboxError::CannotOpen);
        }
        Self::finish_existing_open(conn, lease, expected.account, profile)
    }

    fn finish_existing_open(
        mut conn: Connection,
        lease: File,
        account: AccountId,
        profile: OpenProfile,
    ) -> Result<Self> {
        configure(&conn)?;
        if profile.version == FIRST_FORMAT {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(cannot_open)?;
            tx.execute_batch(inbound::SCHEMA).map_err(cannot_open)?;
            tx.pragma_update(None, "user_version", FORMAT)
                .map_err(cannot_open)?;
            tx.commit().map_err(cannot_open)?;
        }
        Ok(Self {
            conn,
            _lease: lease,
            account,
            generation: profile.generation,
            needs_recovery: true,
        })
    }

    /// Store remembers the generation for local routing only; this is not
    /// evidence of an authenticated linked session.
    pub fn generation(&self) -> LinkGeneration {
        self.generation
    }

    fn validate(&self, scope: Scope) -> Result<i64> {
        if scope.account == self.account && scope.generation == self.generation {
            Ok(db_int(scope.generation.get()))
        } else {
            Err(OutboxError::StaleScope)
        }
    }

    fn ready(&self) -> Result<()> {
        if self.needs_recovery {
            Err(OutboxError::Unavailable)
        } else {
            Ok(())
        }
    }
}

impl OutboxStore for CipherStore {
    fn put_draft(
        &mut self,
        scope: Scope,
        expected: Option<DraftRevision>,
        body: DirectText,
    ) -> Result<DraftRevision> {
        let generation = self.validate(scope)?;
        let chat = scope.chat.as_bytes();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let current = read_draft(&tx, generation, chat)?;
        if current.as_ref().map(|draft| draft.revision) != expected {
            return Err(OutboxError::StaleDraft);
        }
        let revision = next_revision(expected)?;
        tx.execute(
            "INSERT INTO drafts(generation, chat, revision, body) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(generation, chat) DO UPDATE SET revision = ?3, body = ?4",
            params![generation, chat, db_int(revision.get()), body.as_str()],
        )
        .map_err(unavailable)?;
        tx.commit().map_err(unavailable)?;
        Ok(revision)
    }

    fn enqueue(&mut self, intent: Enqueue) -> Result<EnqueueOutcome> {
        let generation = self.validate(intent.scope)?;
        let chat = intent.scope.chat.as_bytes();
        let operation = intent.operation.as_bytes();
        let draft_revision = intent.draft_revision.map(|revision| db_int(revision.get()));
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let previous = tx
            .query_row(
                "SELECT b.generation, b.chat, b.body, b.draft_revision, o.state, o.refusal
                   FROM bubbles b JOIN outbox o ON o.operation = b.operation
                  WHERE b.operation = ?1",
                [operation],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(unavailable)?;
        if let Some((old_generation, old_chat, old_body, old_draft_revision, state, refusal)) =
            previous
        {
            if old_generation != generation
                || old_chat != chat
                || old_body != intent.body.as_str()
                || old_draft_revision != draft_revision
            {
                return Err(OutboxError::Conflict);
            }
            return Ok(EnqueueOutcome {
                state: decode_state(state, refusal)?,
                inserted: false,
                draft_cleared: false,
            });
        }

        tx.execute(
            "INSERT INTO bubbles(generation, chat, operation, body, draft_revision)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                generation,
                chat,
                operation,
                intent.body.as_str(),
                draft_revision
            ],
        )
        .map_err(unavailable)?;
        let sequence = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO outbox(generation, chat, operation, bubble_seq, state) VALUES (?1, ?2, ?3, ?4, 0)",
            params![generation, chat, operation, sequence],
        )
        .map_err(unavailable)?;
        tx.execute(
            "INSERT INTO chat_summary(generation, chat, last_bubble) VALUES (?1, ?2, ?3)
             ON CONFLICT(generation, chat) DO UPDATE SET last_bubble = ?3",
            params![generation, chat, sequence],
        )
        .map_err(unavailable)?;

        let mut draft_cleared = false;
        if let Some(revision) = intent.draft_revision
            && read_draft(&tx, generation, chat)?.is_some_and(|draft| {
                draft.revision == revision && draft.body.as_ref() == Some(&intent.body)
            })
        {
            // Keep the next, empty revision as a tombstone. Otherwise a stale
            // revision could match an unrelated draft re-created after clearing.
            let next = next_revision(Some(revision))?;
            tx.execute(
                "UPDATE drafts SET body = NULL, revision = ?1 WHERE generation = ?2 AND chat = ?3",
                params![db_int(next.get()), generation, chat],
            )
            .map_err(unavailable)?;
            draft_cleared = true;
        }
        tx.commit().map_err(unavailable)?;
        Ok(EnqueueOutcome {
            state: State::Queued,
            inserted: true,
            draft_cleared,
        })
    }

    fn claim_next(&mut self, scope: Scope, content: ContentId) -> Result<Option<DispatchClaim>> {
        let generation = self.validate(scope)?;
        self.ready()?;
        let chat = scope.chat.as_bytes();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let in_flight: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM outbox
                 WHERE generation = ?1 AND chat = ?2 AND state IN (1, 2))",
                params![generation, chat],
                |row| row.get(0),
            )
            .map_err(unavailable)?;
        if in_flight {
            return Ok(None);
        }
        let pending = tx
            .query_row(
                "SELECT o.operation, b.body FROM outbox o
                   JOIN bubbles b ON b.seq = o.bubble_seq
                  WHERE o.generation = ?1 AND o.chat = ?2 AND o.state = 0
                  ORDER BY o.bubble_seq LIMIT 1",
                params![generation, chat],
                |row| Ok((row.get::<_, [u8; 16]>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(unavailable)?;
        let Some((operation, body)) = pending else {
            return Ok(None);
        };
        let operation = OperationId::new(operation).ok_or(OutboxError::Unavailable)?;
        let body = DirectText::new(body).ok_or(OutboxError::Unavailable)?;
        let content_taken: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM outbox WHERE content = ?1)",
                [content.as_bytes()],
                |row| row.get(0),
            )
            .map_err(unavailable)?;
        if content_taken {
            return Err(OutboxError::Conflict);
        }
        let changed = tx
            .execute(
                "UPDATE outbox SET state = 1, content = ?1 WHERE operation = ?2 AND state = 0",
                params![content.as_bytes(), operation.as_bytes()],
            )
            .map_err(unavailable)?;
        if changed != 1 {
            return Err(OutboxError::Conflict);
        }
        tx.commit().map_err(unavailable)?;
        Ok(Some(DispatchClaim {
            key: FixedDispatchKey {
                scope,
                operation,
                content,
            },
            body,
        }))
    }

    fn observe(&mut self, key: FixedDispatchKey, observation: Observation) -> Result<State> {
        let generation = self.validate(key.scope)?;
        self.ready()?;
        let where_key = params![
            generation,
            key.scope.chat.as_bytes(),
            key.operation.as_bytes(),
            key.content.as_bytes()
        ];
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let (state, refusal): (i64, Option<i64>) = tx
            .query_row(
                "SELECT state, refusal FROM outbox
                 WHERE generation = ?1 AND chat = ?2 AND operation = ?3 AND content = ?4",
                where_key,
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(unavailable)?
            .ok_or(OutboxError::Conflict)?;
        let current = decode_state(state, refusal)?;
        let next = current
            .observe(observation)
            .map_err(|_| OutboxError::Conflict)?;
        if next != current {
            let (state, refusal) = encode_state(next);
            let changed = tx
                .execute(
                    "UPDATE outbox SET state = ?1, refusal = ?2
                      WHERE generation = ?3 AND chat = ?4 AND operation = ?5 AND content = ?6",
                    params![
                        state,
                        refusal,
                        generation,
                        key.scope.chat.as_bytes(),
                        key.operation.as_bytes(),
                        key.content.as_bytes()
                    ],
                )
                .map_err(unavailable)?;
            if changed != 1 {
                return Err(OutboxError::Conflict);
            }
        }
        tx.commit().map_err(unavailable)?;
        Ok(next)
    }

    fn cancel(&mut self, scope: Scope, operation: OperationId) -> Result<()> {
        let generation = self.validate(scope)?;
        let changed = self
            .conn
            .execute(
                "UPDATE outbox SET state = 6
                 WHERE generation = ?1 AND chat = ?2 AND operation = ?3 AND state = 0",
                params![generation, scope.chat.as_bytes(), operation.as_bytes()],
            )
            .map_err(unavailable)?;
        if changed == 1 {
            Ok(())
        } else {
            Err(OutboxError::NotCancellable)
        }
    }

    fn recover_interrupted(&mut self) -> Result<usize> {
        if !self.needs_recovery {
            return Ok(0);
        }
        let changed = self
            .conn
            .execute("UPDATE outbox SET state = 5 WHERE state IN (1, 2)", [])
            .map_err(unavailable)?;
        self.needs_recovery = false;
        Ok(changed)
    }

    fn snapshot(&mut self, scope: Scope) -> Result<Snapshot> {
        let generation = self.validate(scope)?;
        self.ready()?;
        let chat = scope.chat.as_bytes();
        let tx = self.conn.transaction().map_err(unavailable)?;
        let draft = read_draft(&tx, generation, chat)?;
        let mut stmt = tx
            .prepare(
                "SELECT b.operation, b.body, o.state, o.refusal FROM bubbles b
                   JOIN outbox o ON b.operation = o.operation
                  WHERE b.generation = ?1 AND b.chat = ?2 ORDER BY b.seq DESC LIMIT ?3",
            )
            .map_err(unavailable)?;
        let limit = i64::try_from(PAGE + 1).map_err(|_| OutboxError::Unavailable)?;
        let mut rows = stmt
            .query(params![generation, chat, limit])
            .map_err(unavailable)?;
        let mut messages = Vec::with_capacity(PAGE);
        let mut has_older = false;
        while let Some(row) = rows.next().map_err(unavailable)? {
            if messages.len() == PAGE {
                has_older = true;
                break;
            }
            let operation = OperationId::new(row.get(0).map_err(unavailable)?)
                .ok_or(OutboxError::Unavailable)?;
            let body = DirectText::new(row.get(1).map_err(unavailable)?)
                .ok_or(OutboxError::Unavailable)?;
            let state = decode_state(
                row.get(2).map_err(unavailable)?,
                row.get(3).map_err(unavailable)?,
            )?;
            messages.push(Bubble {
                operation,
                body,
                state,
            });
        }
        messages.reverse();
        Ok(Snapshot {
            draft,
            messages,
            has_older,
        })
    }
}

#[derive(PartialEq, Eq)]
struct OpenProfile {
    version: i64,
    generation: LinkGeneration,
}

fn read_open_profile(
    conn: &Connection,
    account: AccountId,
    expected_generation: Option<LinkGeneration>,
) -> Result<OpenProfile> {
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(cannot_open)?;
    if !(FIRST_FORMAT..=FORMAT).contains(&version) {
        return Err(OutboxError::CannotOpen);
    }
    let (owner, raw_generation): (Vec<u8>, i64) = conn
        .query_row(
            "SELECT account, generation FROM profile WHERE slot = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(cannot_open)?;
    let generation = u64::try_from(raw_generation)
        .ok()
        .and_then(LinkGeneration::new)
        .ok_or(OutboxError::CannotOpen)?;
    if owner != account.as_bytes() || expected_generation.is_some_and(|value| value != generation) {
        return Err(OutboxError::CannotOpen);
    }
    Ok(OpenProfile {
        version,
        generation,
    })
}

fn connect(path: &Path, key: &[u8; 32], create: bool) -> Result<(Connection, File)> {
    let lease = acquire_lease(path, key, create)?;
    let conn = keyed_connection(path, key, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    Ok((conn, lease))
}

fn acquire_lease(path: &Path, key: &[u8; 32], create: bool) -> Result<File> {
    if *key == [0; 32] || !path.is_absolute() {
        return Err(OutboxError::CannotOpen);
    }
    let parent = path.parent().ok_or(OutboxError::CannotOpen)?;
    let directory = fs::symlink_metadata(parent).map_err(|_| OutboxError::CannotOpen)?;
    if !directory.is_dir() || directory.permissions().mode() & 0o077 != 0 {
        return Err(OutboxError::CannotOpen);
    }
    if !create {
        let meta = fs::symlink_metadata(path).map_err(|_| OutboxError::CannotOpen)?;
        if !meta.is_file() || meta.nlink() != 1 || meta.permissions().mode() & 0o077 != 0 {
            return Err(OutboxError::CannotOpen);
        }
    }
    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(create)
        .mode(0o600)
        .open(path)
        .map_err(|error| {
            if create && error.kind() == std::io::ErrorKind::AlreadyExists {
                OutboxError::Busy
            } else {
                OutboxError::CannotOpen
            }
        })?;
    match lease.try_lock() {
        Ok(()) => (),
        Err(TryLockError::WouldBlock) => return Err(OutboxError::Busy),
        Err(TryLockError::Error(_)) => return Err(OutboxError::CannotOpen),
    }
    Ok(lease)
}

fn check_selected_lease(path: &Path, lease: &File) -> Result<()> {
    let current = fs::symlink_metadata(path).map_err(|_| OutboxError::CannotOpen)?;
    let held = lease.metadata().map_err(|_| OutboxError::CannotOpen)?;
    if !current.is_file()
        || current.nlink() != 1
        || current.permissions().mode() & 0o077 != 0
        || current.dev() != held.dev()
        || current.ino() != held.ino()
    {
        return Err(OutboxError::CannotOpen);
    }
    Ok(())
}

fn keyed_connection(path: &Path, key: &[u8; 32], flags: OpenFlags) -> Result<Connection> {
    let conn = Connection::open_with_flags(path, flags).map_err(cannot_open)?;
    // Do not construct a SQL string with key bytes. Set the key on every
    // connection before touching title, version, schema or any application row.
    conn.key(None::<&str>, key, false).map_err(cannot_open)?;
    let cipher: String = conn
        .pragma_query_value(None, "cipher_version", |row| row.get(0))
        .map_err(cannot_open)?;
    if cipher.is_empty() {
        return Err(OutboxError::CannotOpen);
    }
    // This is a process-wide SQLCipher setting. Any eventual protocol-side
    // linkage must share the disabled native logging policy, not re-enable it.
    (*CIPHER_LOG_POLICY.get_or_init(|| {
        let level: String = conn
            .query_row("PRAGMA cipher_log_level=NONE", [], |row| row.get(0))
            .map_err(cannot_open)?;
        if level.eq_ignore_ascii_case("none") {
            Ok(())
        } else {
            Err(OutboxError::CannotOpen)
        }
    }))?;
    conn.execute_batch(
        "PRAGMA cipher_memory_security=ON;
         PRAGMA temp_store=MEMORY;
         PRAGMA trusted_schema=OFF;
         PRAGMA foreign_keys=ON;",
    )
    .map_err(cannot_open)?;
    Ok(conn)
}

fn configure(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_millis(250))
        .map_err(cannot_open)?;
    let mode: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .map_err(cannot_open)?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(OutboxError::CannotOpen);
    }
    conn.pragma_update(None, "synchronous", "FULL")
        .map_err(cannot_open)?;
    // Temporarily probe the built-in FTS5 module with no stored text, so an
    // accidental native linkage that omits it fails M0 qualification up front.
    conn.execute_batch(
        "CREATE VIRTUAL TABLE temp.wasabi_fts_probe USING fts5(body);
                        DROP TABLE temp.wasabi_fts_probe;",
    )
    .map_err(cannot_open)?;
    Ok(())
}

fn read_draft(conn: &Connection, generation: i64, chat: &[u8; 16]) -> Result<Option<Draft>> {
    let row = conn
        .query_row(
            "SELECT revision, body FROM drafts WHERE generation = ?1 AND chat = ?2",
            params![generation, chat],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .map_err(unavailable)?;
    row.map(|(revision, body)| {
        let revision = u64::try_from(revision)
            .ok()
            .and_then(DraftRevision::new)
            .ok_or(OutboxError::Unavailable)?;
        let body = body
            .map(|body| DirectText::new(body).ok_or(OutboxError::Unavailable))
            .transpose()?;
        Ok(Draft { revision, body })
    })
    .transpose()
}

fn next_revision(previous: Option<DraftRevision>) -> Result<DraftRevision> {
    let value = previous.map_or(0, DraftRevision::get);
    if value == MAX_INT {
        Err(OutboxError::Unavailable)
    } else {
        DraftRevision::new(value + 1).ok_or(OutboxError::Unavailable)
    }
}

fn db_int(value: u64) -> i64 {
    // Private conversion for LinkGeneration and DraftRevision values only.
    i64::try_from(value).expect("domain counter fits SQLite INTEGER")
}

fn encode_state(state: State) -> (i64, Option<i64>) {
    match state {
        State::Queued => (0, None),
        State::Dispatching => (1, None),
        State::AwaitingEvidence => (2, None),
        State::Confirmed => (3, None),
        State::Failed(reason) => (
            4,
            Some(match reason {
                ProvenRefusal::AuthorityLost => 1,
                ProvenRefusal::TargetRefused => 2,
                ProvenRefusal::PreHandoffUnavailable => 3,
            }),
        ),
        State::Unknown => (5, None),
        State::Cancelled => (6, None),
    }
}

fn decode_state(state: i64, refusal: Option<i64>) -> Result<State> {
    match (state, refusal) {
        (0, None) => Ok(State::Queued),
        (1, None) => Ok(State::Dispatching),
        (2, None) => Ok(State::AwaitingEvidence),
        (3, None) => Ok(State::Confirmed),
        (4, Some(1)) => Ok(State::Failed(ProvenRefusal::AuthorityLost)),
        (4, Some(2)) => Ok(State::Failed(ProvenRefusal::TargetRefused)),
        (4, Some(3)) => Ok(State::Failed(ProvenRefusal::PreHandoffUnavailable)),
        (5, None) => Ok(State::Unknown),
        (6, None) => Ok(State::Cancelled),
        _ => Err(OutboxError::Unavailable),
    }
}

// Store/sqlite diagnostics can contain paths, SQL or input and are not user
// facing. Preserve only a bounded error class at the application seam.
fn unavailable(_: rusqlite::Error) -> OutboxError {
    OutboxError::Unavailable
}

fn cannot_open(_: rusqlite::Error) -> OutboxError {
    OutboxError::CannotOpen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope {
            account: AccountId::new([1; 16]).unwrap(),
            generation: LinkGeneration::new(1).unwrap(),
            chat: wasabi_domain::ChatId::new([2; 16]).unwrap(),
        }
    }

    #[test]
    fn failed_summary_write_rolls_back_bubble_intent_and_preserves_draft() {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let scope = scope();
        let mut db = CipherStore::create(
            &directory.path().join("local.db"),
            &[7; 32],
            scope.account,
            scope.generation,
        )
        .unwrap();
        let body = DirectText::new("synthetic rollback canary".into()).unwrap();
        let revision = db.put_draft(scope, None, body.clone()).unwrap();
        db.conn
            .execute_batch(
                "CREATE TEMP TRIGGER reject_summary BEFORE INSERT ON main.chat_summary
                    BEGIN SELECT RAISE(ABORT, 'fault injection: summary write'); END;",
            )
            .unwrap();
        let intent = Enqueue {
            scope,
            operation: OperationId::new([8; 16]).unwrap(),
            body: body.clone(),
            draft_revision: Some(revision),
        };
        assert_eq!(db.enqueue(intent.clone()), Err(OutboxError::Unavailable));
        for table in ["bubbles", "outbox", "chat_summary"] {
            let count: i64 = db
                .conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0);
        }
        let snapshot = db.snapshot(scope).unwrap();
        assert_eq!(snapshot.draft.unwrap().body, Some(body));
        assert!(snapshot.messages.is_empty());
        db.conn
            .execute_batch("DROP TRIGGER reject_summary")
            .unwrap();
        assert!(db.enqueue(intent).unwrap().draft_cleared);
    }
}
