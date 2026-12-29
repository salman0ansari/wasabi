//! The database file: its schema, and bringing an older one up to date.
use super::*;

pub(super) const MIGRATIONS: &[&str] = &[
    // 1: initial schema
    "
    CREATE TABLE chats (
        jid       TEXT PRIMARY KEY,
        name      TEXT,
        last_ts   INTEGER NOT NULL DEFAULT 0,
        unread    INTEGER NOT NULL DEFAULT 0,
        pinned    INTEGER NOT NULL DEFAULT 0,
        archived  INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE contacts (
        jid        TEXT PRIMARY KEY,
        full_name  TEXT,
        push_name  TEXT
    );
    -- Two identities (phone number and linked id) can name the same person.
    -- Only the SDK's mapping evidence creates an alias.
    CREATE TABLE aliases (
        alias      TEXT PRIMARY KEY,
        canonical  TEXT NOT NULL
    );
    CREATE TABLE messages (
        row        INTEGER PRIMARY KEY,
        chat_jid   TEXT NOT NULL,
        sender_jid TEXT NOT NULL,
        msg_id     TEXT NOT NULL,
        from_me    INTEGER NOT NULL,
        ts         INTEGER NOT NULL,
        kind       TEXT NOT NULL,
        body       TEXT,
        edited     INTEGER NOT NULL DEFAULT 0,
        status     INTEGER NOT NULL DEFAULT 1,
        UNIQUE (chat_jid, sender_jid, msg_id)
    );
    CREATE INDEX messages_by_chat ON messages (chat_jid, ts, row);
    -- A revoke can arrive before the message it deletes. Remember it so the
    -- message can never appear with its content later.
    CREATE TABLE tombstones (
        chat_jid   TEXT NOT NULL,
        sender_jid TEXT NOT NULL,
        msg_id     TEXT NOT NULL,
        PRIMARY KEY (chat_jid, sender_jid, msg_id)
    );
    ",
    // 2: keep each message's original encoded form, needed to download media
    // and to read message types wasabi learns to support later.
    "ALTER TABLE messages ADD COLUMN raw BLOB;",
    // 3: messages written here and not yet confirmed by the server.
    // attempted = 1 once a send has been handed to WhatsApp.
    "
    CREATE TABLE outbox (
        row       INTEGER PRIMARY KEY REFERENCES messages(row) ON DELETE CASCADE,
        attempted INTEGER NOT NULL DEFAULT 0
    );
    ",
    // 4: muted until this time (unix ms); -1 = always, 0 = not muted.
    "ALTER TABLE chats ADD COLUMN muted_until INTEGER NOT NULL DEFAULT 0;",
    // 5: small facts about the account, like one-time jobs already done.
    "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    // 6: replies keep what they quote, so the quote shows even when the
    // original isn't loaded (or was never synced).
    "
    ALTER TABLE messages ADD COLUMN reply_id TEXT;
    ALTER TABLE messages ADD COLUMN reply_sender TEXT;
    ALTER TABLE messages ADD COLUMN reply_preview TEXT;
    ",
    // 7: one reaction per person per message. A removed reaction stays as
    // an empty emoji, so an older event arriving late can't bring it back.
    "
    CREATE TABLE reactions (
        chat_jid TEXT NOT NULL,
        msg_id   TEXT NOT NULL,
        reactor  TEXT NOT NULL,
        emoji    TEXT NOT NULL,
        ts       INTEGER NOT NULL,
        PRIMARY KEY (chat_jid, msg_id, reactor)
    ) WITHOUT ROWID;
    ",
    // 8: messages deleted for me. Remembered so a later sync can't bring
    // them back.
    "
    CREATE TABLE hidden (
        chat_jid   TEXT NOT NULL,
        sender_jid TEXT NOT NULL,
        msg_id     TEXT NOT NULL,
        PRIMARY KEY (chat_jid, sender_jid, msg_id)
    ) WITHOUT ROWID;
    ",
    // 9: full-text search over message text, kept in step by triggers.
    "
    CREATE VIRTUAL TABLE messages_fts USING fts5(
        body, content = 'messages', content_rowid = 'row',
        tokenize = 'unicode61 remove_diacritics 2'
    );
    CREATE TRIGGER messages_fts_insert AFTER INSERT ON messages BEGIN
        INSERT INTO messages_fts (rowid, body) VALUES (new.row, new.body);
    END;
    CREATE TRIGGER messages_fts_delete AFTER DELETE ON messages BEGIN
        INSERT INTO messages_fts (messages_fts, rowid, body) VALUES ('delete', old.row, old.body);
    END;
    CREATE TRIGGER messages_fts_update AFTER UPDATE OF body ON messages BEGIN
        INSERT INTO messages_fts (messages_fts, rowid, body) VALUES ('delete', old.row, old.body);
        INSERT INTO messages_fts (rowid, body) VALUES (new.row, new.body);
    END;
    INSERT INTO messages_fts (messages_fts) VALUES ('rebuild');
    ",
    // 10: unsent text per chat.
    "ALTER TABLE chats ADD COLUMN draft TEXT;",
    // 11: forwarded messages, ours and others'.
    "ALTER TABLE messages ADD COLUMN forwarded INTEGER NOT NULL DEFAULT 0;",
    // 12: original media, evicted in order of last use. Deleting a message
    // also deletes its download, even if the message stays as a placeholder.
    "
    CREATE TABLE media_cache (
        row INTEGER PRIMARY KEY REFERENCES messages(row) ON DELETE CASCADE,
        used INTEGER NOT NULL,
        data BLOB NOT NULL
    );
    CREATE INDEX media_by_use ON media_cache(used, length(data));
    CREATE TRIGGER forget_media AFTER UPDATE OF kind ON messages
    WHEN new.kind != old.kind BEGIN
        DELETE FROM media_cache WHERE row = old.row;
    END;
    ",
    // 13: queued uploads must survive cache eviction and app restarts.
    "
    CREATE TABLE uploads (
        row INTEGER PRIMARY KEY REFERENCES messages(row) ON DELETE CASCADE,
        data BLOB NOT NULL
    );
    CREATE TRIGGER forget_upload AFTER UPDATE OF kind ON messages
    WHEN new.kind = 'deleted' BEGIN
        DELETE FROM uploads WHERE row=old.row;
        DELETE FROM outbox WHERE row=old.row;
    END;
    ",
    // 14: group members, as last fetched, for mentions.
    "
    CREATE TABLE members (
        chat_jid TEXT NOT NULL,
        jid TEXT NOT NULL,
        PRIMARY KEY (chat_jid, jid)
    ) WITHOUT ROWID;
    ",
    // 15: which members are admins.
    "ALTER TABLE members ADD COLUMN admin INTEGER NOT NULL DEFAULT 0;",
    // 16: what a group says about itself, as last fetched.
    "
    CREATE TABLE groups (
        chat_jid TEXT PRIMARY KEY,
        description TEXT,
        created INTEGER,
        creator TEXT
    ) WITHOUT ROWID;
    ",
    // 17: polls: their options, votes as option numbers, and votes that
    // still need decrypting.
    "
    CREATE TABLE poll_options (
        chat_jid TEXT NOT NULL,
        poll_id TEXT NOT NULL,
        ix INTEGER NOT NULL,
        name TEXT NOT NULL,
        PRIMARY KEY (chat_jid, poll_id, ix)
    ) WITHOUT ROWID;
    CREATE TABLE poll_votes (
        chat_jid TEXT NOT NULL,
        poll_id TEXT NOT NULL,
        voter TEXT NOT NULL,
        ts INTEGER NOT NULL,
        choices TEXT NOT NULL,
        PRIMARY KEY (chat_jid, poll_id, voter)
    ) WITHOUT ROWID;
    CREATE TABLE poll_pending (
        chat_jid TEXT NOT NULL,
        poll_id TEXT NOT NULL,
        voter TEXT NOT NULL,
        ts INTEGER NOT NULL,
        payload BLOB NOT NULL,
        iv BLOB NOT NULL,
        PRIMARY KEY (chat_jid, poll_id, voter, ts)
    ) WITHOUT ROWID;
    ",
    // 18: how many options a poll lets each voter choose; 0 for any.
    "
    CREATE TABLE polls (
        chat_jid TEXT NOT NULL,
        poll_id TEXT NOT NULL,
        selectable INTEGER NOT NULL,
        PRIMARY KEY (chat_jid, poll_id)
    ) WITHOUT ROWID;
    ",
    // 19: each member's receipts for our own group messages.
    "
    CREATE TABLE receipts (
        chat_jid TEXT NOT NULL,
        msg_id TEXT NOT NULL,
        member TEXT NOT NULL,
        delivered INTEGER,
        read INTEGER,
        played INTEGER,
        PRIMARY KEY (chat_jid, msg_id, member)
    ) WITHOUT ROWID;
    ",
    // 20: what plugins asked about showing a message.
    "
    CREATE TABLE plugin_shown (
        chat_jid TEXT NOT NULL,
        sender_jid TEXT NOT NULL,
        msg_id TEXT NOT NULL,
        plugin TEXT NOT NULL,
        hide INTEGER NOT NULL DEFAULT 0,
        replace TEXT,
        note TEXT,
        PRIMARY KEY (chat_jid, sender_jid, msg_id, plugin)
    ) WITHOUT ROWID;
    ",    // 21: a counter per chat that moves whenever anything shown in its
    // messages changes, so an open chat only reloads when it has to. "*"
    // moves when contact names change, which show in every chat.
    "
    CREATE TABLE thread_versions (
        chat_jid TEXT PRIMARY KEY,
        v INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE TRIGGER messages_ins_version AFTER INSERT ON messages BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER messages_upd_version AFTER UPDATE ON messages BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
        INSERT INTO thread_versions SELECT OLD.chat_jid, 1 WHERE OLD.chat_jid IS NOT NEW.chat_jid
            ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER messages_del_version AFTER DELETE ON messages BEGIN
        INSERT INTO thread_versions VALUES (OLD.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER reactions_ins_version AFTER INSERT ON reactions BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER reactions_upd_version AFTER UPDATE ON reactions BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
        INSERT INTO thread_versions SELECT OLD.chat_jid, 1 WHERE OLD.chat_jid IS NOT NEW.chat_jid
            ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER reactions_del_version AFTER DELETE ON reactions BEGIN
        INSERT INTO thread_versions VALUES (OLD.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER polls_ins_version AFTER INSERT ON polls BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER polls_upd_version AFTER UPDATE ON polls BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
        INSERT INTO thread_versions SELECT OLD.chat_jid, 1 WHERE OLD.chat_jid IS NOT NEW.chat_jid
            ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER polls_del_version AFTER DELETE ON polls BEGIN
        INSERT INTO thread_versions VALUES (OLD.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER poll_options_ins_version AFTER INSERT ON poll_options BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER poll_options_upd_version AFTER UPDATE ON poll_options BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
        INSERT INTO thread_versions SELECT OLD.chat_jid, 1 WHERE OLD.chat_jid IS NOT NEW.chat_jid
            ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER poll_options_del_version AFTER DELETE ON poll_options BEGIN
        INSERT INTO thread_versions VALUES (OLD.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER poll_votes_ins_version AFTER INSERT ON poll_votes BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER poll_votes_upd_version AFTER UPDATE ON poll_votes BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
        INSERT INTO thread_versions SELECT OLD.chat_jid, 1 WHERE OLD.chat_jid IS NOT NEW.chat_jid
            ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER poll_votes_del_version AFTER DELETE ON poll_votes BEGIN
        INSERT INTO thread_versions VALUES (OLD.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER plugin_shown_ins_version AFTER INSERT ON plugin_shown BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER plugin_shown_upd_version AFTER UPDATE ON plugin_shown BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
        INSERT INTO thread_versions SELECT OLD.chat_jid, 1 WHERE OLD.chat_jid IS NOT NEW.chat_jid
            ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER plugin_shown_del_version AFTER DELETE ON plugin_shown BEGIN
        INSERT INTO thread_versions VALUES (OLD.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER contacts_ins_version AFTER INSERT ON contacts BEGIN
        INSERT INTO thread_versions VALUES ('*', 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER contacts_upd_version AFTER UPDATE ON contacts BEGIN
        INSERT INTO thread_versions VALUES ('*', 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER contacts_del_version AFTER DELETE ON contacts BEGIN
        INSERT INTO thread_versions VALUES ('*', 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER aliases_ins_version AFTER INSERT ON aliases BEGIN
        INSERT INTO thread_versions VALUES ('*', 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER aliases_upd_version AFTER UPDATE ON aliases BEGIN
        INSERT INTO thread_versions VALUES ('*', 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER aliases_del_version AFTER DELETE ON aliases BEGIN
        INSERT INTO thread_versions VALUES ('*', 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    ",
    // 22: starred messages, and messages pinned in their chat until a time.
    // Keyed like reactions, by chat and message id, so a star or pin that
    // syncs before its message still applies once the message arrives.
    "
    CREATE TABLE stars (
        chat_jid TEXT NOT NULL,
        msg_id TEXT NOT NULL,
        PRIMARY KEY (chat_jid, msg_id)
    ) WITHOUT ROWID;
    CREATE TABLE pins (
        chat_jid TEXT NOT NULL,
        msg_id TEXT NOT NULL,
        ts INTEGER NOT NULL,
        until INTEGER NOT NULL,
        PRIMARY KEY (chat_jid, msg_id)
    ) WITHOUT ROWID;
    CREATE TRIGGER stars_ins_version AFTER INSERT ON stars BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER stars_del_version AFTER DELETE ON stars BEGIN
        INSERT INTO thread_versions VALUES (OLD.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER pins_ins_version AFTER INSERT ON pins BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER pins_upd_version AFTER UPDATE ON pins BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    CREATE TRIGGER pins_del_version AFTER DELETE ON pins BEGIN
        INSERT INTO thread_versions VALUES (OLD.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    ",
    // 23: a cleared or deleted chat drops messages up to this time (unix
    // seconds), so a later sync can't bring them back.
    "ALTER TABLE chats ADD COLUMN cleared_ts INTEGER NOT NULL DEFAULT 0;",
    // 24: how far a chat has been read, here or on another device, so a read
    // holds whichever order it and its messages arrive in. `read_upto` is a
    // message time, `read_at` when that reading happened, and `marked_at`
    // when it was marked unread by hand (0: it isn't).
    "
    ALTER TABLE chats ADD COLUMN read_upto INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE chats ADD COLUMN read_at INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE chats ADD COLUMN marked_at INTEGER NOT NULL DEFAULT 0;
    ",
    // 25: `hd` is the HD copy of a photo or video, as WhatsApp sent it, and
    // media_cache.hd whether that's the one downloaded. `twin_of` is set on
    // a copy that came before the message it belongs to. Pairs saved before
    // this are joined once, in `migrate`.
    "
    ALTER TABLE messages ADD COLUMN twin_of TEXT;
    ALTER TABLE messages ADD COLUMN hd BLOB;
    ALTER TABLE media_cache ADD COLUMN hd INTEGER NOT NULL DEFAULT 0;
    CREATE TRIGGER forget_hd AFTER UPDATE OF kind ON messages
    WHEN new.kind IN ('deleted', 'view_once') AND new.hd IS NOT NULL BEGIN
        UPDATE messages SET hd = NULL WHERE row = new.row;
    END;
    CREATE INDEX messages_waiting ON messages (chat_jid, sender_jid, twin_of)
        WHERE twin_of IS NOT NULL;
    ",
    // 26: when a contact's security code changed, for the line in their
    // chat. Apart from messages, so it never counts as one.
    "
    CREATE TABLE security_changes (
        chat_jid TEXT NOT NULL,
        ts INTEGER NOT NULL
    );
    CREATE INDEX security_changes_chat ON security_changes (chat_jid, ts);
    CREATE TRIGGER security_changes_ins_version AFTER INSERT ON security_changes BEGIN
        INSERT INTO thread_versions VALUES (NEW.chat_jid, 1) ON CONFLICT(chat_jid) DO UPDATE SET v = v + 1;
    END;
    ",
    // 27: the group a private reply quotes from; null for a reply to its own
    // chat.
    "ALTER TABLE messages ADD COLUMN reply_chat TEXT;",
    // 28: ways to find messages without reading all of them: by id in a chat
    // (receipts, polls, stars), by sender (our own by id, and everything of
    // someone's when a linked id turns out to be theirs), and the few that
    // are stickers or polls.
    "
    CREATE INDEX messages_by_id ON messages (chat_jid, msg_id);
    CREATE INDEX messages_by_sender ON messages (sender_jid, msg_id);
    CREATE INDEX messages_stickers ON messages (ts, row) WHERE kind = 'sticker';
    CREATE INDEX messages_polls ON messages (chat_jid, msg_id) WHERE kind = 'poll';
    CREATE INDEX aliases_by_canonical ON aliases (canonical);
    ",
    // 29: rows after `after` are not in the search index yet, see
    // `Store::import`. There is only ever a row here inside its transaction.
    "
    CREATE TABLE fts_held (after INTEGER NOT NULL);
    DROP TRIGGER messages_fts_insert;
    DROP TRIGGER messages_fts_delete;
    DROP TRIGGER messages_fts_update;
    CREATE TRIGGER messages_fts_insert AFTER INSERT ON messages
    WHEN NOT EXISTS (SELECT 1 FROM fts_held WHERE new.row > after) BEGIN
        INSERT INTO messages_fts (rowid, body) VALUES (new.row, new.body);
    END;
    CREATE TRIGGER messages_fts_delete AFTER DELETE ON messages
    WHEN NOT EXISTS (SELECT 1 FROM fts_held WHERE old.row > after) BEGIN
        INSERT INTO messages_fts (messages_fts, rowid, body) VALUES ('delete', old.row, old.body);
    END;
    CREATE TRIGGER messages_fts_update AFTER UPDATE OF body ON messages
    WHEN NOT EXISTS (SELECT 1 FROM fts_held WHERE old.row > after) BEGIN
        INSERT INTO messages_fts (messages_fts, rowid, body) VALUES ('delete', old.row, old.body);
        INSERT INTO messages_fts (rowid, body) VALUES (new.row, new.body);
    END;
    ",
    // 30: a chat's own background, by the label of its colour.
    "ALTER TABLE chats ADD COLUMN background TEXT;",
    // 31: track bytes in the same transaction as the blobs, including deletes
    // cascaded from messages. An LRU hit changes only 'used'.
    "
    CREATE TABLE media_usage (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        bytes INTEGER NOT NULL CHECK (bytes >= 0)
    );
    INSERT INTO media_usage SELECT 1, COALESCE(SUM(length(data)), 0) FROM media_cache;
    CREATE TRIGGER media_added AFTER INSERT ON media_cache BEGIN
        UPDATE media_usage SET bytes = bytes + length(new.data);
    END;
    CREATE TRIGGER media_removed AFTER DELETE ON media_cache BEGIN
        UPDATE media_usage SET bytes = bytes - length(old.data);
    END;
    CREATE TRIGGER media_replaced AFTER UPDATE OF data ON media_cache BEGIN
        UPDATE media_usage SET bytes = bytes - length(old.data) + length(new.data);
    END;
    ",
    // 32: the Status viewer opens one person's posts at a time.
    "CREATE INDEX status_by_sender ON messages(sender_jid, ts, row)
     WHERE chat_jid = 'status@broadcast';",
    // 33: deletion markers can name a group member as well as a chat.
    // Reconcile earlier merges below, and remove old revoked quotes.
    "
    CREATE INDEX hidden_by_sender ON hidden(sender_jid);
    CREATE INDEX tombstones_by_sender ON tombstones(sender_jid);
    UPDATE messages SET reply_id = NULL, reply_sender = NULL,
                        reply_preview = NULL, reply_chat = NULL
    WHERE kind = 'deleted' AND reply_id IS NOT NULL;
    ",
    // 34: when a message disappears, and which ones someone in the chat keeps.
    // What is deleted is wiped from the search index's pages too.
    "
    ALTER TABLE messages ADD COLUMN expires INTEGER;
    CREATE INDEX messages_expiring ON messages (expires) WHERE expires IS NOT NULL;
    CREATE TABLE kept (
        chat_jid TEXT NOT NULL,
        msg_id TEXT NOT NULL,
        keep INTEGER NOT NULL,
        ts_ms INTEGER NOT NULL,
        PRIMARY KEY (chat_jid, msg_id)
    ) WITHOUT ROWID;
    INSERT INTO messages_fts (messages_fts, rank) VALUES ('secure-delete', 1);
    ",
    // 35: the list of calls.
    "CREATE INDEX calls_by_time ON messages (ts, row) WHERE kind = 'call';",
    // 36: edits, until their message arrives, and how new the last one was.
    "CREATE TABLE edits (
        chat_jid TEXT NOT NULL,
        sender_jid TEXT NOT NULL,
        msg_id TEXT NOT NULL,
        body TEXT,
        ts_ms INTEGER NOT NULL,
        PRIMARY KEY (chat_jid, sender_jid, msg_id)
    ) WITHOUT ROWID;
    CREATE INDEX edits_by_sender ON edits (sender_jid);",
];

/// The migration after which saved messages learn when they disappear.
const FIND_EXPIRIES: usize = 34;

/// Prepared statements kept per connection: more than there are, so none is
/// ever parsed twice. The default of 16 has them push each other out.
const STATEMENTS: usize = 256;

impl Store {
    /// Open the database for writing and bring the schema up to date.
    pub fn open(path: &Path) -> Result<Store> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA secure_delete = ON;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        Self::configure_statements(&conn)?;
        let mut store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    /// Whether the schema has been created and brought up to date.
    pub fn is_ready(&self) -> Result<bool> {
        let version: i64 = self.conn.one("PRAGMA user_version", [], |r| r.get(0))?;
        Ok(version >= MIGRATIONS.len() as i64)
    }

    /// Open a read-only connection for the UI.
    pub fn open_read(path: &Path) -> Result<Store> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("open {} read-only", path.display()))?;
        conn.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA query_only = ON;")?;
        Self::configure_statements(&conn)?;
        Ok(Store { conn })
    }

    pub(super) fn configure_statements(conn: &Connection) -> Result<()> {
        // Our indexed queries follow the same plan for every chat and
        // page size. Avoid recompiling cached statements on each bind
        // (particularly LIMIT and comparisons against partial indexes).
        conn.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG,
            true,
        )?;
        conn.set_prepared_statement_cache_capacity(STATEMENTS);
        Ok(())
    }

    pub(super) fn migrate(&mut self) -> Result<()> {
        let version: i64 = self.conn.one("PRAGMA user_version", [], |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql)
                .with_context(|| format!("migration {}", i + 1))?;
            if i + 1 == JOIN_TWINS {
                Writer { tx: &tx }.join_twins()?;
            }
            if i + 1 == FIND_EXPIRIES {
                Writer { tx: &tx }.find_expiries()?;
            }
            if i + 1 == RECONCILE_DELETIONS {
                let writer = Writer { tx: &tx };
                let mut aliases = tx.prepare(
                    "WITH affected(jid) AS (
                         SELECT chat_jid FROM hidden UNION ALL SELECT sender_jid FROM hidden
                         UNION ALL SELECT chat_jid FROM tombstones UNION ALL SELECT sender_jid FROM tombstones
                     )
                     SELECT alias, canonical FROM aliases
                     WHERE alias IN affected OR canonical IN affected",
                )?;
                let pairs = aliases
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (alias, canonical) in pairs {
                    writer.merge_deletions(&alias, &canonical)?;
                }
            }
            tx.pragma_update(None, "user_version", i as i64 + 1)?;
            tx.commit()?;
        }
        Ok(())
    }
}
