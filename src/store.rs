//! wasabi's own database: chats, contacts and messages for one account.
//!
//! WhatsApp's protocol state lives in a separate file owned by whatsapp-rust.
//! One writer (the WhatsApp task) and any number of read-only connections
//! (the UI). WAL mode lets them run side by side.

use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

#[cfg(test)]
mod bench;
mod contact;
mod expiry;
mod sql;

use sql::Sql;

use crate::model::{ChatSummary, Kind, MediaKey, Message, Quote, Reaction, Status, StatusPoster};
use crate::settings::ChatColour;

/// Sender key used for our own messages, so the unique key stays stable no
/// matter which of our devices or identities sent it.
pub const ME: &str = "me";
/// Where everyone's Status posts are kept, by sender.
pub const STATUS: &str = "status@broadcast";

/// Status and Channels: stored like chats, but shown on the Updates page
/// instead of the inbox.
pub fn is_update(chat: &str) -> bool {
    chat == STATUS || chat.ends_with("@newsletter")
}

/// Meta key for the Favourites list: chat ids, one per line, in order.
const FAVORITES: &str = "favorites";

fn favorite_ids(value: Option<&str>) -> impl Iterator<Item = &str> {
    value
        .unwrap_or_default()
        .lines()
        .filter(|id| !id.is_empty())
}

const MIGRATIONS: &[&str] = &[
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
];

/// The migration after which saved messages learn when they disappear.
const FIND_EXPIRIES: usize = 34;

/// The page and its reactions must use the same bounds and sender filter.
#[derive(Clone, Copy)]
enum ThreadSource<'a> {
    Chat(&'a str),
    Status(&'a str),
}

impl<'a> ThreadSource<'a> {
    /// Only static SQL goes into the query. The chat or sender binds to ?1.
    fn filter(self) -> (&'static str, &'a str) {
        match self {
            Self::Chat(chat) => ("m.chat_jid = ?1", chat),
            Self::Status(sender) => (
                "m.chat_jid = 'status@broadcast' AND m.sender_jid = ?1",
                sender,
            ),
        }
    }

    fn chat(self) -> &'a str {
        match self {
            Self::Chat(chat) => chat,
            Self::Status(_) => STATUS,
        }
    }
}

/// Before every message: a page that starts here has no lower end.
const OLDEST: (i64, i64) = (i64::MIN, i64::MIN);

/// The migration after which saved HD pairs are joined.
const JOIN_TWINS: usize = 25;
const RECONCILE_DELETIONS: usize = 33;

/// One member's receipt for our message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberReceipt {
    pub jid: String,
    pub name: String,
    /// Unix seconds.
    pub delivered: Option<i64>,
    pub read: Option<i64>,
}

/// Someone who reacted to a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reactor {
    /// Their jid, or [`ME`].
    pub jid: String,
    pub name: String,
    pub emoji: String,
}

/// An encrypted poll vote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingVote {
    pub chat_jid: String,
    pub poll_id: String,
    /// "me" for our own votes.
    pub voter: String,
    pub ts_ms: i64,
    pub payload: Vec<u8>,
    pub iv: Vec<u8>,
}

/// The poll a vote belongs to: what decrypting the vote needs.
#[derive(Clone, Debug)]
pub struct PollSource {
    pub raw: Vec<u8>,
    pub creator: String,
    pub from_me: bool,
}

/// What a group says about itself, as fetched from WhatsApp.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupFacts {
    /// The group's name.
    pub subject: Option<String>,
    /// Each member and whether they're an admin.
    pub members: Vec<(String, bool)>,
    pub description: Option<String>,
    /// Unix seconds.
    pub created: Option<i64>,
    pub creator: Option<String>,
    /// The disappearing-message timer in seconds, and whether only admins
    /// may change settings; None leaves what's stored.
    pub settings: Option<(u32, bool)>,
}

/// A group, for its info panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupInfo {
    pub description: Option<String>,
    pub created: Option<i64>,
    /// The creator's name if known, else their number.
    pub creator: Option<String>,
    /// Admins first, then by name; ourselves included.
    pub members: Vec<GroupMember>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMember {
    pub jid: String,
    pub name: String,
    pub admin: bool,
    pub me: bool,
}

/// Someone who can be mentioned in a group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub jid: String,
    /// Their name if known, else their number.
    pub name: String,
}

/// Only fetched for media in view. Ordinary thread reads stay small.
#[derive(Debug, PartialEq, Eq)]
pub enum MediaSource {
    Cached(Vec<u8>),
    /// Encoded WhatsApp message containing the download information.
    Original(Vec<u8>),
}

/// A message that matches a search.
#[derive(Clone, Debug)]
pub struct SearchHit {
    pub row: i64,
    pub ts: i64,
    pub chat_jid: String,
    pub chat_name: String,
    /// Who wrote it: "You", a name or a number.
    pub author: String,
    /// The matching part of the text.
    pub snippet: String,
}

/// The message pinned in a chat, for the bar under its header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedMessage {
    pub row: i64,
    pub ts: i64,
    /// Who wrote it: "You", a name or a number.
    pub author: String,
    pub preview: String,
}

/// Turn what the user typed into an FTS5 query: every word must appear,
/// the last one possibly unfinished. Quoting keeps FTS5 syntax inert.
fn fts_query(input: &str) -> Option<String> {
    let words: Vec<String> = input
        .split_whitespace()
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect();
    if words.is_empty() {
        return None;
    }
    Some(format!("{}*", words.join(" ")))
}

/// What a reply quotes, as it arrives.
#[derive(Clone, Debug)]
pub struct NewQuote {
    pub msg_id: String,
    /// The quoted message's author: a jid, or [`ME`].
    pub sender: Option<String>,
    pub preview: String,
    /// The group it was said in, when replied to privately.
    pub chat: Option<String>,
}

/// What a [`Notice`] tells of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum About {
    #[default]
    Message,
    /// Someone put this emoji on a message of ours; the notice's text is
    /// that message.
    Reaction(String),
    /// A contact posted a Status.
    Status,
}

/// Something new worth telling the user about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub about: About,
    pub chat_jid: String,
    pub chat_name: String,
    /// Who wrote it, in groups; who reacted, for a reaction.
    pub sender_name: Option<String>,
    pub text: String,
}

/// A message waiting in the outbox.
#[derive(Clone, Debug)]
pub struct Outgoing {
    pub row: i64,
    pub chat_jid: String,
    pub msg_id: String,
    pub body: String,
    pub quote: Option<OutQuote>,
    /// A forward: the original as WhatsApp sent it, if stored.
    pub forward: Option<ForwardBody>,
    pub media: Option<Vec<u8>>,
    /// An answer to a business message, encoded, sent in place of the text.
    pub response: Option<Vec<u8>>,
    /// Group members the text mentions, by the id the group uses.
    pub mentions: Vec<String>,
    /// Seconds until the message disappears; 0 keeps it.
    pub expiration: u32,
}

/// What a forward sends.
#[derive(Clone, Debug)]
pub enum ForwardBody {
    /// The original message, encoded.
    Raw(Vec<u8>),
    /// Only its text survives here: send that, marked forwarded.
    Text,
}

/// A stored message being reacted to, edited or deleted.
#[derive(Clone, Debug)]
pub struct SentMessage {
    pub chat: String,
    pub id: String,
    pub ts: i64,
    pub kind: Kind,
    pub text: Option<String>,
}

pub struct MessageTarget {
    pub chat_jid: String,
    pub msg_id: String,
    pub sender_jid: String,
    pub from_me: bool,
    pub ts: i64,
    /// Our reaction before this one: emoji and time.
    pub mine: Option<(String, i64)>,
}

/// What an outgoing reply quotes.
#[derive(Clone, Debug)]
pub struct OutQuote {
    pub msg_id: String,
    /// The quoted message's author: a jid, or [`ME`].
    pub sender: String,
    pub preview: String,
    /// The quoted message as WhatsApp sent it, when stored.
    pub raw: Option<Vec<u8>>,
    /// The group it was said in, for a private reply.
    pub chat: Option<String>,
}

/// The parts of a chat the user can switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChatFlags {
    pub pinned: bool,
    pub archived: bool,
    /// Unix ms; -1 is always, 0 is not muted.
    pub muted_until: i64,
    pub unread: u32,
    pub favorite: bool,
}

/// A message about to be stored, in canonical form.
#[derive(Clone, Debug)]
pub struct NewMessage {
    pub chat_jid: String,
    pub sender_jid: String,
    pub msg_id: String,
    pub from_me: bool,
    pub ts: i64,
    pub kind: Kind,
    pub body: Option<String>,
    pub status: Status,
    /// Live incoming messages bump the unread count; history doesn't.
    pub count_unread: bool,
    /// The original encoded message. Never set for view-once content.
    pub raw: Option<Vec<u8>>,
    pub quote: Option<NewQuote>,
    pub forwarded: bool,
}

/// Prepared statements kept per connection: more than there are, so none is
/// ever parsed twice. The default of 16 has them push each other out.
const STATEMENTS: usize = 256;

pub struct Store {
    pub(crate) conn: Connection,
}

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

    fn configure_statements(conn: &Connection) -> Result<()> {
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

    fn migrate(&mut self) -> Result<()> {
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

    /// Run several writes as one transaction.
    pub fn write<T>(&mut self, f: impl FnOnce(&Writer<'_>) -> Result<T>) -> Result<T> {
        let tx = self.conn.transaction()?;
        let out = f(&Writer { tx: &tx })?;
        tx.commit()?;
        Ok(out)
    }

    /// [`Self::write`] for many messages at once. Added one by one, each would
    /// become a piece of the search index of its own, to be merged with the
    /// others; here the new ones are indexed together at the end.
    pub fn import<T>(&mut self, f: impl FnOnce(&Writer<'_>) -> Result<T>) -> Result<T> {
        // Room for the pages in use, given back afterwards.
        self.conn.execute_batch("PRAGMA cache_size = -32768")?;
        let out = self.write(|w| {
            w.tx.run(
                "INSERT INTO fts_held SELECT COALESCE(MAX(row), 0) FROM messages",
                [],
            )?;
            let out = f(w)?;
            w.tx.run(
                "INSERT INTO messages_fts (rowid, body)
                 SELECT row, body FROM messages WHERE row > (SELECT after FROM fts_held)",
                [],
            )?;
            w.tx.run("DELETE FROM fts_held", [])?;
            Ok(out)
        });
        self.conn
            .execute_batch("PRAGMA cache_size = -2000; PRAGMA shrink_memory")?;
        out
    }

    // ---- reads ----

    /// Every chat with at least one message or a name, newest first, pinned on top.
    pub fn chats(&self) -> Result<Vec<ChatSummary>> {
        self.summaries(false)
    }

    /// The Channels followed, newest post first.
    pub fn channels(&self) -> Result<Vec<ChatSummary>> {
        self.summaries(true)
    }

    /// Everyone in the address book, by phone number.
    pub fn address_book(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT jid FROM contacts
             WHERE full_name IS NOT NULL AND jid LIKE '%@s.whatsapp.net' ORDER BY jid",
        )?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The identity a jid is stored under: a linked id becomes its phone
    /// number once WhatsApp has told us they're the same person.
    pub fn canonical(&self, jid: &str) -> Result<String> {
        let canonical: Option<String> = self
            .conn
            .one(
                "SELECT canonical FROM aliases WHERE alias = ?1",
                [jid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(canonical.unwrap_or_else(|| jid.to_owned()))
    }

    /// Everyone with Status posts newer than `since`, unseen first.
    pub fn status_posters(&self, since: i64) -> Result<Vec<StatusPoster>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.sender_jid, COALESCE(ct.full_name, ct.push_name),
                    MAX(m.ts), COUNT(*), SUM(m.status < ?3)
             FROM messages m
             LEFT JOIN contacts ct ON ct.jid = m.sender_jid
             WHERE m.chat_jid = ?1 AND m.ts > ?2
               AND m.kind NOT IN ('deleted', 'unsupported')
             GROUP BY m.sender_jid
             ORDER BY m.sender_jid = 'me' DESC, SUM(m.status < ?3) > 0 DESC, MAX(m.ts) DESC",
        )?;
        let rows = stmt.query_map(params![STATUS, since, Status::Read as i64], |r| {
            let jid: String = r.get(0)?;
            let name: Option<String> = r.get(1)?;
            Ok(StatusPoster {
                name: if jid == ME {
                    "My status".to_owned()
                } else {
                    name.unwrap_or_else(|| display_jid(&jid))
                },
                jid,
                last_ts: r.get(2)?,
                count: r.get::<_, i64>(3)? as usize,
                unseen: r.get::<_, i64>(4)? as usize,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One person's Status posts after `since`, oldest first, however many
    /// others have posted meanwhile.
    pub fn status_posts(&self, sender: &str, since: i64) -> Result<Vec<Message>> {
        let Some(first) = since.checked_add(1) else {
            return Ok(Vec::new());
        };
        let mut posts = self.read_page(
            ThreadSource::Status(sender),
            None,
            (first, i64::MIN),
            usize::MAX,
            false,
        )?;
        posts.retain(|m| !matches!(m.kind, Kind::Deleted | Kind::Unsupported));
        Ok(posts)
    }

    fn summaries(&self, channels: bool) -> Result<Vec<ChatSummary>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT c.jid,
                    COALESCE(c.name, ct.full_name, ct.push_name),
                    c.last_ts, c.unread, c.pinned, c.archived,
                    m.kind, m.body, m.from_me, m.status, c.muted_until, c.draft,
                    c.background
             FROM chats c
             LEFT JOIN contacts ct ON ct.jid = c.jid
             LEFT JOIN messages m ON m.row = (
                 SELECT row FROM messages
                 WHERE chat_jid = c.jid
                 ORDER BY ts DESC, row DESC LIMIT 1)
             -- A channel is listed once followed, posts or not.
             WHERE (c.last_ts > 0 OR ?1)
               AND c.jid != 'status@broadcast' AND (c.jid LIKE '%@newsletter') = ?1
             ORDER BY c.pinned DESC, c.last_ts DESC",
        )?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let rows = stmt.query_map([channels], |r| {
            let muted_until: i64 = r.get(10)?;
            let jid: String = r.get(0)?;
            // Mentions are resolved below, once the statement is done.
            let name: Option<String> = r.get(1)?;
            let kind: Option<String> = r.get(6)?;
            let body: Option<String> = r.get(7)?;
            let preview = kind.map(|k| preview(Kind::parse(&k), body.as_deref()));
            Ok(ChatSummary {
                name: name.unwrap_or_else(|| display_jid(&jid)),
                is_group: jid.ends_with("@g.us"),
                jid,
                last_ts: r.get(2)?,
                unread: r.get(3)?,
                pinned: r.get(4)?,
                archived: r.get(5)?,
                muted: muted_until == -1 || muted_until > now_ms,
                last_preview: preview,
                last_from_me: r.get::<_, Option<bool>>(8)?.unwrap_or(false),
                last_status: r
                    .get::<_, Option<i64>>(9)?
                    .filter(|_| r.get_ref(6).is_ok_and(|k| k.as_str() != Ok("call")))
                    .map(Status::from_i64),
                draft: r.get(11)?,
                background: r
                    .get::<_, Option<String>>(12)?
                    .and_then(|label| ChatColour::named(&label)),
                favorite: false,
            })
        })?;
        let mut chats: Vec<ChatSummary> = rows.collect::<rusqlite::Result<_>>()?;
        let favorites = self.favorites()?;
        for c in &mut chats {
            if let Some(p) = &c.last_preview {
                c.last_preview = Some(self.with_names(p));
            }
            c.favorite = favorites.contains(&c.jid);
        }
        Ok(chats)
    }

    /// The chats in the Favourites list, by the id each is stored under.
    fn favorites(&self) -> Result<Vec<String>> {
        favorite_ids(self.meta(FAVORITES)?.as_deref())
            .map(|id| self.canonical(id))
            .collect()
    }

    /// Replace "@<number>" mentions with "@<name>" where the person is known.
    fn with_names(&self, text: &str) -> String {
        replace_mentions(text, |user| self.mention_name(user).ok().flatten())
    }

    /// Who can be mentioned in a group, by name, leaving out ourselves.
    pub fn members(&self, chat: &str) -> Result<Vec<Member>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.jid, COALESCE(ct.full_name, ct.push_name)
             FROM members m
             LEFT JOIN aliases a ON a.alias = m.jid
             LEFT JOIN contacts ct ON ct.jid = COALESCE(a.canonical, m.jid)
             WHERE m.chat_jid = ?1
               AND m.jid NOT IN (SELECT value FROM meta WHERE key IN ('own_pn', 'own_lid'))",
        )?;
        let mut members = stmt
            .query_map([chat], |r| {
                let jid: String = r.get(0)?;
                let name: Option<String> = r.get(1)?;
                let number = jid.split(['@', ':']).next().unwrap_or_default().to_owned();
                Ok(Member {
                    name: name.unwrap_or(number),
                    jid,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        members.sort_by_key(|m| m.name.to_lowercase());
        Ok(members)
    }

    /// A group's info, if it has ever been fetched.
    pub fn group_info(&self, chat: &str) -> Result<Option<GroupInfo>> {
        let facts = self
            .conn
            .prepare_cached("SELECT description, created, creator FROM groups WHERE chat_jid = ?1")?
            .query_row([chat], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .optional()?;
        let Some((description, created, creator)) = facts else {
            return Ok(None);
        };
        let user = |jid: &str| jid.split(['@', ':']).next().unwrap_or_default().to_owned();
        let own: Vec<String> = self
            .conn
            .prepare_cached("SELECT value FROM meta WHERE key IN ('own_pn', 'own_lid')")?
            .query_map([], |r| r.get::<_, String>(0))?
            .map(|j| j.map(|j| user(&j)))
            .collect::<rusqlite::Result<_>>()?;
        let mut members: Vec<GroupMember> = self
            .conn
            .prepare_cached(
                "SELECT m.jid, m.admin, COALESCE(ct.full_name, ct.push_name)
                 FROM members m
                 LEFT JOIN aliases a ON a.alias = m.jid
                 LEFT JOIN contacts ct ON ct.jid = COALESCE(a.canonical, m.jid)
                 WHERE m.chat_jid = ?1",
            )?
            .query_map([chat], |r| {
                let jid: String = r.get(0)?;
                let name: Option<String> = r.get(2)?;
                Ok(GroupMember {
                    me: own.contains(&user(&jid)),
                    jid: jid.clone(),
                    name: name.unwrap_or_else(|| user(&jid)),
                    admin: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        for m in members.iter_mut().filter(|m| m.me) {
            m.name = "You".into();
        }
        members.sort_by_key(|m| (!m.admin, !m.me, m.name.to_lowercase()));
        let creator = match creator {
            Some(jid) => Some(
                self.mention_name(&user(&jid))?
                    .unwrap_or_else(|| user(&jid)),
            ),
            None => None,
        };
        Ok(Some(GroupInfo {
            description,
            created,
            creator,
            members,
        }))
    }

    /// A poll's options with their votes, if its options are known.
    fn poll(&self, chat: &str, poll_id: &str) -> Result<Option<crate::model::Poll>> {
        let names: Vec<String> = self
            .conn
            .prepare_cached(
                "SELECT name FROM poll_options WHERE chat_jid = ?1 AND poll_id = ?2 ORDER BY ix",
            )?
            .query_map([chat, poll_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if names.is_empty() {
            return Ok(None);
        }
        let mut options: Vec<crate::model::PollOption> = names
            .into_iter()
            .map(|name| crate::model::PollOption {
                name,
                votes: 0,
                mine: false,
            })
            .collect();
        let mut voters = 0;
        let mut st = self.conn.prepare_cached(
            "SELECT voter, choices FROM poll_votes
             WHERE chat_jid = ?1 AND poll_id = ?2 AND choices != ''",
        )?;
        let votes = st.query_map([chat, poll_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for vote in votes {
            let (voter, choices) = vote?;
            voters += 1;
            for ix in choices.split(',').filter_map(|c| c.parse::<usize>().ok()) {
                if let Some(option) = options.get_mut(ix) {
                    option.votes += 1;
                    option.mine |= voter == ME;
                }
            }
        }
        let selectable: u32 = self
            .conn
            .prepare_cached("SELECT selectable FROM polls WHERE chat_jid = ?1 AND poll_id = ?2")?
            .query_row([chat, poll_id], |r| r.get(0))
            .optional()?
            .unwrap_or(1);
        Ok(Some(crate::model::Poll {
            options,
            voters,
            multiple: selectable != 1,
        }))
    }

    /// Who has our message in this row: each member with when it was
    /// delivered and read (unix seconds), those who read it first.
    pub fn receipts(&self, row: i64) -> Result<Vec<MemberReceipt>> {
        let mut out: Vec<MemberReceipt> = self
            .conn
            .prepare_cached(
                "SELECT COALESCE(a.canonical, r.member), COALESCE(ct.full_name, ct.push_name),
                        MIN(r.delivered), MIN(COALESCE(r.read, r.played))
                 FROM messages m
                 JOIN receipts r ON r.chat_jid = m.chat_jid AND r.msg_id = m.msg_id
                 LEFT JOIN aliases a ON a.alias = r.member
                 LEFT JOIN contacts ct ON ct.jid = COALESCE(a.canonical, r.member)
                 WHERE m.row = ?1 AND m.sender_jid = 'me'
                   AND NOT EXISTS (SELECT 1 FROM meta WHERE key IN ('own_pn', 'own_lid')
                       AND value IN (r.member, a.canonical))
                 GROUP BY COALESCE(a.canonical, r.member)",
            )?
            .query_map([row], |r| {
                let jid: String = r.get(0)?;
                let name: Option<String> = r.get(1)?;
                Ok(MemberReceipt {
                    name: name.unwrap_or_else(|| display_jid(&jid)),
                    jid,
                    delivered: r.get(2)?,
                    read: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        out.sort_by_key(|r| {
            (
                r.read.is_none(),
                std::cmp::Reverse(r.read),
                r.name.to_lowercase(),
            )
        });
        Ok(out)
    }

    /// Who reacted to the message at `row`: us first, then the newest.
    pub fn reactors(&self, row: i64) -> Result<Vec<Reactor>> {
        let mut st = self.conn.prepare_cached(
            "SELECT COALESCE(a.canonical, r.reactor), COALESCE(ct.full_name, ct.push_name),
                    r.emoji
             FROM messages m
             JOIN reactions r ON r.chat_jid = m.chat_jid AND r.msg_id = m.msg_id
             LEFT JOIN aliases a ON a.alias = r.reactor
             LEFT JOIN contacts ct ON ct.jid = COALESCE(a.canonical, r.reactor)
             WHERE m.row = ?1 AND r.emoji != ''
             ORDER BY r.reactor = 'me' DESC, r.ts DESC",
        )?;
        let rows = st.query_map([row], |r| {
            let jid: String = r.get(0)?;
            let name: Option<String> = r.get(1)?;
            Ok(Reactor {
                name: match name {
                    _ if jid == ME => "You".to_owned(),
                    Some(name) => name,
                    None => display_jid(&jid),
                },
                jid,
                emoji: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Membership and admin status, as last fetched. None means we
    /// are not in the stored member list.
    pub fn own_group_role(&self, chat: &str) -> Result<Option<bool>> {
        let user = |jid: &str| jid.split(['@', ':']).next().unwrap_or_default().to_owned();
        let own: Vec<String> = self
            .conn
            .prepare_cached("SELECT value FROM meta WHERE key IN ('own_pn', 'own_lid')")?
            .query_map([], |r| r.get::<_, String>(0))?
            .map(|j| j.map(|j| user(&j)))
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = self
            .conn
            .prepare_cached("SELECT jid,admin FROM members WHERE chat_jid = ?1")?;
        let mut rows = stmt.query([chat])?;
        while let Some(row) = rows.next()? {
            if own.contains(&user(&row.get::<_, String>(0)?)) {
                return Ok(Some(row.get(1)?));
            }
        }
        Ok(None)
    }

    fn mention_name(&self, user: &str) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT COALESCE(ct.full_name, ct.push_name)
             FROM (SELECT ?1 || '@s.whatsapp.net' AS j UNION ALL SELECT ?1 || '@lid') q
             LEFT JOIN aliases a ON a.alias = q.j
             LEFT JOIN contacts ct ON ct.jid = COALESCE(a.canonical, q.j)
             WHERE COALESCE(ct.full_name, ct.push_name) IS NOT NULL
             LIMIT 1",
        )?;
        Ok(stmt.query_row([user], |r| r.get(0)).optional()?)
    }

    /// Up to `limit` messages of a chat older than `before` (ts, row), oldest
    /// first. `before = None` gives the newest page.
    pub fn messages(
        &self,
        chat: &str,
        before: Option<(i64, i64)>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        self.read_page(ThreadSource::Chat(chat), before, OLDEST, limit, false)
    }

    /// Newest visible shared items, independent of the thread's scroll position.
    pub fn shared(
        &self,
        chat: &str,
        mut before: Option<(i64, i64)>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        let mut items = Vec::new();
        while items.len() < limit {
            let count = (limit - items.len()).max(6);
            let page = self.read_page(ThreadSource::Chat(chat), before, OLDEST, count, true)?;
            let end = page.len() < count;
            before = page.last().map(|m| (m.ts, m.row));
            items.extend(
                page.into_iter()
                    .filter(|m| m.kind != Kind::Text || m.details.link.is_some()),
            );
            if end {
                break;
            }
        }
        items.truncate(limit);
        Ok(items)
    }

    fn read_page(
        &self,
        source: ThreadSource<'_>,
        before: Option<(i64, i64)>,
        from: (i64, i64),
        limit: usize,
        shared: bool,
    ) -> Result<Vec<Message>> {
        let (ts, row) = before.unwrap_or((i64::MAX, i64::MAX));
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let (filter, key) = source.filter();
        let chat = source.chat();
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT m.row, m.chat_jid, m.msg_id, m.sender_jid,
                    COALESCE(ct.full_name, ct.push_name),
                    m.from_me, m.ts, m.kind, m.body, m.edited, m.status,
                    m.reply_id, m.reply_sender, m.reply_preview,
                    COALESCE(rc.full_name, rc.push_name), m.forwarded, m.raw IS NOT NULL,
                    CASE WHEN m.kind IN ('image','video','audio','voice','document',
                                         'text','unsupported','contact')
                         OR m.chat_jid = 'status@broadcast'
                         THEN m.raw END,
                    EXISTS (SELECT 1 FROM stars s WHERE s.chat_jid = m.chat_jid AND s.msg_id = m.msg_id),
                    EXISTS (SELECT 1 FROM pins p WHERE p.chat_jid = m.chat_jid AND p.msg_id = m.msg_id
                            AND p.until > CAST(strftime('%s', 'now') AS INTEGER)),
                    m.hd IS NOT NULL,
                    (SELECT g.name FROM chats g WHERE g.jid = m.reply_chat)
             FROM messages m
             LEFT JOIN contacts ct ON ct.jid = m.sender_jid
             LEFT JOIN contacts rc ON rc.jid = m.reply_sender
             WHERE {filter} AND (m.ts, m.row) < (?2, ?3)
               AND (m.ts, m.row) >= (?6, ?7)
               AND (NOT ?5 OR (
                   ((m.kind IN ('image','video','document') AND m.raw IS NOT NULL)
                    OR (m.kind='text' AND (instr(m.body,'http') OR instr(m.body,'www.'))))
                   AND NOT EXISTS (
                       SELECT 1 FROM plugin_shown p WHERE p.chat_jid=m.chat_jid
                         AND p.sender_jid=m.sender_jid AND p.msg_id=m.msg_id
                         AND (p.hide OR p.replace IS NOT NULL))))
             ORDER BY m.ts DESC, m.row DESC
             LIMIT ?4"
        ))?;
        let mut out = stmt
            .query_map(params![key, ts, row, limit, shared, from.0, from.1], |r| {
                let mut kind = Kind::parse(&r.get::<_, String>(7)?);
                let mut body: Option<String> = r.get(8)?;
                let raw = r.get_ref(17)?.as_blob().ok();
                // Stored before wasabi could read business messages.
                if kind == Kind::Unsupported
                    && let Some(text) = raw.and_then(crate::wa::business_body)
                {
                    (kind, body) = (Kind::Text, Some(text));
                }
                let mut details = crate::wa::details(kind, body.as_deref(), raw);
                details.hd = r.get(20)?;
                // Stored before wasabi named the people in a list of them.
                if kind == Kind::Contact && body.is_none() {
                    body = crate::wa::contact_summary(&details.contacts);
                }
                Ok(Message {
                    row: r.get(0)?,
                    chat_jid: r.get(1)?,
                    msg_id: r.get(2)?,
                    sender_jid: r.get(3)?,
                    sender_name: r.get(4)?,
                    from_me: r.get(5)?,
                    ts: r.get(6)?,
                    kind,
                    body,
                    details,
                    edited: r.get(9)?,
                    status: Status::from_i64(r.get(10)?),
                    quote: quote_from_row(
                        r.get(11)?,
                        r.get(12)?,
                        r.get(13)?,
                        r.get(14)?,
                        r.get(21)?,
                    ),
                    reactions: Vec::new(),
                    poll: None,
                    plugin: None,
                    forwarded: r.get(15)?,
                    has_original: r.get(16)?,
                    starred: r.get(18)?,
                    pinned: r.get(19)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if shared {
            return Ok(out);
        }
        out.reverse();
        let mut reactions = self.reactions(source, (ts, row), from, limit)?;
        if !reactions.is_empty() {
            for m in &mut out {
                if let Some(r) = reactions.remove(&m.msg_id) {
                    m.reactions = r;
                }
            }
        }
        for m in out.iter_mut().filter(|m| m.kind == Kind::Poll) {
            m.poll = self.poll(chat, &m.msg_id)?;
        }
        let any_plugin: bool = self.conn.one(
            "SELECT EXISTS (SELECT 1 FROM plugin_shown WHERE chat_jid = ?1)",
            [chat],
            |r| r.get(0),
        )?;
        if any_plugin {
            for m in &mut out {
                m.plugin = self.plugin_view(chat, &m.sender_jid, &m.msg_id)?;
            }
        }
        for m in &mut out {
            if let Some(b) = &m.body
                && b.contains('@')
            {
                m.body = Some(self.with_names(b));
            }
            if let Some(q) = &mut m.quote
                && q.preview.contains('@')
            {
                q.preview = self.with_names(&q.preview);
            }
        }
        Ok(out)
    }

    fn plugin_view(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
    ) -> Result<Option<crate::model::PluginView>> {
        let mut st = self.conn.prepare_cached(
            "SELECT plugin, hide, replace, note FROM plugin_shown
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 ORDER BY plugin",
        )?;
        let mut view = crate::model::PluginView::default();
        let rows = st.query_map(params![chat, sender, msg_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, bool>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (plugin, hide, replace, note) = row?;
            if hide && view.hidden_by.is_none() {
                view.hidden_by = Some(plugin.clone());
            }
            if let Some(text) = replace
                && view.replaced.is_none()
            {
                view.replaced = Some((text, plugin.clone()));
            }
            if let Some(note) = note {
                view.notes.push((note, plugin));
            }
        }
        Ok((view != Default::default()).then_some(view))
    }

    /// Reactions to the same page of messages [`Self::messages`] loads, by
    /// message id.
    fn reactions(
        &self,
        source: ThreadSource<'_>,
        (ts, row): (i64, i64),
        from: (i64, i64),
        limit: i64,
    ) -> Result<std::collections::HashMap<String, Vec<Reaction>>> {
        let (filter, key) = source.filter();
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT msg_id, emoji, COUNT(*), MAX(reactor = 'me') FROM reactions
             WHERE chat_jid = ?7 AND emoji != '' AND msg_id IN (
                 SELECT msg_id FROM messages m
                 WHERE {filter} AND (ts, row) < (?2, ?3) AND (ts, row) >= (?5, ?6)
                 ORDER BY ts DESC, row DESC LIMIT ?4)
             GROUP BY msg_id, emoji
             ORDER BY MIN(ts)"
        ))?;
        let mut out: std::collections::HashMap<String, Vec<Reaction>> = Default::default();
        let rows = stmt.query_map(
            params![key, ts, row, limit, from.0, from.1, source.chat()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    Reaction {
                        emoji: r.get(1)?,
                        count: r.get(2)?,
                        mine: r.get(3)?,
                    },
                ))
            },
        )?;
        for row in rows {
            let (id, reaction) = row?;
            out.entry(id).or_default().push(reaction);
        }
        Ok(out)
    }

    /// Messages matching `query`, newest first, in one chat or all of them.
    pub fn search(&self, query: &str, chat: Option<&str>, limit: usize) -> Result<Vec<SearchHit>> {
        let Some(fts) = fts_query(query) else {
            return Ok(Vec::new());
        };
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.row, m.ts, m.chat_jid,
                    COALESCE(c.name, cc.full_name, cc.push_name),
                    m.from_me, m.sender_jid, COALESCE(ct.full_name, ct.push_name),
                    snippet(messages_fts, 0, '', '', '…', 12)
             FROM messages_fts
             JOIN messages m ON m.row = messages_fts.rowid
             LEFT JOIN chats c ON c.jid = m.chat_jid
             LEFT JOIN contacts cc ON cc.jid = m.chat_jid
             LEFT JOIN contacts ct ON ct.jid = m.sender_jid
             -- The snippets are the slow part: only for the rows shown. The +
             -- has the matches read once, not once for each of those rows.
             WHERE messages_fts MATCH ?1 AND +messages_fts.rowid IN (
                 SELECT m.row FROM messages_fts f JOIN messages m ON m.row = f.rowid
                 WHERE f.messages_fts MATCH ?1
                   AND (m.chat_jid = ?2 OR ?2 IS NULL AND m.chat_jid != 'status@broadcast'
                        AND m.chat_jid NOT LIKE '%@newsletter')
                   AND m.kind != 'deleted'
                 ORDER BY m.ts DESC, m.row DESC
                 LIMIT ?3)
             ORDER BY m.ts DESC, m.row DESC",
        )?;
        let hits = stmt
            .query_map(params![fts, chat, limit as i64], |r| {
                let chat_jid: String = r.get(2)?;
                let from_me: bool = r.get(4)?;
                let sender: String = r.get(5)?;
                let sender_name: Option<String> = r.get(6)?;
                Ok(SearchHit {
                    row: r.get(0)?,
                    ts: r.get(1)?,
                    chat_name: r
                        .get::<_, Option<String>>(3)?
                        .unwrap_or_else(|| display_jid(&chat_jid)),
                    chat_jid,
                    author: if from_me {
                        "You".to_owned()
                    } else {
                        sender_name.unwrap_or_else(|| display_jid(&sender))
                    },
                    snippet: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(hits
            .into_iter()
            .map(|mut h| {
                if h.snippet.contains('@') {
                    h.snippet = self.with_names(&h.snippet);
                }
                h
            })
            .collect())
    }

    /// Starred messages across chats, newest first, shaped like search hits.
    pub fn starred(&self, limit: usize) -> Result<Vec<SearchHit>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.row, m.ts, m.chat_jid,
                    COALESCE(c.name, cc.full_name, cc.push_name),
                    m.from_me, m.sender_jid, COALESCE(ct.full_name, ct.push_name),
                    m.kind, m.body
             FROM stars s
             CROSS JOIN messages m ON m.chat_jid = s.chat_jid AND m.msg_id = s.msg_id
             LEFT JOIN chats c ON c.jid = m.chat_jid
             LEFT JOIN contacts cc ON cc.jid = m.chat_jid
             LEFT JOIN contacts ct ON ct.jid = m.sender_jid
             WHERE m.kind != 'deleted'
             ORDER BY m.ts DESC, m.row DESC
             LIMIT ?1",
        )?;
        let hits = stmt
            .query_map([limit as i64], |r| {
                let chat_jid: String = r.get(2)?;
                let from_me: bool = r.get(4)?;
                let sender: String = r.get(5)?;
                let sender_name: Option<String> = r.get(6)?;
                let kind = Kind::parse(&r.get::<_, String>(7)?);
                let body: Option<String> = r.get(8)?;
                Ok(SearchHit {
                    row: r.get(0)?,
                    ts: r.get(1)?,
                    chat_name: r
                        .get::<_, Option<String>>(3)?
                        .unwrap_or_else(|| display_jid(&chat_jid)),
                    chat_jid,
                    author: if from_me {
                        "You".to_owned()
                    } else {
                        sender_name.unwrap_or_else(|| display_jid(&sender))
                    },
                    snippet: preview(kind, body.as_deref()),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(hits
            .into_iter()
            .map(|mut h| {
                if h.snippet.contains('@') {
                    h.snippet = self.with_names(&h.snippet);
                }
                h
            })
            .collect())
    }

    /// The newest pin still in force in this chat, whose message we have.
    pub fn pinned(&self, chat: &str, now: i64) -> Result<Option<PinnedMessage>> {
        let found = self
            .conn
            .one(
                "SELECT m.row, m.ts, m.from_me, m.sender_jid,
                        COALESCE(ct.full_name, ct.push_name), m.kind, m.body
                 FROM pins p
                 JOIN messages m ON m.chat_jid = p.chat_jid AND m.msg_id = p.msg_id
                 LEFT JOIN contacts ct ON ct.jid = m.sender_jid
                 WHERE p.chat_jid = ?1 AND p.until > ?2 AND m.kind != 'deleted'
                 ORDER BY p.ts DESC
                 LIMIT 1",
                params![chat, now],
                |r| {
                    let from_me: bool = r.get(2)?;
                    let sender: String = r.get(3)?;
                    let name: Option<String> = r.get(4)?;
                    let kind = Kind::parse(&r.get::<_, String>(5)?);
                    let body: Option<String> = r.get(6)?;
                    Ok(PinnedMessage {
                        row: r.get(0)?,
                        ts: r.get(1)?,
                        author: if from_me {
                            "You".to_owned()
                        } else {
                            name.unwrap_or_else(|| display_jid(&sender))
                        },
                        preview: preview(kind, body.as_deref()),
                    })
                },
            )
            .optional()?;
        Ok(found.map(|mut p| {
            if p.preview.contains('@') {
                p.preview = self.with_names(&p.preview);
            }
            p
        }))
    }

    /// Where the message a reply quotes is: its chat, row and time. That is
    /// the reply's own chat, or for a private reply the group it came from.
    /// If an older reply lacks a sender, only a unique match is safe to
    /// navigate to.
    pub fn quoted_location(&self, chat: &str, reply: i64) -> Result<Option<(String, i64, i64)>> {
        Ok(self
            .conn
            .one(
                "SELECT m.chat_jid, min(m.row), min(m.ts)
             FROM messages r JOIN messages m
             ON m.chat_jid=COALESCE(r.reply_chat, r.chat_jid) AND m.msg_id=r.reply_id
             AND (r.reply_sender IS NULL OR r.reply_sender=m.sender_jid)
             WHERE r.row=?1 AND r.chat_jid=?2 AND m.row<>r.row
             HAVING count(*)=1",
                params![reply, chat],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    /// Stickers that can be sent again, most recently seen first, each file
    /// once.
    pub fn recent_stickers(&self, limit: usize) -> Result<Vec<Message>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.row, m.chat_jid, m.msg_id, m.sender_jid, m.from_me, m.ts,
                    m.status, m.raw
             FROM messages m
             WHERE m.kind = 'sticker' AND m.raw IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM uploads u WHERE u.row = m.row)
             ORDER BY m.ts DESC, m.row DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([(limit * 4) as i64], |r| {
            let raw: Vec<u8> = r.get(7)?;
            let message = Message {
                row: r.get(0)?,
                chat_jid: r.get(1)?,
                msg_id: r.get(2)?,
                sender_jid: r.get(3)?,
                sender_name: None,
                from_me: r.get(4)?,
                ts: r.get(5)?,
                kind: Kind::Sticker,
                has_original: true,
                details: crate::wa::details(Kind::Sticker, None, Some(&raw)),
                body: None,
                edited: false,
                status: Status::from_i64(r.get(6)?),
                quote: None,
                reactions: Vec::new(),
                forwarded: false,
                poll: None,
                plugin: None,
                starred: false,
                pinned: false,
            };
            Ok((message, raw))
        })?;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for row in rows {
            let (message, raw) = row?;
            let Some(hash) = crate::wa::sticker_hash(&raw) else {
                continue;
            };
            if seen.insert(hash) {
                out.push(message);
                if out.len() == limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Every message of a chat from `from` (inclusive) to the newest, oldest
    /// first. Used to refresh an open thread without losing its loaded range.
    pub fn messages_from(&self, chat: &str, from: (i64, i64)) -> Result<Vec<Message>> {
        self.read_page(ThreadSource::Chat(chat), None, from, usize::MAX, false)
    }

    /// Where a chat's messages stand: it changes whenever anything shown in
    /// them does, including contact names. Equal versions mean an open chat
    /// has nothing new to load.
    pub fn thread_version(&self, chat: &str) -> Result<(i64, i64)> {
        Ok(self.conn.one(
            "SELECT COALESCE((SELECT v FROM thread_versions WHERE chat_jid = ?1), 0),
                    COALESCE((SELECT v FROM thread_versions WHERE chat_jid = '*'), 0)",
            [chat],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .one("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    /// What to show for a new message, or None if its chat is muted.
    pub fn notice(
        &self,
        chat: &str,
        sender: &str,
        kind: Kind,
        body: Option<&str>,
    ) -> Result<Option<Notice>> {
        if self.is_muted(chat)? {
            return Ok(None);
        }
        let sender_name = chat
            .ends_with("@g.us")
            .then(|| self.chat_name(sender))
            .transpose()?;
        Ok(Some(Notice {
            about: About::Message,
            chat_jid: chat.to_owned(),
            chat_name: self.chat_name(chat)?,
            sender_name,
            text: self.with_names(&preview(kind, body)),
        }))
    }

    fn is_muted(&self, chat: &str) -> Result<bool> {
        let muted_until: i64 = self
            .conn
            .one(
                "SELECT muted_until FROM chats WHERE jid = ?1",
                [chat],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(muted_until == -1 || muted_until > chrono::Utc::now().timestamp_millis())
    }

    /// What to show for `reactor`'s reaction, if it is on a message of ours
    /// in a chat that isn't muted, and still there.
    pub fn reaction_notice(
        &self,
        chat: &str,
        msg_id: &str,
        reactor: &str,
        emoji: &str,
    ) -> Result<Option<Notice>> {
        let ours: Option<(String, Option<String>)> = self
            .conn
            .one(
                "SELECT m.kind, m.body FROM messages m
                 JOIN reactions r ON r.chat_jid = m.chat_jid AND r.msg_id = m.msg_id
                 WHERE m.chat_jid = ?1 AND m.msg_id = ?2 AND m.from_me AND m.kind != 'deleted'
                     AND r.reactor = ?3 AND r.emoji = ?4",
                params![chat, msg_id, reactor, emoji],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((kind, body)) = ours else {
            return Ok(None);
        };
        if self.is_muted(chat)? {
            return Ok(None);
        }
        Ok(Some(Notice {
            about: About::Reaction(emoji.to_owned()),
            chat_jid: chat.to_owned(),
            chat_name: self.chat_name(chat)?,
            sender_name: Some(self.chat_name(reactor)?),
            text: self.with_names(&preview(Kind::parse(&kind), body.as_deref())),
        }))
    }

    /// What to show for a contact's new Status post, unless it's gone
    /// already or they are muted.
    pub fn status_notice(&self, sender: &str, msg_id: &str) -> Result<Option<Notice>> {
        let post: Option<(String, Option<String>)> = self
            .conn
            .one(
                "SELECT kind, body FROM messages
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3
                     AND NOT from_me AND kind NOT IN ('deleted', 'unsupported')",
                params![STATUS, sender, msg_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((kind, body)) = post else {
            return Ok(None);
        };
        if self.is_muted(sender)? || self.meta(&status_muted_key(sender))?.as_deref() == Some("1") {
            return Ok(None);
        }
        Ok(Some(Notice {
            about: About::Status,
            chat_jid: STATUS.to_owned(),
            chat_name: self.chat_name(sender)?,
            sender_name: None,
            text: self.with_names(&preview(Kind::parse(&kind), body.as_deref())),
        }))
    }

    /// When the security code changed in a chat (unix seconds), oldest first.
    pub fn security_changes(&self, chat: &str) -> Result<Vec<i64>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT ts FROM security_changes WHERE chat_jid = ?1 ORDER BY ts")?;
        let rows = st.query_map([chat], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Everyone saved in the phone's contacts, by name.
    pub fn saved_contacts(&self, limit: usize) -> Result<Vec<Member>> {
        let mut st = self.conn.prepare_cached(
            "SELECT ct.jid, ct.full_name FROM contacts ct
             WHERE ct.full_name IS NOT NULL
               AND (ct.jid LIKE '%@s.whatsapp.net' OR ct.jid LIKE '%@lid')
               AND NOT EXISTS (SELECT 1 FROM aliases a WHERE a.alias = ct.jid)
             ORDER BY ct.full_name COLLATE NOCASE
             LIMIT ?1",
        )?;
        let rows = st.query_map([limit as i64], |r| {
            Ok(Member {
                jid: r.get(0)?,
                name: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Saved contacts without an existing chat. Push names alone may
    /// belong to strangers who happen to share a group with us.
    pub fn new_contacts(&self, query: &str, limit: usize) -> Result<Vec<Member>> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut st=self.conn.prepare_cached(
            "SELECT ct.jid,ct.full_name FROM contacts ct
             WHERE ct.full_name IS NOT NULL AND (ct.jid LIKE '%@s.whatsapp.net' OR ct.jid LIKE '%@lid')
               AND NOT EXISTS (SELECT 1 FROM chats c WHERE c.jid=ct.jid AND c.last_ts>0)
               AND NOT EXISTS (SELECT 1 FROM aliases a WHERE a.alias=ct.jid)
             ORDER BY ct.full_name COLLATE NOCASE")?;
        let mut found = Vec::new();
        let contacts = st.query_map([], |r| {
            Ok(Member {
                jid: r.get(0)?,
                name: r.get(1)?,
            })
        })?;
        for contact in contacts {
            let c = contact?;
            if c.name.to_lowercase().contains(&needle)
                || (c.jid.ends_with("@s.whatsapp.net") && display_jid(&c.jid).contains(&needle))
            {
                found.push(c);
                if found.len() == limit {
                    break;
                }
            }
        }
        Ok(found)
    }

    /// The message with this id in a chat: where to find its media.
    pub fn media_key_of(&self, chat: &str, msg_id: &str) -> Result<Option<(MediaKey, Kind)>> {
        Ok(self
            .conn
            .one(
                "SELECT row, sender_jid, kind FROM messages
                 WHERE chat_jid = ?1 AND msg_id = ?2
                 ORDER BY row DESC LIMIT 1",
                params![chat, msg_id],
                |r| {
                    let kind: String = r.get(2)?;
                    Ok((
                        MediaKey {
                            row: r.get(0)?,
                            chat: chat.to_owned(),
                            sender: r.get(1)?,
                            id: msg_id.to_owned(),
                        },
                        Kind::parse(&kind),
                    ))
                },
            )
            .optional()?)
    }

    /// A later event in the same batch can retract or replace a message
    /// before notifications and plugins receive it.
    pub fn matches_message(&self, chat: &str, sender: &str, id: &str, kind: Kind) -> Result<bool> {
        Ok(self.conn.one(
            "SELECT EXISTS (SELECT 1 FROM messages
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind = ?4)",
            params![chat, sender, id, kind.as_str()],
            |r| r.get(0),
        )?)
    }

    /// A message as WhatsApp sent it, and its chat.
    pub fn raw_message(&self, row: i64) -> Result<Option<(String, Vec<u8>)>> {
        Ok(self
            .conn
            .one(
                "SELECT chat_jid, raw FROM messages WHERE row = ?1 AND raw IS NOT NULL",
                [row],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// One of our own messages, as plugins see it.
    pub fn sent_message(&self, row: i64) -> Result<Option<SentMessage>> {
        Ok(self
            .conn
            .one(
                "SELECT chat_jid, msg_id, ts, kind, body FROM messages
                 WHERE row = ?1 AND from_me = 1",
                [row],
                |r| {
                    let kind: String = r.get(3)?;
                    Ok(SentMessage {
                        chat: r.get(0)?,
                        id: r.get(1)?,
                        ts: r.get(2)?,
                        kind: Kind::parse(&kind),
                        text: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// How many bytes of downloaded media are kept.
    pub fn media_bytes(&self) -> Result<u64> {
        let bytes: i64 = self
            .conn
            .one("SELECT bytes FROM media_usage", [], |r| r.get(0))?;
        Ok(bytes.try_into()?)
    }

    /// The names we know people by, under every jid they go by: WhatsApp
    /// lists blocked people by linked id.
    pub fn blocked_names(&self) -> Result<std::collections::HashMap<String, String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT jid, COALESCE(full_name, push_name, jid) FROM contacts
             UNION ALL
             SELECT a.alias, COALESCE(ct.full_name, ct.push_name, a.canonical)
             FROM aliases a LEFT JOIN contacts ct ON ct.jid = a.canonical",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut names = std::collections::HashMap::new();
        for row in rows {
            let (jid, name) = row?;
            // A name that is only a jid reads as its phone number.
            let name = if name.contains('@') {
                display_jid(&name)
            } else {
                name
            };
            names.insert(jid, name);
        }
        Ok(names)
    }

    pub fn chat_name(&self, jid: &str) -> Result<String> {
        let name: Option<String> = self
            .conn
            .one(
                "SELECT COALESCE(c.name, ct.full_name, ct.push_name)
                 FROM (SELECT ?1 AS jid) q
                 LEFT JOIN chats c ON c.jid = q.jid
                 LEFT JOIN contacts ct ON ct.jid = q.jid",
                [jid],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(name.unwrap_or_else(|| display_jid(jid)))
    }
}

/// Writes inside one transaction. Every write is idempotent: replaying the
/// same event twice leaves the same result.
pub struct Writer<'a> {
    tx: &'a rusqlite::Transaction<'a>,
}

impl Writer<'_> {
    pub fn once_key(&self, chat: &str, sender: &str, id: &str) -> Result<Option<MediaKey>> {
        let chat = self.resolve(chat)?;
        let sender = self.resolve(sender)?;
        Ok(self
            .tx
            .one(
                "SELECT row FROM messages WHERE chat_jid=?1 AND sender_jid=?2 AND msg_id=?3
             AND from_me=0 AND kind='view_once' AND raw IS NULL",
                params![chat, sender, id],
                |r| {
                    Ok(MediaKey {
                        row: r.get(0)?,
                        chat: chat.clone(),
                        sender: sender.clone(),
                        id: id.to_owned(),
                    })
                },
            )
            .optional()?)
    }

    pub fn is_unopened(&self, key: &MediaKey) -> Result<bool> {
        Ok(self.once_key(&key.chat, &key.sender, &key.id)?.as_ref() == Some(key))
    }

    /// An exact match matters both before and after the network wait.
    fn has_media(&self, key: &MediaKey) -> Result<bool> {
        Ok(self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM messages
             WHERE row = ?1 AND chat_jid = ?2 AND sender_jid = ?3 AND msg_id = ?4
               AND kind IN ('image','sticker','video','document','voice','audio') AND raw IS NOT NULL)",
            params![key.row, key.chat, key.sender, key.id],
            |r| r.get(0),
        )?)
    }

    pub fn media_source(&self, key: &MediaKey) -> Result<Option<MediaSource>> {
        if !self.has_media(key)? {
            return Ok(None);
        }
        if let Some(data) = self.upload_bytes(key)? {
            return Ok(Some(MediaSource::Cached(data)));
        }
        // Use a sequence rather than wall time so hits in the same tick
        // are ordered and clock changes have no effect.
        let hit = self.tx.run(
            "UPDATE media_cache SET used = (SELECT MAX(used) + 1 FROM media_cache)
             WHERE row = ?1",
            [key.row],
        )?;
        let source = if hit == 1 {
            self.tx.one(
                "SELECT data FROM media_cache WHERE row = ?1",
                [key.row],
                |r| Ok(MediaSource::Cached(r.get(0)?)),
            )?
        } else {
            self.tx
                .one("SELECT raw FROM messages WHERE row = ?1", [key.row], |r| {
                    Ok(MediaSource::Original(r.get(0)?))
                })?
        };
        Ok(Some(source))
    }

    /// The HD copy, if there is one: downloaded, or where to get it.
    pub fn hd_source(&self, key: &MediaKey) -> Result<Option<MediaSource>> {
        if !self.has_media(key)? {
            return Ok(None);
        }
        let hd: Option<Vec<u8>> =
            self.tx
                .one("SELECT hd FROM messages WHERE row = ?1", [key.row], |r| {
                    r.get(0)
                })?;
        let Some(hd) = hd else { return Ok(None) };
        let here: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM media_cache WHERE row = ?1 AND hd)",
            [key.row],
            |r| r.get(0),
        )?;
        if here {
            return self.media_source(key);
        }
        Ok(Some(MediaSource::Original(hd)))
    }

    /// False means the message went away while the download was running.
    pub fn cache_media(&self, key: &MediaKey, data: &[u8], cap: i64) -> Result<bool> {
        self.cache(key, data, cap, false)
    }

    /// The same for an HD copy, which takes the standard one's place.
    pub fn cache_hd(&self, key: &MediaKey, data: &[u8], cap: i64) -> Result<bool> {
        self.cache(key, data, cap, true)
    }

    fn cache(&self, key: &MediaKey, data: &[u8], cap: i64, hd: bool) -> Result<bool> {
        if !self.has_media(key)? {
            return Ok(false);
        }
        if !data.is_empty() && data.len() as i64 <= cap {
            self.tx.run(
                "INSERT INTO media_cache (row, used, data, hd)
                 VALUES (?1, (SELECT COALESCE(MAX(used), 0) + 1 FROM media_cache), ?2, ?3)
                 ON CONFLICT (row) DO UPDATE SET
                     used = excluded.used, data = excluded.data, hd = excluded.hd
                 WHERE excluded.hd >= media_cache.hd",
                params![key.row, data, hd],
            )?;
            self.trim_media(cap)?;
        }
        Ok(true)
    }

    /// Keep the newest prefix that fits, also when the cap drops at startup.
    pub fn trim_media(&self, cap: i64) -> Result<()> {
        if cap <= 0 {
            self.tx.run("DELETE FROM media_cache", [])?;
            return Ok(());
        }
        let bytes: i64 = self
            .tx
            .one("SELECT bytes FROM media_usage", [], |r| r.get(0))?;
        if bytes <= cap {
            return Ok(());
        }
        // Walk the oldest end of media_by_use only until enough space is
        // free. 'used' is a sequence, so this removes exactly that prefix.
        let cutoff: i64 = self.tx.one(
            "SELECT used FROM (
                 SELECT used, SUM(length(data)) OVER (ORDER BY used) AS freed
                 FROM media_cache
             ) WHERE freed >= ?1 LIMIT 1",
            [bytes - cap],
            |r| r.get(0),
        )?;
        self.tx
            .run("DELETE FROM media_cache WHERE used <= ?1", [cutoff])?;
        Ok(())
    }

    /// Map a jid to its canonical form if an alias is known.
    pub fn resolve(&self, jid: &str) -> Result<String> {
        if jid == ME {
            return Ok(ME.to_owned());
        }
        let canonical: Option<String> = self
            .tx
            .one(
                "SELECT canonical FROM aliases WHERE alias = ?1",
                [jid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(canonical.unwrap_or_else(|| jid.to_owned()))
    }

    /// Record that `alias` and `canonical` are the same identity, and fold
    /// anything stored under the alias into the canonical record.
    pub fn add_alias(&self, alias: &str, canonical: &str) -> Result<()> {
        let canonical = self.resolve(canonical)?;
        let alias_now = self.resolve(alias)?;
        if alias == canonical || alias_now == canonical {
            return Ok(());
        }
        self.tx.run(
            "INSERT INTO aliases (alias, canonical) VALUES (?1, ?2)
             ON CONFLICT (alias) DO UPDATE SET canonical = excluded.canonical",
            params![alias, canonical],
        )?;
        // Anything that pointed at the alias now points at the canonical id.
        self.tx.run(
            "UPDATE aliases SET canonical = ?2 WHERE canonical = ?1",
            params![alias, canonical],
        )?;
        self.merge_chat(alias, &canonical)?;
        // Senders in groups: drop duplicates first, then rename the rest.
        self.tx.run(
            "DELETE FROM messages WHERE sender_jid = ?1 AND EXISTS (
                 SELECT 1 FROM messages o WHERE o.chat_jid = messages.chat_jid
                   AND o.sender_jid = ?2 AND o.msg_id = messages.msg_id)",
            params![alias, canonical],
        )?;
        self.tx.run(
            "UPDATE messages SET sender_jid = ?2 WHERE sender_jid = ?1",
            params![alias, canonical],
        )?;
        self.merge_deletions(alias, &canonical)?;
        self.tx.run(
            "INSERT INTO contacts (jid, full_name, push_name)
             SELECT ?2, full_name, push_name FROM contacts WHERE jid = ?1
             ON CONFLICT (jid) DO UPDATE SET
                 full_name = COALESCE(contacts.full_name, excluded.full_name),
                 push_name = COALESCE(contacts.push_name, excluded.push_name)",
            params![alias, canonical],
        )?;
        Ok(())
    }

    /// A deletion can precede the chat itself. Replay it after normalizing
    /// both chat and sender, regardless of which identity held the message.
    fn merge_deletions(&self, from: &str, to: &str) -> Result<()> {
        for table in ["hidden", "tombstones"] {
            let mut stmt = self.tx.prepare_cached(&format!(
                "SELECT chat_jid, sender_jid, msg_id FROM {table}
                 WHERE chat_jid = ?1 OR sender_jid = ?1 OR chat_jid = ?2 OR sender_jid = ?2"
            ))?;
            let markers = stmt
                .query_map(params![from, to], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if markers.is_empty() {
                continue;
            }
            self.tx.run(
                &format!("DELETE FROM {table} WHERE chat_jid = ?1 OR sender_jid = ?1"),
                [from],
            )?;
            for (chat, sender, id) in markers {
                if table == "hidden" {
                    self.hide(&chat, &sender, sender == ME, &id)?;
                } else {
                    self.revoke(&chat, &sender, sender == ME, &id)?;
                }
            }
        }
        Ok(())
    }

    fn merge_chat(&self, from: &str, to: &str) -> Result<()> {
        self.merge_kept(from, to)?;
        let exists: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM chats WHERE jid = ?1)",
            [from],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(());
        }
        self.tx.run(
            "INSERT INTO chats (jid, name, last_ts, unread, pinned, archived, cleared_ts,
                 read_upto, read_at, marked_at, background, draft, muted_until)
             SELECT ?2, name, last_ts, unread, pinned, archived, cleared_ts,
                 read_upto, read_at, marked_at, background, draft, muted_until FROM chats WHERE jid = ?1
             ON CONFLICT (jid) DO UPDATE SET
                 name = COALESCE(chats.name, excluded.name),
                 last_ts = MAX(chats.last_ts, excluded.last_ts),
                 unread = chats.unread + excluded.unread,
                 pinned = MAX(chats.pinned, excluded.pinned),
                 archived = MIN(chats.archived, excluded.archived),
                 cleared_ts = MAX(chats.cleared_ts, excluded.cleared_ts),
                 read_upto = MAX(chats.read_upto, excluded.read_upto),
                 read_at = MAX(chats.read_at, excluded.read_at),
                 marked_at = CASE WHEN MAX(chats.read_at, excluded.read_at) >
                                       MAX(chats.marked_at, excluded.marked_at)
                                  THEN 0 ELSE MAX(chats.marked_at, excluded.marked_at) END,
                 draft = COALESCE(chats.draft, excluded.draft),
                 muted_until = CASE WHEN -1 IN (chats.muted_until, excluded.muted_until)
                                    THEN -1 ELSE MAX(chats.muted_until, excluded.muted_until) END,
                 background = COALESCE(chats.background, excluded.background)",
            params![from, to],
        )?;
        self.tx.run(
            "DELETE FROM messages WHERE chat_jid = ?1 AND EXISTS (
                 SELECT 1 FROM messages o WHERE o.chat_jid = ?2
                   AND o.sender_jid = messages.sender_jid AND o.msg_id = messages.msg_id)",
            params![from, to],
        )?;
        self.tx.run(
            "UPDATE messages SET chat_jid = ?2 WHERE chat_jid = ?1",
            params![from, to],
        )?;
        self.tx.run(
            "UPDATE security_changes SET chat_jid = ?2 WHERE chat_jid = ?1",
            params![from, to],
        )?;
        self.tx.run("DELETE FROM chats WHERE jid = ?1", [from])?;
        // Each side may have known about reading the other didn't.
        self.clamp_unread(to)
    }

    /// Create the chat if needed and update the fields that are given.
    pub fn upsert_chat(
        &self,
        jid: &str,
        name: Option<&str>,
        unread: Option<u32>,
        pinned: Option<bool>,
        archived: Option<bool>,
    ) -> Result<()> {
        let jid = self.resolve(jid)?;
        self.tx.run(
            "INSERT INTO chats (jid, name, unread, pinned, archived)
             VALUES (?1, ?2, COALESCE(?3, 0), COALESCE(?4, 0), COALESCE(?5, 0))
             ON CONFLICT (jid) DO UPDATE SET
                 name = COALESCE(excluded.name, chats.name),
                 unread = COALESCE(?3, chats.unread),
                 pinned = COALESCE(?4, chats.pinned),
                 archived = COALESCE(?5, chats.archived)",
            params![
                jid,
                name.filter(|n| !n.is_empty()),
                unread,
                pinned,
                archived
            ],
        )?;
        Ok(())
    }

    pub fn set_contact(
        &self,
        jid: &str,
        full_name: Option<&str>,
        push_name: Option<&str>,
    ) -> Result<()> {
        let jid = self.resolve(jid)?;
        let full = full_name.filter(|n| !n.is_empty());
        let push = push_name.filter(|n| !n.is_empty());
        if full.is_none() && push.is_none() {
            return Ok(());
        }
        self.tx.run(
            "INSERT INTO contacts (jid, full_name, push_name) VALUES (?1, ?2, ?3)
             ON CONFLICT (jid) DO UPDATE SET
                 full_name = COALESCE(excluded.full_name, contacts.full_name),
                 push_name = COALESCE(excluded.push_name, contacts.push_name)
             -- Every message brings its sender's name. The same one again must
             -- not count as a change, or each reloads whatever chat is open.
             WHERE COALESCE(excluded.full_name, contacts.full_name) IS NOT contacts.full_name
                OR COALESCE(excluded.push_name, contacts.push_name) IS NOT contacts.push_name",
            params![jid, full, push],
        )?;
        Ok(())
    }

    /// Store a message once. A tombstone gets a placeholder, but its
    /// original content must never be treated as a new message.
    pub fn insert_message(&self, m: &NewMessage) -> Result<bool> {
        let chat = self.resolve(&m.chat_jid)?;
        let sender = if m.from_me {
            ME.to_owned()
        } else {
            self.resolve(&m.sender_jid)?
        };
        let hidden: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM hidden
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3)",
            params![chat, sender, m.msg_id],
            |r| r.get(0),
        )?;
        let cleared: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM chats WHERE jid = ?1 AND cleared_ts >= ?2)",
            params![chat, m.ts],
            |r| r.get(0),
        )?;
        let expires = self.expiry_of(&chat, m.ts, m.raw.as_deref())?;
        // The phone may send again what has disappeared.
        let gone = expires.is_some_and(|at| at <= chrono::Utc::now().timestamp())
            && !self.is_kept(&chat, &m.msg_id)?;
        if hidden || cleared || gone {
            return Ok(false);
        }
        if m.kind == Kind::Call && self.has_call_line(&chat, m)? {
            return Ok(false);
        }
        let revoked: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM tombstones
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3)",
            params![chat, sender, m.msg_id],
            |r| r.get(0),
        )?;
        let (kind, body, raw) = if revoked {
            (Kind::Deleted, None, None)
        } else if m.kind == Kind::ViewOnce {
            (Kind::ViewOnce, None, None)
        } else {
            (m.kind, m.body.clone(), m.raw.as_deref())
        };
        // The HD copy of a photo that's already here goes into it.
        let twin = raw
            .filter(|_| matches!(kind, Kind::Image | Kind::Video))
            .and_then(crate::wa::twin_of);
        if let (Some((parent, better)), Some(raw)) = (&twin, raw)
            && self.join_twin(&chat, &sender, parent, &m.msg_id, better.then_some(raw))?
        {
            return Ok(false);
        }
        let quote = m
            .quote
            .as_ref()
            .filter(|_| !matches!(kind, Kind::ViewOnce | Kind::Deleted));
        let quote_sender = match quote.and_then(|q| q.sender.as_deref()) {
            Some(ME) => Some(ME.to_owned()),
            Some(jid) if self.is_me(jid)? => Some(ME.to_owned()),
            Some(jid) => Some(self.resolve(jid)?),
            None => None,
        };
        let inserted = self.tx.run(
            "INSERT INTO messages (chat_jid, sender_jid, msg_id, from_me, ts, kind, body, status, raw,
                                   reply_id, reply_sender, reply_preview, forwarded, twin_of,
                                   reply_chat, expires)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT (chat_jid, sender_jid, msg_id) DO NOTHING",
            params![
                chat,
                sender,
                m.msg_id,
                m.from_me,
                m.ts,
                kind.as_str(),
                body,
                m.status as i64,
                raw,
                quote.map(|q| &q.msg_id),
                quote_sender,
                quote.map(|q| &q.preview),
                m.forwarded,
                twin.as_ref().map(|(parent, _)| parent),
                quote.and_then(|q| q.chat.as_ref()).filter(|c| **c != chat),
                expires,
            ],
        )? == 1;
        if !inserted && !revoked && kind == Kind::ViewOnce {
            // A more complete copy can reveal that an old import was private.
            self.tx.run(
                "UPDATE messages SET kind = 'view_once', raw = NULL, body = NULL,
                     reply_id = NULL, reply_sender = NULL, reply_preview = NULL, reply_chat = NULL,
                     edited = 0
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind != 'deleted'",
                params![chat, sender, m.msg_id],
            )?;
        } else if !inserted && !revoked {
            // Seen again (e.g. history after a live copy): fill in what the
            // stored copy lacks, and upgrade a type wasabi couldn't read before.
            self.tx.run(
                "UPDATE messages SET
                     expires = COALESCE(expires, ?7),
                     raw = COALESCE(raw, ?4),
                     kind = CASE WHEN kind = 'unsupported' THEN ?5 ELSE kind END,
                     body = CASE WHEN kind = 'unsupported' THEN ?6 ELSE body END
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind NOT IN ('deleted', 'view_once')
                     AND (raw IS NULL AND ?4 IS NOT NULL OR kind = 'unsupported')",
                params![chat, sender, m.msg_id, raw, kind.as_str(), body, expires],
            )?;
        }
        if inserted {
            let unread = m.count_unread && !m.from_me && !self.is_read(&chat, m.ts)?;
            self.tx.run(
                "INSERT INTO chats (jid, last_ts, unread) VALUES (?1, ?2, ?3)
                 ON CONFLICT (jid) DO UPDATE SET
                     last_ts = MAX(chats.last_ts, excluded.last_ts),
                     unread = chats.unread + excluded.unread",
                params![chat, m.ts, i64::from(unread)],
            )?;
            // Replying from the phone reads what came before. Only live:
            // history carries the phone's own count.
            if m.count_unread && m.from_me && !is_update(&chat) {
                self.read_upto(&chat, m.ts - 1, m.ts)?;
            }
            if m.from_me {
                self.settle_receipts(&chat, &m.msg_id)?;
            }
            // Its other copies may have come first.
            let waiting: Vec<(String, Vec<u8>)> = self
                .tx
                .prepare_cached(
                    "SELECT msg_id, raw FROM messages WHERE chat_jid = ?1 AND sender_jid = ?2
                         AND twin_of = ?3 AND raw IS NOT NULL",
                )?
                .query_map(params![chat, sender, m.msg_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            for (id, raw) in waiting {
                let better = crate::wa::twin_of(&raw).is_some_and(|(_, better)| better);
                if self.join_twin(&chat, &sender, &m.msg_id, &id, better.then_some(&raw))? && unread
                {
                    // Both were counted.
                    self.tx.run(
                        "UPDATE chats SET unread = MAX(unread - 1, 1) WHERE jid = ?1",
                        [&chat],
                    )?;
                }
            }
        }
        Ok(inserted && !revoked)
    }

    /// Whether this call already has its line: wasabi writes one for the
    /// calls it sees, and WhatsApp may send its own for the same call.
    fn has_call_line(&self, chat: &str, m: &NewMessage) -> Result<bool> {
        let ours = m.msg_id.starts_with(crate::calls::RECORD_ID);
        let body = m.body.as_deref().unwrap_or_default();
        let mut others = self.tx.prepare_cached(
            "SELECT ts, COALESCE(body, '') FROM messages
             WHERE chat_jid = ?1 AND kind = 'call' AND from_me = ?2
                 AND (msg_id LIKE 'call:%') != ?3",
        )?;
        let mut rows = others.query(params![chat, m.from_me, ours])?;
        while let Some(row) = rows.next()? {
            if crate::calls::same_record(row.get(0)?, &row.get::<_, String>(1)?, m.ts, body) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Make message `id` part of `parent`, which it is another copy of:
    /// `better` is kept there as its HD copy. False, changing nothing, if
    /// the parent isn't here.
    fn join_twin(
        &self,
        chat: &str,
        sender: &str,
        parent: &str,
        id: &str,
        better: Option<&[u8]>,
    ) -> Result<bool> {
        let found: Option<i64> = self
            .tx
            .one(
                "SELECT row FROM messages WHERE chat_jid = ?1 AND sender_jid = ?2
                     AND msg_id = ?3 AND msg_id != ?4
                     AND kind IN ('image', 'video', 'deleted')",
                params![chat, sender, parent, id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(row) = found else {
            return Ok(false);
        };
        if let Some(better) = better {
            self.tx.run(
                "UPDATE messages SET hd = ?2
                 WHERE row = ?1 AND kind != 'deleted' AND hd IS NOT ?2",
                params![row, better],
            )?;
        }
        // What was said about the copy was about the photo.
        for sql in [
            "UPDATE OR IGNORE reactions SET msg_id = ?3 WHERE chat_jid = ?1 AND msg_id = ?2",
            "UPDATE OR IGNORE stars SET msg_id = ?3 WHERE chat_jid = ?1 AND msg_id = ?2",
            "UPDATE messages SET reply_id = ?3 WHERE chat_jid = ?1 AND reply_id = ?2",
        ] {
            self.tx.run(sql, params![chat, id, parent])?;
        }
        self.tx.run(
            "DELETE FROM messages WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3",
            params![chat, sender, id],
        )?;
        Ok(true)
    }

    /// Join the pairs saved before wasabi knew about them.
    pub fn join_twins(&self) -> Result<()> {
        let mut twins = Vec::new();
        let mut read = self.tx.prepare_cached(
            "SELECT row, chat_jid, sender_jid, msg_id, raw FROM messages
             WHERE kind IN ('image', 'video') AND raw IS NOT NULL",
        )?;
        let mut rows = read.query([])?;
        while let Some(r) = rows.next()? {
            let raw = r.get_ref(4)?.as_blob()?;
            if let Some((parent, better)) = crate::wa::twin_of(raw) {
                let better = better.then(|| raw.to_vec());
                let at: (i64, String, String, String) =
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                twins.push((at, parent, better));
            }
        }
        for ((row, chat, sender, id), parent, better) in twins {
            if !self.join_twin(&chat, &sender, &parent, &id, better.as_deref())? {
                self.tx.run(
                    "UPDATE messages SET twin_of = ?2 WHERE row = ?1",
                    params![row, parent],
                )?;
            }
        }
        Ok(())
    }

    /// The time and text of a message that a deletion would take away. None
    /// if it never arrived, is already deleted or is view-once.
    pub fn revocable(
        &self,
        chat: &str,
        sender: &str,
        from_me: bool,
        msg_id: &str,
    ) -> Result<Option<(i64, Option<String>)>> {
        let chat = self.resolve(chat)?;
        let sender = self.author(sender, from_me)?;
        Ok(self
            .tx
            .one(
                "SELECT ts, body FROM messages
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3
                   AND kind NOT IN ('deleted', 'view_once')",
                params![chat, sender, msg_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn is_deleted(&self, chat: &str, sender: &str, msg_id: &str) -> Result<bool> {
        let chat = self.resolve(chat)?;
        let sender = self.resolve(sender)?;
        Ok(self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM messages
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind = 'deleted')",
            params![chat, sender, msg_id],
            |r| r.get(0),
        )?)
    }

    /// Delete for everyone. Works whether or not the message has arrived yet.
    pub fn revoke(&self, chat: &str, sender: &str, from_me: bool, msg_id: &str) -> Result<()> {
        let chat = self.resolve(chat)?;
        let sender = self.author(sender, from_me)?;
        self.tx.run(
            "INSERT OR IGNORE INTO tombstones (chat_jid, sender_jid, msg_id) VALUES (?1, ?2, ?3)",
            params![chat, sender, msg_id],
        )?;
        // What plugins made of its text goes with the text. Not a second
        // time: what they say about the deletion stays.
        self.tx.run(
            "DELETE FROM plugin_shown
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND EXISTS (
                 SELECT 1 FROM messages WHERE chat_jid = ?1 AND sender_jid = ?2
                   AND msg_id = ?3 AND kind <> 'deleted')",
            params![chat, sender, msg_id],
        )?;
        self.tx.run(
            "UPDATE messages SET kind = 'deleted', body = NULL, raw = NULL, edited = 0,
                 reply_id = NULL, reply_sender = NULL, reply_preview = NULL, reply_chat = NULL
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind != 'deleted'",
            params![chat, sender, msg_id],
        )?;
        Ok(())
    }

    /// Delete a message for me only: it goes, and stays gone.
    pub fn hide(&self, chat: &str, sender: &str, from_me: bool, msg_id: &str) -> Result<()> {
        let chat = self.resolve(chat)?;
        let sender = self.author(sender, from_me)?;
        self.tx.run(
            "INSERT OR IGNORE INTO hidden (chat_jid, sender_jid, msg_id) VALUES (?1, ?2, ?3)",
            params![chat, sender, msg_id],
        )?;
        self.tx.run(
            "DELETE FROM messages WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3",
            params![chat, sender, msg_id],
        )?;
        self.tx.run(
            "DELETE FROM plugin_shown WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3",
            params![chat, sender, msg_id],
        )?;
        // A different group member may have used the same id. Keep
        // annotations keyed only by (chat, id) while that message exists.
        if self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE chat_jid = ?1 AND msg_id = ?2)",
            params![chat, msg_id],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        for sql in [
            "DELETE FROM reactions WHERE chat_jid = ?1 AND msg_id = ?2",
            "DELETE FROM stars WHERE chat_jid = ?1 AND msg_id = ?2",
            "DELETE FROM pins WHERE chat_jid = ?1 AND msg_id = ?2",
        ] {
            self.tx.run(sql, params![chat, msg_id])?;
        }
        Ok(())
    }

    /// Star or unstar a message, whether or not it has arrived yet.
    pub fn set_starred(&self, chat: &str, msg_id: &str, starred: bool) -> Result<()> {
        let chat = self.resolve(chat)?;
        let sql = if starred {
            "INSERT OR IGNORE INTO stars (chat_jid, msg_id) VALUES (?1, ?2)"
        } else {
            "DELETE FROM stars WHERE chat_jid = ?1 AND msg_id = ?2"
        };
        self.tx.run(sql, params![chat, msg_id])?;
        Ok(())
    }

    /// Pin a message in its chat until `until` (Unix seconds), or unpin it
    /// with None. `ts` is when it was pinned: an older pin or unpin than the
    /// one stored doesn't undo it.
    pub fn set_pin(&self, chat: &str, msg_id: &str, ts: i64, until: Option<i64>) -> Result<()> {
        let chat = self.resolve(chat)?;
        // An unpin must also remember its time. Otherwise an older pin
        // replayed during sync would bring it back. Unpin wins a tie.
        self.tx.run(
            "INSERT INTO pins (chat_jid, msg_id, ts, until) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (chat_jid, msg_id) DO UPDATE SET ts = ?3, until = ?4
             WHERE ?3 > pins.ts OR (?3 = pins.ts AND ?4 = 0 AND pins.until != 0)",
            params![chat, msg_id, ts, until.unwrap_or(0)],
        )?;
        Ok(())
    }

    /// Replace a message's text with its edited version. Deleted messages stay deleted.
    pub fn edit(
        &self,
        chat: &str,
        sender: &str,
        from_me: bool,
        msg_id: &str,
        body: &str,
    ) -> Result<()> {
        let chat = self.resolve(chat)?;
        let sender = self.author(sender, from_me)?;
        self.tx.run(
            "UPDATE messages SET body = ?4, edited = 1
             WHERE chat_jid = ?1 AND sender_jid = ?2 AND msg_id = ?3 AND kind NOT IN ('deleted', 'view_once')",
            params![chat, sender, msg_id, body],
        )?;
        Ok(())
    }

    /// What's needed to address a stored message, and our current reaction
    /// to it (emoji, time), if any.
    pub fn message_target(&self, row: i64) -> Result<Option<MessageTarget>> {
        Ok(self
            .tx
            .one(
                "SELECT m.chat_jid, m.msg_id, m.sender_jid, m.from_me, r.emoji, r.ts, m.ts
                 FROM messages m
                 LEFT JOIN reactions r ON r.chat_jid = m.chat_jid AND r.msg_id = m.msg_id
                     AND r.reactor = 'me'
                 WHERE m.row = ?1",
                [row],
                |r| {
                    let emoji: Option<String> = r.get(4)?;
                    let ts: Option<i64> = r.get(5)?;
                    Ok(MessageTarget {
                        chat_jid: r.get(0)?,
                        msg_id: r.get(1)?,
                        sender_jid: r.get(2)?,
                        from_me: r.get(3)?,
                        ts: r.get(6)?,
                        mine: emoji.zip(ts),
                    })
                },
            )
            .optional()?)
    }

    /// Save a forward of a stored message, with its outbox entry. False if
    /// it can't be forwarded: deleted, view-once, or media whose original
    /// wasn't kept.
    pub fn queue_forward(&self, chat: &str, msg_id: &str, source: i64, ts: i64) -> Result<bool> {
        let found = self
            .tx
            .one(
                "SELECT kind, body, raw FROM messages WHERE row = ?1
                 AND NOT EXISTS(SELECT 1 FROM uploads WHERE row=?1)",
                [source],
                |r| {
                    Ok((
                        Kind::parse(&r.get::<_, String>(0)?),
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<Vec<u8>>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((kind, body, raw)) = found else {
            return Ok(false);
        };
        let sendable = match kind {
            Kind::Deleted | Kind::ViewOnce | Kind::Album => false,
            Kind::Text => raw.is_some() || body.is_some(),
            _ => raw.is_some(),
        };
        if !sendable {
            return Ok(false);
        }
        self.enqueue(&NewMessage {
            chat_jid: chat.to_owned(),
            sender_jid: ME.to_owned(),
            msg_id: msg_id.to_owned(),
            from_me: true,
            ts,
            kind,
            body,
            status: Status::Queued,
            count_unread: false,
            raw,
            quote: None,
            forwarded: true,
        })
        .map(|row| row.is_some())
    }

    /// Queue a stored sticker to `chat` as a new message (not a forward),
    /// reusing its file on WhatsApp's servers. False if it can't be sent.
    pub fn queue_sticker(&self, chat: &str, msg_id: &str, source: i64, ts: i64) -> Result<bool> {
        let raw = self
            .tx
            .one(
                "SELECT raw FROM messages WHERE row = ?1 AND kind = 'sticker'
                 AND NOT EXISTS(SELECT 1 FROM uploads WHERE row=?1)",
                [source],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()?
            .flatten();
        let Some(raw) = raw.as_deref().and_then(crate::wa::fresh_sticker) else {
            return Ok(false);
        };
        self.enqueue(&NewMessage {
            chat_jid: chat.to_owned(),
            sender_jid: ME.to_owned(),
            msg_id: msg_id.to_owned(),
            from_me: true,
            ts,
            kind: Kind::Sticker,
            body: None,
            status: Status::Queued,
            count_unread: false,
            raw: Some(raw),
            quote: None,
            forwarded: false,
        })
        .map(|row| row.is_some())
    }

    /// Keep (or with empty text, drop) a chat's unsent text.
    pub fn set_draft(&self, chat: &str, text: &str) -> Result<()> {
        let chat = self.resolve(chat)?;
        let text = Some(text).filter(|t| !t.trim().is_empty());
        self.tx.run(
            "UPDATE chats SET draft = ?2 WHERE jid = ?1",
            params![chat, text],
        )?;
        Ok(())
    }

    /// Give a chat its own background, or that of the other chats again.
    pub fn set_background(&self, chat: &str, colour: Option<ChatColour>) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "UPDATE chats SET background = ?2 WHERE jid = ?1",
            params![chat, colour.map(ChatColour::label)],
        )?;
        Ok(())
    }

    /// A chat's newest message, to tell WhatsApp how far an action reaches.
    pub fn last_message_target(&self, chat: &str) -> Result<Option<MessageTarget>> {
        let chat = self.resolve(chat)?;
        let row: Option<i64> = self
            .tx
            .one(
                "SELECT row FROM messages WHERE chat_jid = ?1 AND msg_id NOT LIKE 'call:%'
                 ORDER BY ts DESC, row DESC LIMIT 1",
                [chat],
                |r| r.get(0),
            )
            .optional()?;
        match row {
            Some(row) => self.message_target(row),
            None => Ok(None),
        }
    }

    /// Put our reaction back as it was, after a send that failed.
    pub fn restore_reaction(
        &self,
        chat: &str,
        msg_id: &str,
        previous: Option<&(String, i64)>,
    ) -> Result<()> {
        match previous {
            Some((emoji, ts)) => self.tx.run(
                "INSERT OR REPLACE INTO reactions (chat_jid, msg_id, reactor, emoji, ts)
                 VALUES (?1, ?2, 'me', ?3, ?4)",
                params![chat, msg_id, emoji, ts],
            )?,
            None => self.tx.run(
                "DELETE FROM reactions WHERE chat_jid = ?1 AND msg_id = ?2 AND reactor = 'me'",
                params![chat, msg_id],
            )?,
        };
        Ok(())
    }

    /// Keep whether a contact's Status is muted on the phone.
    pub fn set_status_muted(&self, jid: &str, muted: bool) -> Result<()> {
        let jid = self.resolve(jid)?;
        self.set_meta(&status_muted_key(&jid), if muted { "1" } else { "0" })
    }

    /// Note that a contact's security code changed, for the line in their
    /// chat. False if we have no chat with them, or it was just noted: the
    /// server and our own decrypting both report one change.
    pub fn security_changed(&self, user: &str, lid: Option<&str>, ts: i64) -> Result<bool> {
        for id in std::iter::once(user).chain(lid) {
            let chat = self.resolve(id)?;
            let known: bool = self.tx.one(
                "SELECT EXISTS (SELECT 1 FROM chats WHERE jid = ?1 AND last_ts > 0)",
                [&chat],
                |r| r.get(0),
            )?;
            if !known {
                continue;
            }
            let added = self.tx.run(
                "INSERT INTO security_changes (chat_jid, ts)
                 SELECT ?1, ?2 WHERE NOT EXISTS (
                     SELECT 1 FROM security_changes WHERE chat_jid = ?1 AND ts > ?2 - 600)",
                params![chat, ts],
            )?;
            return Ok(added == 1);
        }
        Ok(false)
    }

    /// Record someone's reaction to a message. An empty emoji removes it.
    /// Only the newest reaction per person counts, whatever order they
    /// arrive in. True if it is one they didn't already have there.
    pub fn react(
        &self,
        chat: &str,
        msg_id: &str,
        reactor: &str,
        reactor_is_me: bool,
        emoji: &str,
        ts_ms: i64,
    ) -> Result<bool> {
        let chat = self.resolve(chat)?;
        let reactor = if reactor_is_me || reactor == ME || self.is_me(reactor)? {
            ME.to_owned()
        } else {
            self.resolve(reactor)?
        };
        let before: Option<String> = self
            .tx
            .one(
                "SELECT emoji FROM reactions WHERE chat_jid = ?1 AND msg_id = ?2 AND reactor = ?3",
                params![chat, msg_id, reactor],
                |r| r.get(0),
            )
            .optional()?;
        let kept = self.tx.run(
            "INSERT INTO reactions (chat_jid, msg_id, reactor, emoji, ts)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (chat_jid, msg_id, reactor) DO UPDATE
             SET emoji = excluded.emoji, ts = excluded.ts
             WHERE excluded.ts >= reactions.ts",
            params![chat, msg_id, reactor, emoji, ts_ms],
        )?;
        Ok(kept == 1 && !emoji.is_empty() && before.as_deref() != Some(emoji))
    }

    /// Save a text message we're about to send, with its outbox entry.
    pub fn queue_text(
        &self,
        chat: &str,
        msg_id: &str,
        body: &str,
        ts: i64,
        reply_to: Option<i64>,
    ) -> Result<()> {
        self.queue_text_row(chat, msg_id, body, ts, reply_to)
            .map(|_| ())
    }

    fn queue_text_row(
        &self,
        chat: &str,
        msg_id: &str,
        body: &str,
        ts: i64,
        reply_to: Option<i64>,
    ) -> Result<Option<i64>> {
        let quote = match reply_to {
            Some(row) => self
                .tx
                .one(
                    "SELECT msg_id, sender_jid, kind, body, raw, chat_jid
                     FROM messages WHERE row = ?1",
                    [row],
                    |r| {
                        let mut kind = Kind::parse(&r.get::<_, String>(2)?);
                        let mut body: Option<String> = r.get(3)?;
                        // A business message stored before wasabi could read it.
                        if kind == Kind::Unsupported
                            && let Some(text) = r
                                .get_ref(4)?
                                .as_blob_or_null()?
                                .and_then(crate::wa::business_body)
                        {
                            (kind, body) = (Kind::Text, Some(text));
                        }
                        Ok(NewQuote {
                            msg_id: r.get(0)?,
                            sender: Some(r.get(1)?),
                            preview: preview(kind, body.as_deref()),
                            chat: Some(r.get(5)?),
                        })
                    },
                )
                .optional()?,
            None => None,
        };
        self.enqueue(&NewMessage {
            chat_jid: chat.to_owned(),
            sender_jid: ME.to_owned(),
            msg_id: msg_id.to_owned(),
            from_me: true,
            ts,
            kind: Kind::Text,
            body: Some(body.to_owned()),
            status: Status::Queued,
            count_unread: false,
            raw: None,
            quote,
            forwarded: false,
        })
    }

    /// Save an answer to the business message at `reply_to`: it shows as the
    /// chosen text and is sent as `response`.
    pub fn queue_response(
        &self,
        chat: &str,
        msg_id: &str,
        label: &str,
        ts: i64,
        reply_to: i64,
        response: &[u8],
    ) -> Result<()> {
        if let Some(row) = self.queue_text_row(chat, msg_id, label, ts, Some(reply_to))? {
            self.tx.run(
                "UPDATE messages SET raw = ?2 WHERE row = ?1",
                params![row, response],
            )?;
        }
        Ok(())
    }

    /// Save a message written here that isn't plain text, such as a business
    /// message or a contact: it shows as `body` and is sent as `raw`.
    pub fn queue_composed(
        &self,
        chat: &str,
        msg_id: &str,
        kind: Kind,
        body: &str,
        ts: i64,
        raw: &[u8],
    ) -> Result<()> {
        if let Some(row) = self.queue_text_row(chat, msg_id, body, ts, None)? {
            self.tx.run(
                "UPDATE messages SET raw = ?2, kind = ?3 WHERE row = ?1",
                params![row, raw, kind.as_str()],
            )?;
        }
        Ok(())
    }

    /// The local bubble, the file and its outbox entry commit together.
    pub fn queue_media(&self, message: &NewMessage, bytes: &[u8]) -> Result<()> {
        anyhow::ensure!(
            message.from_me
                && message.raw.is_some()
                && message.status == Status::Queued
                && matches!(
                    message.kind,
                    Kind::Image
                        | Kind::Album
                        | Kind::Sticker
                        | Kind::Document
                        | Kind::Voice
                        | Kind::Video
                )
                && bytes.is_empty() == (message.kind == Kind::Album),
            "invalid attachment"
        );
        let Some(row) = self.enqueue(message)? else {
            return Ok(());
        };
        if !bytes.is_empty() {
            self.tx.run(
                "INSERT INTO uploads(row,data) VALUES (?1,?2)",
                params![row, bytes],
            )?;
        }
        Ok(())
    }

    /// Only a new local message gets an outbox entry. Acknowledgements
    /// carry no chat, so our outgoing ids must be unique across chats.
    fn enqueue(&self, message: &NewMessage) -> Result<Option<i64>> {
        let known: bool = self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE sender_jid = 'me' AND msg_id = ?1)",
            [&message.msg_id],
            |r| r.get(0),
        )?;
        if known || !self.insert_message(message)? {
            return Ok(None);
        }
        let row = self.tx.one(
            "INSERT INTO outbox (row) SELECT row FROM messages
             WHERE sender_jid = 'me' AND msg_id = ?1 RETURNING row",
            [&message.msg_id],
            |r| r.get(0),
        )?;
        Ok(Some(row))
    }

    pub fn upload_bytes(&self, key: &MediaKey) -> Result<Option<Vec<u8>>> {
        Ok(self
            .tx
            .one(
                "SELECT u.data FROM uploads u JOIN messages m ON m.row=u.row
            WHERE m.row=?1 AND m.msg_id=?2 AND m.chat_jid=?3 AND m.sender_jid='me'",
                params![key.row, key.id, key.chat],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Commit CDN credentials before handing the message to WhatsApp.
    /// A deliberate retry can reuse them without uploading the file twice.
    pub fn uploaded(&self, key: &MediaKey, raw: &[u8], cap: i64) -> Result<()> {
        anyhow::ensure!(self.has_media(key)? && self.tx.run(
            "UPDATE messages SET raw=?2 WHERE row=?1 AND EXISTS(SELECT 1 FROM uploads WHERE row=?1)",
            params![key.row,raw])?==1,"attachment was removed");
        self.tx.run(
            "INSERT INTO media_cache(row,used,data)
            SELECT row,(SELECT COALESCE(MAX(used),0)+1 FROM media_cache),data FROM uploads
            WHERE row=?1 AND length(data)<=?2
            ON CONFLICT(row) DO UPDATE SET used=excluded.used, data=excluded.data, hd=0",
            params![key.row, cap],
        )?;
        self.tx.run("DELETE FROM uploads WHERE row=?1", [key.row])?;
        self.trim_media(cap)
    }

    /// Outbox messages not yet handed to WhatsApp, oldest first.
    pub fn outbox_pending(&self) -> Result<Vec<Outgoing>> {
        let mut st = self.tx.prepare_cached(
            "SELECT m.row, m.chat_jid, m.msg_id, COALESCE(m.body, ''),
                    m.reply_id, m.reply_sender, m.reply_preview, q.raw, m.forwarded, m.raw, m.kind,
                    (SELECT value FROM meta WHERE key = 'timer:' || m.chat_jid), m.reply_chat
             FROM outbox o
             CROSS JOIN messages m ON m.row = o.row
             LEFT JOIN messages q ON q.chat_jid = COALESCE(m.reply_chat, m.chat_jid)
                 AND q.sender_jid = m.reply_sender AND q.msg_id = m.reply_id
             WHERE o.attempted = 0 ORDER BY m.row",
        )?;
        let rows = st.query_map([], |r| {
            let reply_id: Option<String> = r.get(4)?;
            let reply_sender: Option<String> = r.get(5)?;
            let quote = match (reply_id, reply_sender) {
                (Some(msg_id), Some(sender)) => Some(OutQuote {
                    msg_id,
                    sender,
                    preview: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    raw: r.get(7)?,
                    chat: r.get(12)?,
                }),
                _ => None,
            };
            let (forward, media, response) =
                match (r.get::<_, bool>(8)?, r.get::<_, Option<Vec<u8>>>(9)?) {
                    // Everything else has a file to upload first.
                    (false, raw)
                        if !matches!(r.get::<_, String>(10)?.as_str(), "text" | "contact") =>
                    {
                        (None, raw, None)
                    }
                    (false, raw) => (None, None, raw),
                    (true, Some(raw)) => (Some(ForwardBody::Raw(raw)), None, None),
                    (true, None) => (Some(ForwardBody::Text), None, None),
                };
            Ok(Outgoing {
                row: r.get(0)?,
                chat_jid: r.get(1)?,
                msg_id: r.get(2)?,
                body: r.get(3)?,
                quote,
                forward,
                media,
                response,
                mentions: Vec::new(),
                expiration: r
                    .get::<_, Option<String>>(11)?
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
            })
        })?;
        let mut out: Vec<Outgoing> = rows.collect::<rusqlite::Result<_>>()?;
        drop(st);
        for m in &mut out {
            m.mentions = self.mentioned_members(&m.chat_jid, &m.body)?;
        }
        Ok(out)
    }

    /// The members of a group that `text` mentions as "@<number>".
    fn mentioned_members(&self, chat: &str, text: &str) -> Result<Vec<String>> {
        let users = mentioned_users(text);
        if users.is_empty() || !chat.ends_with("@g.us") {
            return Ok(Vec::new());
        }
        let mut st = self
            .tx
            .prepare_cached("SELECT jid FROM members WHERE chat_jid = ?1")?;
        let members = st
            .query_map([chat], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(members
            .into_iter()
            .filter(|jid| {
                let user = jid.split(['@', ':']).next().unwrap_or_default();
                users.contains(&user)
            })
            .collect())
    }

    /// Keep a poll's options, in order, and how many each voter may choose
    /// (0 for any).
    pub fn set_poll_options(
        &self,
        chat: &str,
        poll_id: &str,
        options: &[String],
        selectable: u32,
    ) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT OR REPLACE INTO polls (chat_jid, poll_id, selectable) VALUES (?1, ?2, ?3)",
            rusqlite::params![chat, poll_id, selectable],
        )?;
        let mut st = self.tx.prepare_cached(
            "INSERT OR REPLACE INTO poll_options (chat_jid, poll_id, ix, name) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (ix, name) in options.iter().enumerate() {
            st.execute(rusqlite::params![chat, poll_id, ix as i64, name])?;
        }
        Ok(())
    }

    /// The options a voter chose, by number; none takes their vote back. An
    /// older vote never replaces a newer one.
    pub fn poll_vote(
        &self,
        chat: &str,
        poll_id: &str,
        voter: &str,
        ts_ms: i64,
        choices: &[usize],
    ) -> Result<()> {
        let chat = self.resolve(chat)?;
        let voter = if voter == ME {
            ME.to_owned()
        } else {
            self.resolve(voter)?
        };
        let choices = choices
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",");
        self.tx.run(
            "INSERT INTO poll_votes (chat_jid, poll_id, voter, ts, choices) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (chat_jid, poll_id, voter) DO UPDATE
                 SET ts = excluded.ts, choices = excluded.choices
                 WHERE excluded.ts >= poll_votes.ts",
            rusqlite::params![chat, poll_id, voter, ts_ms, choices],
        )?;
        Ok(())
    }

    /// Polls whose options were never kept, with their stored originals.
    pub fn polls_without_options(&self) -> Result<Vec<(String, String, Vec<u8>)>> {
        let mut st = self.tx.prepare_cached(
            "SELECT m.chat_jid, m.msg_id, m.raw FROM messages m
             WHERE m.kind = 'poll' AND m.raw IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM poll_options o
                               WHERE o.chat_jid = m.chat_jid AND o.poll_id = m.msg_id)",
        )?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// A stored poll, for voting on it.
    pub fn poll_source(&self, row: i64) -> Result<Option<(MessageTarget, PollSource)>> {
        let Some(target) = self.message_target(row)? else {
            return Ok(None);
        };
        let raw: Option<Vec<u8>> = self
            .tx
            .one(
                "SELECT raw FROM messages WHERE row = ?1 AND kind = 'poll'",
                [row],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(raw.map(|raw| {
            let source = PollSource {
                raw,
                creator: target.sender_jid.clone(),
                from_me: target.from_me,
            };
            (target, source)
        }))
    }

    /// Keep an encrypted vote until its poll is known and it can be opened.
    pub fn pend_poll_vote(&self, vote: &PendingVote) -> Result<()> {
        let chat = self.resolve(&vote.chat_jid)?;
        let voter = if vote.voter == ME {
            ME.to_owned()
        } else {
            self.resolve(&vote.voter)?
        };
        self.tx.run(
            "INSERT OR IGNORE INTO poll_pending (chat_jid, poll_id, voter, ts, payload, iv)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![chat, vote.poll_id, voter, vote.ts_ms, vote.payload, vote.iv],
        )?;
        Ok(())
    }

    /// Take the pending votes whose polls are stored, with what opening them
    /// needs. Votes for polls not seen yet stay.
    pub fn take_poll_votes(&self) -> Result<Vec<(PendingVote, PollSource)>> {
        let mut st = self.tx.prepare_cached(
            "SELECT p.chat_jid, p.poll_id, p.voter, p.ts, p.payload, p.iv,
                    m.raw, m.sender_jid, m.from_me
             FROM poll_pending p
             -- In this order: there are few votes waiting, and usually none.
             CROSS JOIN messages m ON m.chat_jid = p.chat_jid AND m.msg_id = p.poll_id
                 AND m.kind = 'poll' AND m.raw IS NOT NULL",
        )?;
        let taken = st
            .query_map([], |r| {
                Ok((
                    PendingVote {
                        chat_jid: r.get(0)?,
                        poll_id: r.get(1)?,
                        voter: r.get(2)?,
                        ts_ms: r.get(3)?,
                        payload: r.get(4)?,
                        iv: r.get(5)?,
                    },
                    PollSource {
                        raw: r.get(6)?,
                        creator: r.get(7)?,
                        from_me: r.get(8)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(st);
        for (v, _) in &taken {
            self.tx.run(
                "DELETE FROM poll_pending
                 WHERE chat_jid = ?1 AND poll_id = ?2 AND voter = ?3 AND ts = ?4",
                rusqlite::params![v.chat_jid, v.poll_id, v.voter, v.ts_ms],
            )?;
        }
        Ok(taken)
    }

    /// Keep what a group says about itself, members included.
    pub fn set_group(&self, chat: &str, facts: &GroupFacts) -> Result<()> {
        self.tx.run(
            "INSERT INTO groups (chat_jid, description, created, creator) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (chat_jid) DO UPDATE SET description = excluded.description,
                 created = excluded.created, creator = excluded.creator",
            rusqlite::params![chat, facts.description, facts.created, facts.creator],
        )?;
        if let Some(subject) = &facts.subject {
            self.upsert_chat(chat, Some(subject), None, None, None)?;
        }
        if let Some((timer, locked)) = facts.settings {
            self.set_timer(chat, timer)?;
            self.set_group_locked(chat, locked)?;
        }
        self.set_members(chat, &facts.members)
    }

    /// Keep what a plugin asked about showing a message; the latest from
    /// each plugin wins.
    pub fn plugin_shown(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
        plugin: &str,
        shown: &crate::plugins::Shown,
    ) -> Result<()> {
        use crate::plugins::Shown;
        let (hide, replace, note) = match shown {
            Shown::Hide => (true, None, None),
            Shown::Replace(text) => (false, Some(text.as_str()), None),
            Shown::Note(text) => (false, None, Some(text.as_str())),
        };
        self.tx.run(
            "INSERT OR REPLACE INTO plugin_shown (chat_jid, sender_jid, msg_id, plugin, hide, replace, note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![chat, sender, msg_id, plugin, hide, replace, note],
        )?;
        Ok(())
    }

    /// A group we just made or joined: list it, as of `ts`, before any
    /// message arrives.
    pub fn joined(&self, chat: &str, ts: i64) -> Result<()> {
        self.upsert_chat(chat, None, None, None, None)?;
        self.tx.run(
            "UPDATE chats SET last_ts = MAX(last_ts, ?2) WHERE jid = ?1",
            rusqlite::params![chat, ts],
        )?;
        Ok(())
    }

    /// Replace a group's member list: each member and whether they're an
    /// admin.
    pub fn set_members(&self, chat: &str, members: &[(String, bool)]) -> Result<()> {
        self.tx
            .run("DELETE FROM members WHERE chat_jid = ?1", [chat])?;
        let mut st = self.tx.prepare_cached(
            "INSERT OR IGNORE INTO members (chat_jid, jid, admin) VALUES (?1, ?2, ?3)",
        )?;
        for (jid, admin) in members {
            st.execute(rusqlite::params![chat, jid, admin])?;
        }
        Ok(())
    }

    /// Record that a send is being handed to WhatsApp. From here on a crash
    /// leaves its fate unknown, so it's never resent automatically.
    pub fn mark_attempted(&self, row: i64) -> Result<()> {
        self.tx
            .run("UPDATE outbox SET attempted = 1 WHERE row = ?1", [row])?;
        self.start_timer(row)
    }

    /// The server accepted (`ok`) or rejected one of our messages. True if
    /// one that was waiting here has now gone out.
    pub fn server_ack(&self, msg_id: &str, ok: bool) -> Result<bool> {
        let row: Option<i64> = self
            .tx
            .one(
                "SELECT o.row FROM outbox o JOIN messages m ON m.row = o.row
                 WHERE m.sender_jid = 'me' AND m.msg_id = ?1",
                [msg_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(row) = row {
            self.finish(row, if ok { Status::Sent } else { Status::Failed })?;
        }
        Ok(ok && row.is_some())
    }

    /// Take a message out of the outbox with its final status.
    pub fn finish(&self, row: i64, status: Status) -> Result<()> {
        let current: i64 =
            self.tx
                .one("SELECT status FROM messages WHERE row = ?1", [row], |r| {
                    r.get(0)
                })?;
        if Status::from_i64(current).can_advance_to(status) {
            self.tx.run(
                "UPDATE messages SET status = ?2 WHERE row = ?1",
                params![row, status as i64],
            )?;
        }
        self.tx.run("DELETE FROM outbox WHERE row = ?1", [row])?;
        Ok(())
    }

    /// Put a failed or unknown message of ours back in the outbox. It keeps
    /// its id, so if the first send did arrive, recipients see it only once.
    pub fn requeue(&self, row: i64) -> Result<bool> {
        let changed = self.tx.run(
            "UPDATE messages SET status = ?2
             WHERE row = ?1 AND sender_jid = 'me' AND kind IN ('text','image','video','sticker','document','voice','album','audio') AND status IN (?3, ?4)",
            params![
                row,
                Status::Queued as i64,
                Status::Failed as i64,
                Status::Unknown as i64
            ],
        )? == 1;
        if changed {
            self.tx.run(
                "INSERT INTO outbox (row) VALUES (?1)
                 ON CONFLICT (row) DO UPDATE SET attempted = 0",
                [row],
            )?;
        }
        Ok(changed)
    }

    /// Clear a chat's unread count. Returns the unread messages as
    /// (sender, id) pairs, for read receipts.
    pub fn take_unread(&self, chat: &str) -> Result<Vec<(String, String)>> {
        let chat = self.resolve(chat)?;
        let unread: i64 = self
            .tx
            .one("SELECT unread FROM chats WHERE jid = ?1", [&chat], |r| {
                r.get(0)
            })
            .optional()?
            .unwrap_or(0);
        if unread <= 0 {
            return Ok(Vec::new());
        }
        let ids = self
            .tx
            .prepare_cached(
                "SELECT sender_jid, msg_id FROM messages
                 WHERE chat_jid = ?1 AND from_me = 0
                 ORDER BY ts DESC, row DESC LIMIT ?2",
            )?
            .query_map(params![chat, unread], |r| Ok((r.get(0)?, r.get(1)?)))?
            // Our own call lines are counted, but aren't messages to
            // send receipts for.
            .filter(|r: &rusqlite::Result<(String, String)>| {
                !matches!(r, Ok((_, id)) if id.starts_with(crate::calls::RECORD_ID))
            })
            .collect::<rusqlite::Result<_>>()?;
        self.tx
            .run("UPDATE chats SET unread = 0 WHERE jid = ?1", [&chat])?;
        // Remember it, so a later history sync can't bring the count back.
        if !is_update(&chat) {
            self.tx.run(
                "UPDATE chats SET marked_at = 0, read_at = MAX(read_at, ?2),
                     read_upto = MAX(read_upto, COALESCE(
                         (SELECT MAX(ts) FROM messages WHERE chat_jid = ?1), 0))
                 WHERE jid = ?1",
                params![chat, chrono::Utc::now().timestamp()],
            )?;
        }
        Ok(ids)
    }

    /// Another of our devices read these messages at `at`. It may say so
    /// before the messages arrive: then everything up to `at` is read.
    pub fn read_elsewhere(&self, chat: &str, ids: &[String], at: i64) -> Result<()> {
        let chat = self.resolve(chat)?;
        let mut newest = 0;
        for id in ids {
            let ts: Option<i64> = self.tx.one(
                "SELECT MAX(ts) FROM messages WHERE chat_jid = ?1 AND msg_id = ?2",
                params![chat, id],
                |r| r.get(0),
            )?;
            let Some(ts) = ts else {
                newest = at;
                break;
            };
            newest = newest.max(ts);
        }
        self.read_upto(&chat, newest, at)
    }

    /// Everything up to the message time `upto` was read at `at`. This only
    /// ever lowers the unread count.
    pub fn read_upto(&self, chat: &str, upto: i64, at: i64) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT INTO chats (jid) VALUES (?1) ON CONFLICT (jid) DO NOTHING",
            [&chat],
        )?;
        self.tx.run(
            "UPDATE chats SET read_upto = MAX(read_upto, ?2), read_at = MAX(read_at, ?3),
                 marked_at = CASE WHEN marked_at > ?3 THEN marked_at ELSE 0 END
             WHERE jid = ?1",
            params![chat, upto, at],
        )?;
        self.clamp_unread(&chat)
    }

    /// Lower a chat's unread count to what is newer than what was read. It
    /// stays where it is when the history we hold doesn't reach back that
    /// far, as then we can't tell how many of the unread are newer. A mark
    /// made by hand keeps one.
    pub fn clamp_unread(&self, chat: &str) -> Result<()> {
        let state = self
            .tx
            .one(
                "SELECT unread, read_upto, marked_at > 0 FROM chats
                 WHERE jid = ?1 AND read_upto > 0 AND unread > 0",
                [chat],
                |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((unread, upto, marked)) = state else {
            return Ok(());
        };
        let newer = self.incoming_after(chat, upto, unread)?;
        if newer == unread {
            return Ok(());
        }
        // A reply from the phone reads through the preceding second.
        if newer > 0
            && !self.tx.one(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE chat_jid = ?1
                 AND ts <= ?2 + 1 AND ts <= ?2 + from_me)",
                params![chat, upto],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(());
        }
        self.tx.run(
            "UPDATE chats SET unread = ?2 WHERE jid = ?1",
            params![chat, newer.max(u32::from(marked))],
        )?;
        Ok(())
    }

    /// Both callers only need the count up to the current badge. Stop there,
    /// even if a delayed read or snapshot predates thousands of messages.
    fn incoming_after(&self, chat: &str, ts: i64, limit: u32) -> Result<u32> {
        Ok(self.tx.one(
            "SELECT COUNT(*) FROM (
                 SELECT 1 FROM messages WHERE chat_jid = ?1 AND ts > ?2 AND NOT from_me
                 LIMIT ?3)",
            params![chat, ts, limit],
            |r| r.get(0),
        )?)
    }

    /// Whether a message of this time was already read somewhere.
    pub fn is_read(&self, chat: &str, ts: i64) -> Result<bool> {
        let chat = self.resolve(chat)?;
        Ok(self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM chats WHERE jid = ?1 AND read_upto >= ?2)",
            params![chat, ts],
            |r| r.get(0),
        )?)
    }

    /// The unread count a history sync gives a chat whose newest message
    /// there is from `newest`: live messages newer than that stay unread.
    pub fn history_unread(&self, chat: &str, count: u32, newest: i64) -> Result<u32> {
        let chat = self.resolve(chat)?;
        let (unread, marked) = self
            .tx
            .one(
                "SELECT unread, marked_at > 0 FROM chats WHERE jid = ?1",
                [&chat],
                |r| Ok((r.get::<_, u32>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        let count = count.max(u32::from(marked));
        if unread <= count {
            return Ok(count);
        }
        Ok(count.max(self.incoming_after(&chat, newest, unread)?))
    }

    /// Another device marked the chat unread at `at`. Nothing happens if the
    /// chat has been read since: it's an old mark arriving again.
    pub fn marked_unread(&self, chat: &str, at: i64) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT INTO chats (jid, unread, marked_at) VALUES (?1, 1, ?2)
             ON CONFLICT(jid) DO UPDATE SET unread = MAX(unread, 1), marked_at = ?2
             WHERE read_at <= ?2 AND marked_at < ?2",
            params![chat, at],
        )?;
        Ok(())
    }

    /// Who wrote a message, as stored. Others, such as a group admin
    /// deleting our message, name us by our address.
    fn author(&self, sender: &str, from_me: bool) -> Result<String> {
        if from_me || self.is_me(sender)? {
            Ok(ME.to_owned())
        } else {
            self.resolve(sender)
        }
    }

    /// Whether a jid is this account (its phone number or linked id).
    pub fn is_me(&self, jid: &str) -> Result<bool> {
        Ok(self.tx.one(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key IN ('own_pn', 'own_lid') AND value = ?1)",
            [jid],
            |r| r.get(0),
        )?)
    }

    /// Forget a chat's messages up to `upto` (unix seconds), here and in any
    /// later sync. Deleting (`remove`) also takes the chat out of the list
    /// until something newer arrives.
    pub fn clear_chat(&self, chat: &str, upto: i64, remove: bool) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT INTO chats (jid, cleared_ts) VALUES (?1, ?2)
             ON CONFLICT (jid) DO UPDATE SET cleared_ts = MAX(chats.cleared_ts, excluded.cleared_ts)",
            params![chat, upto],
        )?;
        // Stars and pins may precede a newer message. Only discard those
        // whose message we actually have and are about to remove.
        for table in ["stars", "pins"] {
            self.tx.run(
                &format!(
                    "DELETE FROM {table} WHERE chat_jid = ?1 AND
                     (SELECT MAX(ts) FROM messages WHERE chat_jid = ?1 AND msg_id = {table}.msg_id) <= ?2"
                ),
                params![chat, upto],
            )?;
        }
        self.tx.run(
            "DELETE FROM messages WHERE chat_jid = ?1 AND ts <= ?2",
            params![chat, upto],
        )?;
        self.tx.run(
            "DELETE FROM security_changes WHERE chat_jid = ?1 AND ts <= ?2",
            params![chat, upto],
        )?;
        self.forget_dangling(&chat)?;
        let empty: bool = self.tx.one(
            "SELECT NOT EXISTS (SELECT 1 FROM messages WHERE chat_jid = ?1)",
            [&chat],
            |r| r.get(0),
        )?;
        if remove && empty {
            self.tx.run(
                "UPDATE chats SET last_ts = 0, unread = 0, pinned = 0, archived = 0, draft = NULL
                 WHERE jid = ?1",
                [&chat],
            )?;
            self.set_favorites(&self.favorites_with(&chat, false)?)?;
        }
        Ok(())
    }

    /// Remove what hung off messages of this chat that are gone, and stop
    /// counting them.
    fn forget_dangling(&self, chat: &str) -> Result<()> {
        for (table, id) in [
            ("reactions", "msg_id"),
            ("receipts", "msg_id"),
            ("plugin_shown", "msg_id"),
            ("polls", "poll_id"),
            ("poll_options", "poll_id"),
            ("poll_votes", "poll_id"),
            ("poll_pending", "poll_id"),
        ] {
            self.tx.run(
                &format!(
                    "DELETE FROM {table} WHERE chat_jid = ?1
                     AND NOT EXISTS (SELECT 1 FROM messages
                         WHERE chat_jid = ?1 AND msg_id = {table}.{id})"
                ),
                [chat],
            )?;
        }
        let left: i64 = self.tx.one(
            "SELECT COUNT(*) FROM messages WHERE chat_jid = ?1 AND NOT from_me",
            [chat],
            |r| r.get(0),
        )?;
        self.tx.run(
            "UPDATE chats SET unread = MIN(unread, ?2) WHERE jid = ?1",
            params![chat, left],
        )?;
        Ok(())
    }

    /// The Favourites list with `chat` added or taken out, keeping the ids
    /// WhatsApp gave for the others and their order.
    pub fn favorites_with(&self, chat: &str, on: bool) -> Result<Vec<String>> {
        let chat = self.resolve(chat)?;
        let value: Option<String> = self
            .tx
            .one("SELECT value FROM meta WHERE key = ?1", [FAVORITES], |r| {
                r.get(0)
            })
            .optional()?;
        let mut ids = Vec::new();
        for id in favorite_ids(value.as_deref()) {
            if self.resolve(id)? != chat {
                ids.push(id.to_owned());
            }
        }
        if on {
            ids.push(chat);
        }
        Ok(ids)
    }

    /// The whole Favourites list, as WhatsApp keeps it: one list for the
    /// account, replaced on every change.
    pub fn set_favorites(&self, ids: &[String]) -> Result<()> {
        self.set_meta(FAVORITES, &ids.join("\n"))
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.tx.run(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// How a chat stands now, in case a change has to be undone.
    pub fn chat_flags(&self, chat: &str) -> Result<ChatFlags> {
        let jid = self.resolve(chat)?;
        let mut flags = self
            .tx
            .one(
                "SELECT pinned, archived, muted_until, unread FROM chats WHERE jid = ?1",
                [&jid],
                |r| {
                    Ok(ChatFlags {
                        pinned: r.get(0)?,
                        archived: r.get(1)?,
                        muted_until: r.get(2)?,
                        unread: r.get(3)?,
                        favorite: false,
                    })
                },
            )
            .optional()?
            .unwrap_or_default();
        let favorites: Option<String> = self
            .tx
            .one("SELECT value FROM meta WHERE key = ?1", [FAVORITES], |r| {
                r.get(0)
            })
            .optional()?;
        for id in favorite_ids(favorites.as_deref()) {
            flags.favorite |= self.resolve(id)? == jid;
        }
        Ok(flags)
    }

    /// Mute a chat until `until_ms` (unix ms, -1 = always), or unmute (0).
    pub fn set_muted(&self, chat: &str, until_ms: i64) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.tx.run(
            "INSERT INTO chats (jid, muted_until) VALUES (?1, ?2)
             ON CONFLICT (jid) DO UPDATE SET muted_until = excluded.muted_until",
            params![chat, until_ms],
        )?;
        Ok(())
    }

    /// Read state changed elsewhere (e.g. on the phone).
    /// Name the Channels followed, and forget any no longer followed.
    pub fn followed_channels(&self, followed: &[(String, String)]) -> Result<()> {
        for (jid, name) in followed {
            self.upsert_chat(jid, Some(name), None, None, None)?;
        }
        let known: Vec<String> = self
            .tx
            .prepare_cached("SELECT jid FROM chats WHERE jid LIKE '%@newsletter'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for gone in known
            .iter()
            .filter(|j| !followed.iter().any(|(f, _)| f == *j))
        {
            self.forget_channel(gone)?;
        }
        Ok(())
    }

    /// Drop a channel and its posts: they're public, and fetched again if
    /// it's followed again.
    pub fn forget_channel(&self, chat: &str) -> Result<()> {
        if !chat.ends_with("@newsletter") {
            return Ok(());
        }
        self.tx
            .run("DELETE FROM messages WHERE chat_jid = ?1", [chat])?;
        self.tx.run("DELETE FROM chats WHERE jid = ?1", [chat])?;
        Ok(())
    }

    /// Mark someone's Status posts up to `ts` as seen. Returns the ids
    /// newly seen, for receipts.
    pub fn status_seen(&self, sender: &str, ts: i64) -> Result<Vec<String>> {
        let ids = self
            .tx
            .prepare_cached(
                "UPDATE messages SET status = ?4
                 WHERE chat_jid = ?1 AND sender_jid = ?2 AND ts <= ?3 AND NOT from_me AND status < ?4
                 RETURNING msg_id",
            )?
            .query_map(params![STATUS, sender, ts, Status::Read as i64], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    pub fn set_read(&self, chat: &str, read: bool) -> Result<()> {
        let chat = self.resolve(chat)?;
        if read {
            self.tx.run(
                "UPDATE chats SET unread = 0, marked_at = 0 WHERE jid = ?1",
                [chat],
            )?;
        } else {
            self.tx.run(
                "UPDATE chats SET unread = MAX(unread, 1), marked_at = ?2 WHERE jid = ?1",
                params![chat, chrono::Utc::now().timestamp()],
            )?;
        }
        Ok(())
    }

    /// After a restart: sends that were handed over but never confirmed
    /// may or may not have gone out. Mark them unknown instead of resending.
    pub fn recover_outbox(&self) -> Result<()> {
        let rows: Vec<i64> = self
            .tx
            .prepare_cached("SELECT row FROM outbox WHERE attempted = 1")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for row in rows {
            self.finish(row, Status::Unknown)?;
        }
        Ok(())
    }

    /// Apply a delivery or read receipt to our own messages. Never moves a tick back.
    /// One group member's receipt for our own messages. Once every member
    /// has delivered (or read) a message, its ticks say so.
    pub fn member_receipt(
        &self,
        chat: &str,
        msg_ids: &[String],
        member: &str,
        status: Status,
        ts: i64,
    ) -> Result<()> {
        let chat = self.resolve(chat)?;
        // Our own other devices say they got it too: that isn't a member.
        if self.is_me(member)? {
            return Ok(());
        }
        let member = self.resolve(member)?;
        let column = match status {
            Status::Delivered => "delivered",
            Status::Read => "read",
            Status::Played => "played",
            _ => return Ok(()),
        };
        // A read or played message was delivered too. Kept even before the
        // message itself, which can come later when catching up.
        let sql = format!(
            "INSERT INTO receipts (chat_jid, msg_id, member, delivered, {column})
             SELECT ?1, ?2, ?3, ?4, ?4 WHERE NOT EXISTS
                 (SELECT 1 FROM messages WHERE chat_jid = ?1 AND sender_jid <> 'me' AND msg_id = ?2)
             ON CONFLICT (chat_jid, msg_id, member) DO UPDATE
                 SET {column} = COALESCE({column}, excluded.{column}),
                     delivered = COALESCE(delivered, excluded.delivered)"
        );
        for id in msg_ids {
            self.tx.run(&sql, params![chat, id, member, ts])?;
            self.settle_receipts(&chat, id)?;
        }
        Ok(())
    }

    /// The other person's receipt for our messages in a one-to-one chat. One
    /// that comes before its message is kept for when it arrives.
    pub fn peer_receipt(
        &self,
        chat: &str,
        msg_ids: &[String],
        status: Status,
        ts: i64,
    ) -> Result<()> {
        let chat = self.resolve(chat)?;
        self.apply_receipt(&chat, msg_ids, status)?;
        for id in msg_ids {
            let known: bool = self.tx.one(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE chat_jid = ?1 AND msg_id = ?2)",
                params![chat, id],
                |r| r.get(0),
            )?;
            if !known {
                self.member_receipt(&chat, std::slice::from_ref(id), &chat, status, ts)?;
            }
        }
        Ok(())
    }

    /// Move our message's ticks to what its receipts add up to.
    fn settle_receipts(&self, chat: &str, id: &str) -> Result<()> {
        let members: i64 = if chat.ends_with("@g.us") {
            self.tx.one(
                "SELECT count(*) FROM members m WHERE m.chat_jid = ?1
                 AND m.jid NOT IN (SELECT value FROM meta WHERE key IN ('own_pn', 'own_lid'))",
                [chat],
                |r| r.get(0),
            )?
        } else {
            1
        };
        if members == 0 {
            return Ok(());
        }
        // Someone may have answered under both their addresses.
        let (delivered, read): (i64, i64) = self.tx.one(
            "SELECT count(d), count(rd) FROM (
                 SELECT MIN(r.delivered) AS d, MIN(COALESCE(r.read, r.played)) AS rd
                 FROM receipts r LEFT JOIN aliases a ON a.alias = r.member
                 WHERE r.chat_jid = ?1 AND r.msg_id = ?2
                 GROUP BY COALESCE(a.canonical, r.member))",
            params![chat, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let all = if read >= members {
            Status::Read
        } else if delivered >= members {
            Status::Delivered
        } else {
            return Ok(());
        };
        self.apply_receipt(chat, &[id.to_owned()], all)
    }

    pub fn apply_receipt(&self, chat: &str, msg_ids: &[String], status: Status) -> Result<()> {
        let chat = self.resolve(chat)?;
        let mut select = self.tx.prepare_cached(
            "SELECT status FROM messages WHERE chat_jid = ?1 AND sender_jid = 'me' AND msg_id = ?2",
        )?;
        let mut update = self.tx.prepare_cached(
            "UPDATE messages SET status = ?3 WHERE chat_jid = ?1 AND sender_jid = 'me' AND msg_id = ?2",
        )?;
        for id in msg_ids {
            let current: Option<i64> = select
                .query_row(params![chat, id], |r| r.get(0))
                .optional()?;
            if let Some(current) = current
                && Status::from_i64(current).can_advance_to(status)
            {
                update.execute(params![chat, id, status as i64])?;
            }
        }
        Ok(())
    }
}

fn quote_from_row(
    id: Option<String>,
    sender: Option<String>,
    preview: Option<String>,
    name: Option<String>,
    group: Option<String>,
) -> Option<Quote> {
    let author = match sender.as_deref() {
        Some(ME) => Some("You".to_owned()),
        Some(jid) => Some(name.unwrap_or_else(|| display_jid(jid))),
        None => None,
    };
    Some(Quote {
        msg_id: id?,
        author,
        group,
        preview: preview.unwrap_or_default(),
    })
}

/// The user numbers `text` mentions as "@<number>".
pub fn mentioned_users(text: &str) -> Vec<&str> {
    let mut users = Vec::new();
    for (at, _) in text.match_indices('@') {
        let starts_word = !text[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        let digits = text[at + 1..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        if starts_word && (5..=20).contains(&digits) {
            users.push(&text[at + 1..at + 1 + digits]);
        }
    }
    users
}

/// Replace each "@" followed by a WhatsApp user number with "@" and the name
/// `name_of` gives, leaving unknown ones as they are.
pub fn replace_mentions(text: &str, mut name_of: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('@') {
        let (before, from_at) = rest.split_at(at);
        out.push_str(before);
        let digits = from_at[1..].bytes().take_while(u8::is_ascii_digit).count();
        // A mention starts a word: "a@123" is an address, not a mention.
        let starts_word = !out.chars().last().is_some_and(char::is_alphanumeric);
        let user = &from_at[1..1 + digits];
        match (starts_word && (5..=20).contains(&digits))
            .then(|| name_of(user))
            .flatten()
        {
            Some(name) => {
                out.push('@');
                out.push_str(&name);
                rest = &from_at[1 + digits..];
            }
            None => {
                out.push('@');
                rest = &from_at[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn status_muted_key(jid: &str) -> String {
    format!("status_muted:{jid}")
}

/// Text shown in the inbox under a chat name.
pub fn preview(kind: Kind, body: Option<&str>) -> String {
    match (kind, body) {
        (Kind::Text, Some(b)) => first_line(b),
        (Kind::Deleted, _) => kind.label().to_owned(),
        // A call's line says what it was by itself.
        (Kind::Call, Some(b)) => first_line(b),
        (_, Some(b)) if !b.is_empty() => format!("{}: {}", kind.label(), first_line(b)),
        _ => kind.label().to_owned(),
    }
}

fn first_line(s: &str) -> String {
    let line = s.lines().next().unwrap_or("");
    match line.char_indices().nth(120) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

/// Fallback name for a jid with no contact name: the phone number, if it is one.
pub fn display_jid(jid: &str) -> String {
    let (user, server) = jid.split_once('@').unwrap_or((jid, ""));
    match server {
        "s.whatsapp.net" => format!("+{user}"),
        "g.us" => "Group".to_owned(),
        _ => user.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open(Path::new(":memory:")).unwrap()
    }

    fn msg(chat: &str, sender: &str, id: &str, ts: i64, body: &str) -> NewMessage {
        NewMessage {
            chat_jid: chat.into(),
            sender_jid: sender.into(),
            msg_id: id.into(),
            from_me: sender == ME,
            ts,
            kind: Kind::Text,
            body: Some(body.into()),
            status: Status::Sent,
            count_unread: true,
            raw: Some(b"raw".to_vec()),
            quote: None,
            forwarded: false,
        }
    }

    const A: &str = "111@s.whatsapp.net";
    const A_LID: &str = "999@lid";
    const B: &str = "222@s.whatsapp.net";
    const G: &str = "123-456@g.us";

    #[test]
    fn a_call_gets_one_line_and_sends_nothing_back() {
        let line = |id: &str, ts, body: &str| NewMessage {
            kind: Kind::Call,
            raw: None,
            ..msg(A, A, id, ts, body)
        };
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "m1", 500, "hi"))?;
            assert!(w.insert_message(&line("call:X", 1000, "Missed voice call"))?);
            // WhatsApp's own record of it, and a replay of ours.
            assert!(!w.insert_message(&line("3EB0", 1020, "Missed voice call"))?);
            assert!(!w.insert_message(&line("call:X", 1000, "Missed voice call"))?);
            // Another call soon after, and one the phone made later.
            assert!(w.insert_message(&line("call:Y", 1030, "Missed voice call"))?);
            assert!(w.insert_message(&line("3EB1", 9000, "Voice call · 0:40"))?);
            // Theirs first, then ours.
            assert!(!w.insert_message(&line("call:Z", 9010, "Voice call · 0:40"))?);
            Ok(())
        })
        .unwrap();
        // Calls count as unread, but get no receipt, and no chat action
        // names one as the newest message.
        assert_eq!(s.chats().unwrap()[0].unread, 4);
        let ids = s.write(|w| w.take_unread(A)).unwrap();
        assert!(
            ids.iter().all(|(_, id)| !id.starts_with("call:")),
            "{ids:?}"
        );
        let last = s.write(|w| w.last_message_target(A)).unwrap().unwrap();
        assert_eq!(last.msg_id, "3EB1");
        let chat = &s.chats().unwrap()[0];
        assert_eq!(chat.last_preview.as_deref(), Some("Voice call · 0:40"));
        assert_eq!(chat.last_status, None);
    }

    #[test]
    fn a_status_is_found_behind_many_newer_ones() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(STATUS, A, "expired", 10, "gone"))?;
            w.insert_message(&msg(STATUS, A, "one", 101, "first"))?;
            w.insert_message(&msg(STATUS, A, "two", 102, "second"))?;
            w.react(STATUS, "two", ME, true, "👍", 102_000)?;
            for i in 0..1100 {
                w.insert_message(&msg(STATUS, B, &format!("b{i}"), 200 + i, "other"))?;
            }
            Ok(())
        })
        .unwrap();
        let ids = |who: &str| {
            let posts = s.status_posts(who, 100).unwrap();
            posts.into_iter().map(|m| m.msg_id).collect::<Vec<_>>()
        };
        assert_eq!(ids(A), ["one", "two"]);
        let posts = s.status_posts(A, 101).unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].reactions[0].emoji, "👍");
        assert!(s.status_posts(A, i64::MAX).unwrap().is_empty());
        let others = ids(B);
        assert_eq!(others.len(), 1100);
        assert_eq!((&*others[0], &*others[1099]), ("b0", "b1099"));
    }

    #[test]
    fn stars_and_pins_apply_in_any_order_and_go_with_the_message() {
        let mut s = store();
        s.write(|w| {
            // The star syncs before the message arrives.
            w.set_starred(A, "1", true)?;
            w.insert_message(&msg(A, A, "1", 10, "first"))?;
            w.insert_message(&msg(B, ME, "2", 20, "second"))?;
            w.set_starred(B, "2", true)?;
            w.set_pin(A, "1", 100, Some(1000))?;
            // An older unpin doesn't undo a newer pin.
            w.set_pin(A, "1", 50, None)?;
            Ok(())
        })
        .unwrap();
        assert!(s.messages(A, None, 1).unwrap()[0].starred);
        // Pinned till 1000: long past by the wall clock.
        assert!(!s.messages(A, None, 1).unwrap()[0].pinned);
        let starred = s.starred(10).unwrap();
        assert_eq!(
            starred
                .iter()
                .map(|h| (h.chat_jid.as_str(), h.author.as_str()))
                .collect::<Vec<_>>(),
            [(B, "You"), (A, "+111")]
        );
        assert_eq!(starred[1].snippet, "first");
        let pin = s.pinned(A, 500).unwrap().unwrap();
        assert_eq!((pin.preview.as_str(), pin.ts), ("first", 10));
        // Pins run out.
        assert!(s.pinned(A, 1000).unwrap().is_none());

        s.write(|w| {
            w.set_starred(B, "2", false)?;
            w.hide(A, A, false, "1")
        })
        .unwrap();
        assert!(s.starred(10).unwrap().is_empty());
        assert!(s.pinned(A, 500).unwrap().is_none());
        // Deleting for me forgot the star too: it doesn't come back.
        s.write(|w| w.insert_message(&msg(A, A, "3", 30, "third")))
            .unwrap();
        assert!(!s.messages(A, None, 1).unwrap()[0].starred);
    }

    #[test]
    fn an_unpin_survives_replayed_and_out_of_order_events() {
        let mut s = store();
        s.write(|w| {
            w.set_pin(A, "id", 20, None)?;
            w.set_pin(A, "id", 10, Some(100))?;
            w.insert_message(&msg(A, A, "id", 1, "text"))?;
            w.set_pin(A, "id", 20, Some(100))
        })
        .unwrap();
        assert!(s.pinned(A, 50).unwrap().is_none());
        s.write(|w| w.set_pin(A, "id", 30, Some(100))).unwrap();
        assert!(s.pinned(A, 50).unwrap().is_some());
        s.write(|w| w.set_pin(A, "id", 30, None)).unwrap();
        assert!(s.pinned(A, 50).unwrap().is_none());
    }

    #[test]
    fn a_partial_clear_preserves_annotations_that_arrived_before_a_newer_message() {
        let mut s = store();
        s.write(|w| {
            w.set_starred(A, "late", true)?;
            w.set_pin(A, "late", 40, Some(100))?;
            w.clear_chat(A, 20, false)?;
            w.insert_message(&msg(A, A, "late", 30, "after"))
        })
        .unwrap();
        assert_eq!(s.starred(5).unwrap().len(), 1);
        assert_eq!(s.pinned(A, 50).unwrap().unwrap().ts, 30);
    }

    #[test]
    fn cleared_chats_stay_cleared_and_deleted_ones_leave_the_list() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 1, "old"))?;
            w.insert_message(&msg(A, A, "2", 2, "old too"))?;
            w.react(A, "1", B, false, "👍", 1000)?;
            w.set_starred(A, "1", true)?;
            w.set_pin(A, "1", 1, Some(100))?;
            w.set_pin(A, "3", 2, Some(100))?;
            w.insert_message(&msg(A, A, "3", 5, "newer than the clear"))?;
            w.set_favorites(&[A.to_owned()])?;
            w.clear_chat(A, 2, false)
        })
        .unwrap();
        let bodies = |s: &Store| {
            s.messages(A, None, 10)
                .unwrap()
                .into_iter()
                .map(|m| m.body.unwrap_or_default())
                .collect::<Vec<_>>()
        };
        assert_eq!(bodies(&s), ["newer than the clear"]);
        assert_eq!(s.pinned(A, 10).unwrap().unwrap().ts, 5);
        assert_eq!(
            s.conn
                .one("SELECT COUNT(*) FROM pins", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            s.conn
                .one("SELECT COUNT(*) FROM stars", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        let chat = &s.chats().unwrap()[0];
        assert_eq!((chat.unread, chat.favorite), (1, true));
        // History arriving later can't bring the cleared ones back.
        assert!(
            !s.write(|w| w.insert_message(&msg(A, A, "1", 1, "old")))
                .unwrap()
        );
        assert_eq!(bodies(&s).len(), 1);

        // Deleting everything takes the chat out of the list…
        s.write(|w| w.clear_chat(A, 5, true)).unwrap();
        assert!(bodies(&s).is_empty());
        assert!(s.chats().unwrap().is_empty());
        // …until someone writes again.
        s.write(|w| w.insert_message(&msg(A, A, "4", 6, "hello again")))
            .unwrap();
        let chat = &s.chats().unwrap()[0];
        assert_eq!(
            (chat.jid.as_str(), chat.unread, chat.favorite),
            (A, 1, false)
        );
    }

    #[test]
    fn favourites_keep_whatsapps_ids_and_follow_aliases() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 1, "hi"))?;
            w.insert_message(&msg(B, B, "2", 2, "hi"))?;
            w.add_alias(A_LID, A)?;
            // As the phone sent it: A by its linked id.
            w.set_favorites(&[A_LID.to_owned(), G.to_owned()])
        })
        .unwrap();
        let favorite = |s: &Store| {
            s.chats()
                .unwrap()
                .into_iter()
                .filter(|c| c.favorite)
                .map(|c| c.jid)
                .collect::<Vec<_>>()
        };
        assert_eq!(favorite(&s), [A]);
        // Adding B keeps the others as they were, in order.
        let list = s.write(|w| w.favorites_with(B, true)).unwrap();
        assert_eq!(list, [A_LID, G, B]);
        s.write(|w| w.set_favorites(&list)).unwrap();
        assert_eq!(favorite(&s), [B, A]);
        // Taking A out finds it under its other id.
        let list = s.write(|w| w.favorites_with(A, false)).unwrap();
        assert_eq!(list, [G, B]);
        s.write(|w| w.set_favorites(&list)).unwrap();
        assert_eq!(favorite(&s), [B]);
        s.write(|w| w.set_favorites(&[])).unwrap();
        assert!(favorite(&s).is_empty());
    }

    #[test]
    fn status_and_channels_stay_out_of_the_inbox() {
        let mut s = store();
        let channel = "120363000000000000@newsletter";
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 1, "hello there"))?;
            w.insert_message(&msg(STATUS, B, "2", 2, "hello status"))?;
            w.insert_message(&msg(channel, channel, "3", 3, "hello channel"))?;
            Ok(())
        })
        .unwrap();
        let chats = s.chats().unwrap();
        assert_eq!(
            chats.iter().map(|c| c.jid.as_str()).collect::<Vec<_>>(),
            [A]
        );
        assert_eq!(s.channels().unwrap()[0].jid, channel);
        let posters = s.status_posters(0).unwrap();
        assert_eq!(
            (posters[0].jid.as_str(), posters[0].count, posters[0].unseen),
            (B, 1, 1)
        );
        assert_eq!(s.write(|w| w.status_seen(B, 2)).unwrap(), ["2"]);
        assert!(s.write(|w| w.status_seen(B, 2)).unwrap().is_empty());
        assert_eq!(s.status_posters(0).unwrap()[0].unseen, 0);
        assert!(s.status_posters(2).unwrap().is_empty());
        // Kept for the Updates page, and searchable only from there.
        assert_eq!(s.search("hello", None, 10).unwrap().len(), 1);
        assert_eq!(s.search("hello", Some(channel), 10).unwrap().len(), 1);
    }

    fn photo(s: &mut Store, id: &str) -> MediaKey {
        let mut m = msg(A, A, id, 1, "caption");
        m.kind = Kind::Image;
        s.write(|w| w.insert_message(&m)).unwrap();
        s.messages(A, None, 1).unwrap()[0].media_key()
    }

    #[test]
    fn queued_files_survive_eviction_and_retries_reuse_the_upload() {
        let mut db = store();
        let mut m = msg(A, ME, "upload", 1, "photo");
        m.kind = Kind::Image;
        m.status = Status::Queued;
        db.write(|w| w.queue_media(&m, b"photo")).unwrap();
        let key = db.messages(A, None, 1).unwrap()[0].media_key();
        db.write(|w| {
            w.trim_media(0)?;
            assert_eq!(w.upload_bytes(&key)?.as_deref(), Some(b"photo".as_slice()));
            assert!(!w.queue_forward(B, "f", key.row, 2)?);
            w.uploaded(&key, b"uploaded", 100)?;
            assert!(w.upload_bytes(&key)?.is_none());
            assert!(matches!(
                w.media_source(&key)?,
                Some(MediaSource::Cached(_))
            ));
            w.finish(key.row, Status::Failed)?;
            assert!(w.requeue(key.row)?);
            let sent = w.outbox_pending()?;
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].msg_id, "upload");
            assert_eq!(sent[0].media.as_deref(), Some(b"uploaded".as_slice()));
            Ok(())
        })
        .unwrap();
        assert_eq!(db.media_bytes().unwrap(), 5);
    }

    #[test]
    fn media_usage_survives_migration_replacement_rollback_and_deletion() {
        let mut s = Store::open(Path::new(":memory:")).unwrap();
        let a = photo(&mut s, "a");
        let b = photo(&mut s, "b");
        s.write(|w| w.cache_media(&a, b"abc", 20)).unwrap();
        // Upgrade an existing populated cache.
        s.conn
            .execute_batch(
                "DROP INDEX hidden_by_sender;
                 DROP INDEX tombstones_by_sender;
                 DROP INDEX status_by_sender;
                 DROP TRIGGER media_added;
                 DROP TRIGGER media_removed;
                 DROP TRIGGER media_replaced;
                 DROP TABLE media_usage;
                 PRAGMA user_version = 30;",
            )
            .unwrap();
        s.migrate().unwrap();
        assert_eq!(s.media_bytes().unwrap(), 3);
        s.write(|w| {
            w.cache_hd(&a, b"bigger", 20)?;
            w.cache_media(&a, b"late", 20)?;
            w.cache_media(&b, b"two", 20)?;
            w.media_source(&a)?;
            Ok(())
        })
        .unwrap();
        assert_eq!(s.media_bytes().unwrap(), 9);
        let rollback: Result<()> = s.write(|w| {
            w.trim_media(0)?;
            anyhow::bail!("roll back");
        });
        assert!(rollback.is_err());
        assert_eq!(s.media_bytes().unwrap(), 9);
        s.write(|w| w.hide(A, A, false, "b")).unwrap();
        assert_eq!(s.media_bytes().unwrap(), 6);
        s.write(|w| w.revoke(A, A, false, "a")).unwrap();
        assert_eq!(s.media_bytes().unwrap(), 0);
    }

    #[test]
    fn media_cache_evicts_by_bytes_and_last_use() {
        let mut s = store();
        let a = photo(&mut s, "1");
        let b = photo(&mut s, "2");
        let c = photo(&mut s, "3");
        s.write(|w| {
            w.cache_media(&a, b"aa", 5)?;
            w.cache_media(&b, b"bbb", 5)?;
            assert_eq!(
                w.media_source(&a)?,
                Some(MediaSource::Cached(b"aa".to_vec()))
            );
            w.cache_media(&c, b"cccccc", 5)?;
            assert!(matches!(
                w.media_source(&c)?,
                Some(MediaSource::Original(_))
            ));
            w.cache_media(&c, b"ccc", 5)?;
            assert!(matches!(
                w.media_source(&b)?,
                Some(MediaSource::Original(_))
            ));
            assert!(matches!(w.media_source(&a)?, Some(MediaSource::Cached(_))));
            w.trim_media(2)?;
            assert!(matches!(
                w.media_source(&c)?,
                Some(MediaSource::Original(_))
            ));
            w.trim_media(0)?;
            assert!(w.cache_media(&a, b"aa", 0)?);
            assert!(matches!(
                w.media_source(&a)?,
                Some(MediaSource::Original(_))
            ));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn deleting_media_also_forgets_downloads_and_rejects_late_results() {
        let mut s = store();
        let a = photo(&mut s, "1");
        let b = photo(&mut s, "2");
        s.write(|w| {
            w.cache_media(&a, b"aa", 10)?;
            w.cache_media(&b, b"bb", 10)?;
            w.revoke(A, A, false, "1")?;
            w.hide(A, A, false, "2")?;
            assert!(!w.cache_media(&a, b"late", 10)?);
            assert_eq!(w.media_source(&a)?, None);
            Ok(())
        })
        .unwrap();
        let c = photo(&mut s, "3");
        assert_eq!(b.row, c.row);
        assert!(!s.write(|w| w.cache_media(&b, b"late", 10)).unwrap());
        assert_eq!(
            s.conn
                .query_row("SELECT COUNT(*) FROM media_cache", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn private_messages_cannot_be_restored_by_edits_or_replays() {
        let mut db = store();
        let old = photo(&mut db, "old");
        db.write(|w| {
            w.cache_media(&old, b"preview", 10)?;
            for id in ["old", "new"] {
                let mut private = msg(A, A, id, 2, "secret");
                private.kind = Kind::ViewOnce;
                w.insert_message(&private)?;
                w.edit(A, A, false, id, "edited secret")?;
                w.insert_message(&msg(A, A, id, 2, "duplicate"))?;
            }
            Ok(())
        })
        .unwrap();
        for m in db.messages(A, None, 10).unwrap() {
            assert_eq!(m.kind, Kind::ViewOnce);
            assert!(!m.has_original && !m.edited && m.body.is_none());
            assert!(!db.write(|w| w.queue_forward(B, "copy", m.row, 3)).unwrap());
        }
        assert_eq!(
            db.conn
                .query_row("SELECT count(*) FROM media_cache", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn missing_originals_and_view_once_are_never_cacheable() {
        let mut s = store();
        for (id, kind) in [("old", Kind::Image), ("once", Kind::ViewOnce)] {
            let mut m = msg(A, A, id, 1, "");
            m.kind = kind;
            if kind == Kind::Image {
                m.raw = None;
            }
            s.write(|w| w.insert_message(&m)).unwrap();
            let key = s.messages(A, None, 1).unwrap()[0].media_key();
            assert_eq!(s.write(|w| w.media_source(&key)).unwrap(), None);
            assert!(!s.write(|w| w.cache_media(&key, b"data", 10)).unwrap());
        }
    }

    #[test]
    fn duplicate_messages_are_stored_once() {
        let mut s = store();
        s.write(|w| {
            assert!(w.insert_message(&msg(A, A, "1", 10, "hi"))?);
            assert!(!w.insert_message(&msg(A, A, "1", 10, "hi"))?);
            Ok(())
        })
        .unwrap();
        assert_eq!(s.messages(A, None, 50).unwrap().len(), 1);
        assert_eq!(s.chats().unwrap()[0].unread, 1);
    }

    #[test]
    fn revoke_before_message_never_shows_content() {
        let mut s = store();
        s.write(|w| {
            for id in ["before", "after"] {
                let mut m = msg(A, A, id, 10, "secret");
                m.quote = Some(NewQuote {
                    msg_id: "q".into(),
                    sender: Some(A.into()),
                    preview: "private".into(),
                    chat: None,
                });
                if id == "before" {
                    w.revoke(A, A, false, id)?;
                    assert!(!w.insert_message(&m)?);
                } else {
                    assert!(w.insert_message(&m)?);
                    w.revoke(A, A, false, id)?;
                }
            }
            Ok(())
        })
        .unwrap();
        let messages = s.messages(A, None, 50).unwrap();
        assert_eq!(messages.len(), 2);
        for m in messages {
            assert_eq!(m.kind, Kind::Deleted);
            assert!(m.body.is_none() && m.quote.is_none() && !m.has_original);
        }
    }

    #[test]
    fn revoke_drops_the_original_data() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 10, "secret"))?;
            w.revoke(A, A, false, "1")
        })
        .unwrap();
        let raw: Option<Vec<u8>> = s
            .conn
            .query_row("SELECT raw FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(raw, None);
    }

    #[test]
    fn a_second_copy_upgrades_an_unsupported_message() {
        let mut s = store();
        s.write(|w| {
            let mut first = msg(A, A, "1", 10, "");
            first.kind = Kind::Unsupported;
            first.body = None;
            first.raw = None;
            w.insert_message(&first)?;
            w.insert_message(&msg(A, A, "1", 10, "now readable"))
        })
        .unwrap();
        let m = &s.messages(A, None, 50).unwrap()[0];
        assert_eq!(
            (m.kind, m.body.as_deref()),
            (Kind::Text, Some("now readable"))
        );
    }

    #[test]
    fn delete_for_me_takes_plugin_notes_too() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 10, "secret"))?;
            w.plugin_shown(
                A,
                A,
                "1",
                "Keep",
                &crate::plugins::Shown::Note("secret".into()),
            )?;
            w.hide(A, A, false, "1")
        })
        .unwrap();
        let left: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM plugin_shown", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn revoke_only_hits_the_exact_sender() {
        let mut s = store();
        let group = "123@g.us";
        s.write(|w| {
            w.insert_message(&msg(group, "a@s.whatsapp.net", "X", 1, "from a"))?;
            w.insert_message(&msg(group, "b@s.whatsapp.net", "X", 2, "from b"))?;
            w.revoke(group, "a@s.whatsapp.net", false, "X")
        })
        .unwrap();
        let ms = s.messages(group, None, 50).unwrap();
        assert_eq!(ms[0].kind, Kind::Deleted);
        assert_eq!(ms[1].body.as_deref(), Some("from b"));
    }

    #[test]
    fn edit_after_revoke_stays_deleted() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 10, "v1"))?;
            w.revoke(A, A, false, "1")?;
            w.edit(A, A, false, "1", "v2")
        })
        .unwrap();
        assert_eq!(s.messages(A, None, 50).unwrap()[0].kind, Kind::Deleted);
    }

    #[test]
    fn replaying_a_send_never_requeues_or_rewrites_an_old_message() {
        let mut db = store();
        db.write(|w| {
            w.queue_text(A, "one", "original", 10, None)?;
            w.queue_text(A, "one", "again", 10, None)?;
            let pending = w.outbox_pending()?;
            assert_eq!(pending.len(), 1);
            assert!(w.server_ack("one", true)?);
            w.queue_response(B, "one", "reply", 12, pending[0].row, b"new")?;
            w.queue_composed(A, "one", Kind::Contact, "name", 13, b"new")?;
            assert!(!w.queue_forward(B, "one", pending[0].row, 14)?);
            w.revoke(B, ME, true, "gone")?;
            w.queue_text(B, "gone", "already deleted", 15, None)?;
            assert!(w.outbox_pending()?.is_empty());
            Ok(())
        })
        .unwrap();
        let m = &db.messages(A, None, 10).unwrap()[0];
        assert_eq!(m.kind, Kind::Text);
        assert_eq!(m.body.as_deref(), Some("original"));
        assert!(!m.has_original);
    }

    #[test]
    fn outbox_sends_once_and_never_resends_after_a_crash() {
        let mut s = store();
        s.write(|w| w.queue_text(A, "X1", "hi", 10, None)).unwrap();
        s.write(|w| w.queue_text(A, "X2", "there", 11, None))
            .unwrap();
        let pending = s.write(|w| w.outbox_pending()).unwrap();
        assert_eq!(pending.len(), 2);
        assert_eq!(s.messages(A, None, 10).unwrap()[0].status, Status::Queued);

        // X1 is acked; X2 was handed over, then the app crashed.
        s.write(|w| w.mark_attempted(pending[0].row)).unwrap();
        s.write(|w| w.mark_attempted(pending[1].row)).unwrap();
        s.write(|w| w.server_ack("X1", true)).unwrap();
        s.write(|w| w.recover_outbox()).unwrap();

        assert!(s.write(|w| w.outbox_pending()).unwrap().is_empty());
        let m = s.messages(A, None, 10).unwrap();
        assert_eq!(m[0].status, Status::Sent);
        assert_eq!(m[1].status, Status::Unknown);
    }

    #[test]
    fn answers_to_business_messages_go_out_once_and_keep_their_form() {
        let mut s = store();
        s.write(|w| w.queue_text(A, "Q", "pick one", 10, None))
            .unwrap();
        let question = s.messages(A, None, 10).unwrap()[0].row;
        s.write(|w| w.queue_response(A, "R", "Yes", 11, question, b"encoded"))
            .unwrap();
        let pending = s.write(|w| w.outbox_pending()).unwrap();
        let answer = pending.iter().find(|m| m.msg_id == "R").unwrap();
        assert_eq!(answer.body, "Yes");
        assert_eq!(answer.response.as_deref(), Some(&b"encoded"[..]));
        assert_eq!(answer.quote.as_ref().unwrap().msg_id, "Q");
        assert!(answer.media.is_none());

        s.write(|w| w.mark_attempted(answer.row)).unwrap();
        s.write(|w| w.recover_outbox()).unwrap();
        let again = s.write(|w| w.outbox_pending()).unwrap();
        assert!(again.iter().all(|m| m.msg_id != "R"));
    }

    #[test]
    fn only_failed_or_unknown_messages_can_be_retried() {
        let mut s = store();
        s.write(|w| w.queue_text(A, "X1", "hi", 10, None)).unwrap();
        let row = s.messages(A, None, 10).unwrap()[0].row;
        // Still queued: nothing to retry.
        assert!(!s.write(|w| w.requeue(row)).unwrap());
        s.write(|w| w.server_ack("X1", false)).unwrap();
        assert!(s.write(|w| w.requeue(row)).unwrap());
        let pending = s.write(|w| w.outbox_pending()).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].msg_id, "X1");
        assert_eq!(s.messages(A, None, 10).unwrap()[0].status, Status::Queued);
        // Sent messages can't be retried.
        s.write(|w| w.server_ack("X1", true)).unwrap();
        assert!(!s.write(|w| w.requeue(row)).unwrap());
    }

    #[test]
    fn opening_a_chat_takes_only_its_unread_messages() {
        let mut s = store();
        let b = "222@s.whatsapp.net";
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 1, "old"))?;
            w.insert_message(&msg(A, ME, "2", 2, "mine"))?;
            w.insert_message(&msg(A, A, "3", 3, "new"))?;
            w.insert_message(&msg(A, A, "4", 4, "newer"))?;
            w.set_read(A, true)?;
            w.set_read(A, false)?; // marked unread: count becomes 1
            w.insert_message(&msg(b, b, "9", 5, "other chat"))
        })
        .unwrap();
        let taken = s.write(|w| w.take_unread(A)).unwrap();
        assert_eq!(taken, vec![(A.to_owned(), "4".to_owned())]);
        assert!(s.write(|w| w.take_unread(A)).unwrap().is_empty());
        let chats = s.chats().unwrap();
        assert_eq!(chats.iter().find(|c| c.jid == A).unwrap().unread, 0);
        assert_eq!(chats.iter().find(|c| c.jid == b).unwrap().unread, 1);
    }

    #[test]
    fn polls_count_the_latest_vote_of_each_voter() {
        let mut s = store();
        s.write(|w| {
            let mut poll = msg(G, A, "P1", 1, "Lunch?");
            poll.kind = Kind::Poll;
            w.insert_message(&poll)?;
            w.set_poll_options(G, "P1", &["Pizza".into(), "Sushi".into()], 0)?;
            w.poll_vote(G, "P1", A, 10, &[0])?;
            w.poll_vote(G, "P1", B, 10, &[0, 1])?;
            w.poll_vote(G, "P1", ME, 10, &[1])?;
            // A changes their mind; an older vote arriving late changes nothing.
            w.poll_vote(G, "P1", A, 20, &[1])?;
            w.poll_vote(G, "P1", A, 15, &[0])?;
            // B takes their vote back.
            w.poll_vote(G, "P1", B, 30, &[])
        })
        .unwrap();
        let poll = s.messages(G, None, 10).unwrap()[0].poll.clone().unwrap();
        let counts: Vec<(u32, bool)> = poll.options.iter().map(|o| (o.votes, o.mine)).collect();
        assert_eq!(counts, [(0, false), (2, true)]);
        assert_eq!(poll.voters, 2);
        assert!(poll.multiple);
    }

    #[test]
    fn votes_wait_for_their_poll() {
        let mut s = store();
        let vote = PendingVote {
            chat_jid: G.into(),
            poll_id: "P2".into(),
            voter: A.into(),
            ts_ms: 5,
            payload: vec![1],
            iv: vec![2],
        };
        s.write(|w| w.pend_poll_vote(&vote)).unwrap();
        assert!(s.write(|w| w.take_poll_votes()).unwrap().is_empty());
        s.write(|w| {
            let mut poll = msg(G, B, "P2", 1, "Where?");
            poll.kind = Kind::Poll;
            w.insert_message(&poll)
        })
        .unwrap();
        let taken = s.write(|w| w.take_poll_votes()).unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].0, vote);
        assert_eq!(taken[0].1.creator, B);
        // Taken once only.
        assert!(s.write(|w| w.take_poll_votes()).unwrap().is_empty());
        assert_eq!(s.write(|w| w.polls_without_options()).unwrap().len(), 1);
    }

    #[test]
    fn new_chat_search_only_offers_saved_people_without_a_chat() {
        let mut s = store();
        s.write(|w| {
            w.set_contact(A, Some("Éva"), None)?;
            w.set_contact(B, None, Some("Éva"))?;
            Ok(())
        })
        .unwrap();
        assert_eq!(s.new_contacts("éVA", 10).unwrap().len(), 1);
        assert_eq!(s.new_contacts("111", 10).unwrap()[0].jid, A);
        s.write(|w| w.insert_message(&msg(A, A, "m", 1, "hey")))
            .unwrap();
        assert!(s.new_contacts("éva", 10).unwrap().is_empty());
    }

    #[test]
    fn shared_items_exclude_private_and_hidden_content_and_skip_invalid_links() {
        let mut s = store();
        s.write(|w| {
            for (id, kind) in [
                ("photo", Kind::Image),
                ("doc", Kind::Document),
                ("once", Kind::ViewOnce),
                ("hidden", Kind::Image),
                ("missing", Kind::Video),
                ("gone", Kind::Deleted),
            ] {
                let mut item = msg(A, A, id, 1, "");
                item.kind = kind;
                if id == "missing" {
                    item.raw = None;
                }
                w.insert_message(&item)?;
            }
            w.plugin_shown(A, A, "hidden", "Filter", &crate::plugins::Shown::Hide)?;
            w.insert_message(&msg(A, A, "link", 2, "see https://example.org"))?;
            for n in 0..10 {
                w.insert_message(&msg(A, A, &format!("invalid-{n}"), 3, "http is a protocol"))?;
            }
            Ok(())
        })
        .unwrap();
        let ids = |n| {
            s.shared(A, None, n)
                .unwrap()
                .into_iter()
                .map(|m| m.msg_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(2), ["link", "doc"]);
        assert_eq!(ids(20), ["link", "doc", "photo"]);
        let page = s.shared(A, None, 2).unwrap();
        let next = s.shared(A, Some((page[1].ts, page[1].row)), 2).unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].msg_id, "photo");
    }

    #[test]
    fn plugins_mark_messages_without_changing_them() {
        use crate::plugins::Shown;
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "M1", 1, "buy now!!"))?;
            w.insert_message(&msg(A, A, "M2", 2, "hola"))?;
            w.plugin_shown(A, A, "M1", "Spam", &Shown::Hide)?;
            w.plugin_shown(A, A, "M2", "Translate", &Shown::Note("hello".into()))?;
            w.plugin_shown(A, A, "M2", "Upper", &Shown::Replace("HOLA".into()))
        })
        .unwrap();
        let page = s.messages(A, None, 10).unwrap();
        assert_eq!(page[0].body.as_deref(), Some("buy now!!"));
        assert_eq!(
            page[0].plugin.as_ref().unwrap().hidden_by.as_deref(),
            Some("Spam")
        );
        let view = page[1].plugin.clone().unwrap();
        assert_eq!(view.notes, [("hello".to_owned(), "Translate".to_owned())]);
        assert_eq!(view.replaced, Some(("HOLA".to_owned(), "Upper".to_owned())));
        assert_eq!(page[1].body.as_deref(), Some("hola"));
    }

    #[test]
    fn group_ticks_wait_for_every_member() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(G, ME, "M1", 1, "hello all"))?;
            w.set_members(G, &[(A.into(), false), (B.into(), false)])
        })
        .unwrap();
        let status = |s: &Store| s.messages(G, None, 5).unwrap()[0].status;
        let ids = ["M1".to_owned()];
        s.write(|w| w.member_receipt(G, &ids, A, Status::Read, 10))
            .unwrap();
        assert_eq!(status(&s), Status::Sent);
        s.write(|w| w.member_receipt(G, &ids, B, Status::Delivered, 11))
            .unwrap();
        assert_eq!(status(&s), Status::Delivered);
        s.write(|w| w.member_receipt(G, &ids, B, Status::Read, 12))
            .unwrap();
        assert_eq!(status(&s), Status::Read);
        // Receipts for messages that aren't ours are ignored.
        s.write(|w| w.member_receipt(G, &["X".to_owned()], A, Status::Read, 13))
            .unwrap();
        let row = s.messages(G, None, 5).unwrap()[0].row;
        let receipts = s.receipts(row).unwrap();
        assert_eq!(receipts.len(), 2);
        assert_eq!(receipts[0].read, Some(12));
        assert!(receipts.iter().all(|r| r.delivered.is_some()));
    }

    #[test]
    fn receipts_wait_for_their_message() {
        let mut s = store();
        let ids = ["M1".to_owned()];
        s.write(|w| {
            w.set_meta("own_pn", "99999999@s.whatsapp.net")?;
            w.set_members(G, &[(A.into(), false), (B.into(), false)])?;
            w.member_receipt(G, &ids, A, Status::Read, 10)?;
            w.member_receipt(G, &ids, B, Status::Delivered, 11)?;
            // Another device of ours is not a reader.
            w.member_receipt(G, &ids, "99999999@s.whatsapp.net", Status::Delivered, 9)?;
            w.insert_message(&msg(G, ME, "M1", 1, "sent from the phone"))?;
            w.peer_receipt(A, &ids, Status::Read, 12)?;
            w.insert_message(&msg(A, ME, "M1", 1, "sent from the phone"))
        })
        .unwrap();
        let group = &s.messages(G, None, 5).unwrap()[0];
        assert_eq!(group.status, Status::Delivered);
        let receipts = s.receipts(group.row).unwrap();
        assert_eq!(
            receipts.iter().map(|r| r.read).collect::<Vec<_>>(),
            [Some(10), None]
        );
        assert_eq!(s.messages(A, None, 5).unwrap()[0].status, Status::Read);
        // Nor when an earlier version stored it.
        s.conn
            .execute(
                "INSERT INTO receipts (chat_jid, msg_id, member, delivered)
                 VALUES (?1, 'M1', '99999999@s.whatsapp.net', 9)",
                [G],
            )
            .unwrap();
        assert_eq!(s.receipts(group.row).unwrap().len(), 2);
        // A message of someone else's never gets readers.
        s.write(|w| {
            w.insert_message(&msg(G, A, "M2", 2, "theirs"))?;
            w.member_receipt(G, &["M2".to_owned()], B, Status::Read, 13)
        })
        .unwrap();
        let left: i64 = s
            .conn
            .query_row(
                "SELECT COUNT(*) FROM receipts WHERE msg_id = 'M2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn one_person_under_two_addresses_is_one_reader() {
        let mut s = store();
        let ids = ["M1".to_owned()];
        s.write(|w| {
            w.set_members(G, &[(A.into(), false), (B.into(), false)])?;
            w.insert_message(&msg(G, ME, "M1", 1, "hello"))?;
            w.member_receipt(G, &ids, "777@lid", Status::Delivered, 5)?;
            w.add_alias("777@lid", A)?;
            w.member_receipt(G, &ids, A, Status::Read, 6)
        })
        .unwrap();
        let m = &s.messages(G, None, 5).unwrap()[0];
        assert_eq!(m.status, Status::Sent, "the other member hasn't got it");
        let receipts = s.receipts(m.row).unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(
            (receipts[0].delivered, receipts[0].read),
            (Some(5), Some(6))
        );
    }

    #[test]
    fn group_info_lists_admins_first_and_names_us() {
        let mut s = store();
        let g = "1203630002@g.us";
        assert_eq!(s.group_info(g).unwrap(), None);
        s.write(|w| {
            w.set_meta("own_pn", "99999999@s.whatsapp.net")?;
            w.set_contact("11111111@s.whatsapp.net", Some("Zed"), None)?;
            w.set_contact("22222222@s.whatsapp.net", Some("Asha"), None)?;
            w.set_group(
                g,
                &GroupFacts {
                    subject: Some("Trip".into()),
                    members: vec![
                        ("22222222@s.whatsapp.net".into(), false),
                        ("99999999@s.whatsapp.net".into(), false),
                        ("11111111@s.whatsapp.net".into(), true),
                    ],
                    description: Some("weekend plans".into()),
                    created: Some(1_700_000_000),
                    creator: Some("11111111@s.whatsapp.net".into()),
                    settings: None,
                },
            )
        })
        .unwrap();
        let info = s.group_info(g).unwrap().unwrap();
        let names: Vec<&str> = info.members.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Zed", "You", "Asha"]);
        // The group's name comes along, and joining puts it in the list.
        assert!(s.chats().unwrap().iter().all(|c| c.jid != g));
        s.write(|w| w.joined(g, 1_800_000_000)).unwrap();
        assert!(
            s.chats()
                .unwrap()
                .iter()
                .any(|c| c.jid == g && c.name == "Trip")
        );
        assert!(info.members[0].admin && info.members[1].me);
        assert_eq!(info.creator.as_deref(), Some("Zed"));
        assert_eq!(info.description.as_deref(), Some("weekend plans"));
    }

    #[test]
    fn sends_carry_the_members_they_mention() {
        let mut s = store();
        let g = "1203630001@g.us";
        s.write(|w| {
            w.set_members(
                g,
                &[
                    ("11111111@lid".into(), false),
                    ("22222222@lid".into(), true),
                ],
            )?;
            w.set_contact("11111111@lid", Some("Asha"), None)?;
            w.queue_text(
                g,
                "M1",
                "hi @11111111 and @33333333, mail a@22222222",
                5,
                None,
            )
        })
        .unwrap();
        let out = s.write(|w| w.outbox_pending()).unwrap();
        assert_eq!(out[0].mentions, ["11111111@lid"]);
        let names: Vec<String> = s.members(g).unwrap().into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["22222222", "Asha"]);
        assert_eq!(
            mentioned_users("@12345 x@67890 (@11111"),
            ["12345", "11111"]
        );
        assert_ne!(s.own_group_role(g).unwrap(), Some(true));
        s.write(|w| w.set_meta("own_lid", "22222222:3@lid"))
            .unwrap();
        assert_eq!(s.own_group_role(g).unwrap(), Some(true));
    }

    #[test]
    fn mentions_show_names_when_known() {
        let names = |u: &str| (u == "12345678").then(|| "Asha".to_owned());
        assert_eq!(replace_mentions("hi @12345678!", names), "hi @Asha!");
        assert_eq!(
            replace_mentions("@12345678 and @99999999", names),
            "@Asha and @99999999"
        );
        assert_eq!(
            replace_mentions("mail a@12345678", names),
            "mail a@12345678"
        );
        assert_eq!(
            replace_mentions("@ 12345678 @1234", names),
            "@ 12345678 @1234"
        );
        assert_eq!(replace_mentions("नमस्ते @12345678", names), "नमस्ते @Asha");
    }

    #[test]
    fn mentions_resolve_through_aliases() {
        let mut s = store();
        s.write(|w| {
            w.add_alias("123456789@lid", A)?;
            w.set_contact(A, Some("Asha"), None)?;
            w.insert_message(&msg("g@g.us", A, "1", 1, "hey @123456789 look"))
        })
        .unwrap();
        let m = s.messages("g@g.us", None, 10).unwrap();
        assert_eq!(m[0].body.as_deref(), Some("hey @Asha look"));
        let preview = s.chats().unwrap()[0].last_preview.clone();
        assert_eq!(preview.as_deref(), Some("hey @Asha look"));
    }

    #[test]
    fn muted_chats_give_no_notice() {
        let mut s = store();
        let g = "g@g.us";
        s.write(|w| {
            w.set_contact(A, Some("Asha"), None)?;
            w.upsert_chat(g, Some("Family"), None, None, None)?;
            w.insert_message(&msg(g, A, "1", 1, "hi"))
        })
        .unwrap();
        let n = s.notice(g, A, Kind::Text, Some("hi")).unwrap().unwrap();
        assert_eq!(n.chat_name, "Family");
        assert_eq!(n.sender_name.as_deref(), Some("Asha"));
        assert_eq!(n.text, "hi");

        s.write(|w| w.set_muted(g, -1)).unwrap();
        assert_eq!(s.notice(g, A, Kind::Text, Some("hi")).unwrap(), None);
        // A mute that has ended doesn't count.
        s.write(|w| w.set_muted(g, 1_000)).unwrap();
        assert!(s.notice(g, A, Kind::Text, Some("hi")).unwrap().is_some());
    }

    #[test]
    fn replies_keep_their_quote_and_know_when_it_is_mine() {
        let mut s = store();
        let quote = |id: &str, sender: &str| NewQuote {
            msg_id: id.into(),
            sender: Some(sender.into()),
            preview: "the original".into(),
            chat: None,
        };
        s.write(|w| {
            w.set_meta("own_pn", "555@s.whatsapp.net")?;
            w.set_contact(A, Some("Asha"), None)?;
            let mut m = msg(A, A, "2", 2, "a reply");
            m.quote = Some(quote("1", "555@s.whatsapp.net"));
            w.insert_message(&m)?;
            let mut m = msg(A, ME, "3", 3, "my reply");
            m.quote = Some(quote("2", A_LID));
            w.add_alias(A_LID, A)?;
            w.insert_message(&m)
        })
        .unwrap();
        let m = s.messages(A, None, 10).unwrap();
        let q = m[0].quote.clone().unwrap();
        assert_eq!((q.msg_id.as_str(), q.author.as_deref()), ("1", Some("You")));
        assert_eq!(q.preview, "the original");
        // Quoted by linked id, shown by name through the alias.
        assert_eq!(m[1].quote.clone().unwrap().author.as_deref(), Some("Asha"));
    }

    #[test]
    fn quoted_locations_require_the_right_chat_and_an_unambiguous_sender() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "same", 1, "another conversation"))?;
            w.insert_message(&msg(G, A, "same", 2, "first"))?;
            w.insert_message(&msg(G, B, "same", 3, "second"))?;
            let mut m = msg(G, ME, "reply", 4, "answer");
            m.quote = Some(NewQuote {
                msg_id: "same".into(),
                sender: Some(B.into()),
                preview: "second".into(),
                chat: None,
            });
            w.insert_message(&m)?;
            m.msg_id = "unknown".into();
            m.quote.as_mut().unwrap().sender = None;
            w.insert_message(&m)
        })
        .unwrap();
        let messages = s.messages(G, None, 10).unwrap();
        assert_eq!(
            s.quoted_location(G, messages[2].row).unwrap(),
            Some((G.to_owned(), messages[1].row, 3))
        );
        assert_eq!(s.quoted_location(A, messages[2].row).unwrap(), None);
        assert_eq!(s.quoted_location(G, messages[3].row).unwrap(), None);
    }

    #[test]
    fn outgoing_replies_carry_the_quoted_message() {
        let mut s = store();
        s.write(|w| w.insert_message(&msg(A, A, "Q1", 1, "question?")))
            .unwrap();
        let quoted_row = s.messages(A, None, 10).unwrap()[0].row;
        s.write(|w| w.queue_text(A, "X1", "answer", 2, Some(quoted_row)))
            .unwrap();
        let out = s.write(|w| w.outbox_pending()).unwrap();
        let q = out[0].quote.clone().unwrap();
        assert_eq!((q.msg_id.as_str(), q.sender.as_str()), ("Q1", A));
        assert_eq!(q.preview, "question?");
        assert_eq!(q.raw.as_deref(), Some(&b"raw"[..]));
        assert_eq!(q.chat, None);
        // And the reply shows its quote locally right away.
        let shown = s.messages(A, None, 10).unwrap()[1].quote.clone().unwrap();
        assert_eq!(shown.preview, "question?");
    }

    #[test]
    fn a_private_reply_quotes_from_its_group() {
        let mut s = store();
        // The same id in their own chat isn't what is quoted.
        s.write(|w| {
            w.insert_message(&msg(A, A, "Q1", 1, "something else"))?;
            w.insert_message(&msg(G, A, "Q1", 2, "question?"))
        })
        .unwrap();
        let quoted = s.messages(G, None, 10).unwrap()[0].row;
        s.write(|w| w.queue_text(A, "X1", "answer", 3, Some(quoted)))
            .unwrap();
        let out = s.write(|w| w.outbox_pending()).unwrap();
        assert_eq!(out[0].chat_jid, A);
        let q = out[0].quote.clone().unwrap();
        assert_eq!((q.chat.as_deref(), q.sender.as_str()), (Some(G), A));
        assert_eq!(q.preview, "question?");
        assert_eq!(q.raw.as_deref(), Some(&b"raw"[..]));
        let reply = s.messages(A, None, 10).unwrap()[1].clone();
        let shown = reply.quote.unwrap();
        assert_eq!((shown.preview.as_str(), &shown.group), ("question?", &None));
        s.write(|w| {
            w.set_contact(A, Some("Asha"), None)?;
            w.tx.execute("UPDATE chats SET name = 'Hike' WHERE jid = ?1", [G])?;
            w.queue_text(A, "X2", "and here", 4, Some(reply.row))
        })
        .unwrap();
        let shown = s.messages(A, None, 10).unwrap();
        let heading = |ix: usize| shown[ix].quote.as_ref().unwrap().heading();
        assert_eq!(heading(1).as_deref(), Some("Asha · Hike"));
        assert_eq!(heading(2).as_deref(), Some("You"));
        assert_eq!(
            s.quoted_location(A, reply.row).unwrap(),
            Some((G.to_owned(), quoted, 2))
        );
    }

    #[test]
    fn reactions_group_by_emoji_and_keep_only_the_newest() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(G, A, "1", 1, "hello"))?;
            w.react(G, "1", A, false, "👍", 10)?;
            w.react(G, "1", B, false, "👍", 11)?;
            w.react(G, "1", ME, true, "❤️", 12)?;
            // Asha changes her mind; then an older event arrives late.
            w.react(G, "1", A, false, "😂", 20)?;
            w.react(G, "1", A, false, "👍", 15)?;
            // And we take ours back.
            w.react(G, "1", ME, true, "", 30)?;
            w.react(G, "1", ME, true, "❤️", 25)
        })
        .unwrap();
        let m = s.messages(G, None, 10).unwrap();
        let r: Vec<_> = m[0]
            .reactions
            .iter()
            .map(|r| (r.emoji.as_str(), r.count, r.mine))
            .collect();
        assert_eq!(r, vec![("👍", 1, false), ("😂", 1, false)]);
        // Who they are, ours first and the ones taken back left out.
        s.write(|w| {
            w.set_contact(A, Some("Asha"), None)?;
            w.react(G, "1", ME, true, "👍", 31)
        })
        .unwrap();
        let who: Vec<_> = s
            .reactors(m[0].row)
            .unwrap()
            .into_iter()
            .map(|r| (r.name, r.emoji))
            .collect();
        assert_eq!(who.len(), 3);
        assert_eq!(who[0], ("You".to_owned(), "👍".to_owned()));
        assert_eq!(who[1], ("Asha".to_owned(), "😂".to_owned()));
    }

    #[test]
    fn a_failed_reaction_is_put_back() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 1, "hello"))?;
            w.react(A, "1", ME, true, "👍", 10)
        })
        .unwrap();
        let row = s.messages(A, None, 10).unwrap()[0].row;
        let target = s.write(|w| w.message_target(row)).unwrap().unwrap();
        assert_eq!(target.mine, Some(("👍".to_owned(), 10)));
        s.write(|w| {
            w.react(A, "1", ME, true, "❤️", 20)?;
            w.restore_reaction(A, "1", target.mine.as_ref())
        })
        .unwrap();
        assert_eq!(s.messages(A, None, 10).unwrap()[0].reactions[0].emoji, "👍");
        s.write(|w| w.restore_reaction(A, "1", None)).unwrap();
        assert!(s.messages(A, None, 10).unwrap()[0].reactions.is_empty());
    }

    #[test]
    fn messages_deleted_for_me_stay_gone() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 1, "secret"))?;
            w.insert_message(&msg(A, A, "2", 2, "kept"))?;
            w.hide(A, A, false, "1")?;
            // History sync delivers it again.
            assert!(!w.insert_message(&msg(A, A, "1", 1, "secret"))?);
            Ok(())
        })
        .unwrap();
        let m = s.messages(A, None, 10).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].body.as_deref(), Some("kept"));
    }

    #[test]
    fn search_finds_words_and_prefixes_and_follows_edits() {
        let mut s = store();
        s.write(|w| {
            w.set_contact(A, Some("Asha"), None)?;
            w.insert_message(&msg(A, A, "1", 1, "Café at noon?"))?;
            w.insert_message(&msg(A, ME, "2", 2, "see you at the cafe"))?;
            w.insert_message(&msg(G, B, "3", 3, "lunch plans"))?;
            w.insert_message(&msg(G, A, "4", 4, "\"quoted\" OR NOT"))?;
            Ok(())
        })
        .unwrap();
        fn ids(s: &Store, q: &str, chat: Option<&str>) -> Vec<i64> {
            s.search(q, chat, 10)
                .unwrap()
                .iter()
                .map(|h| h.ts)
                .collect()
        }
        // Accents fold, newest first, unfinished last word matches.
        assert_eq!(ids(&s, "cafe", None), vec![2, 1]);
        assert_eq!(ids(&s, "caf", None), vec![2, 1]);
        assert_eq!(ids(&s, "see caf", None), vec![2]);
        assert_eq!(ids(&s, "lunch", Some(A)), Vec::<i64>::new());
        // Query syntax typed by the user is just text.
        assert_eq!(ids(&s, "\"quoted\" OR", None), vec![4]);
        assert!(ids(&s, "   ", None).is_empty());
        let hit = &s.search("noon", None, 10).unwrap()[0];
        assert_eq!(
            (hit.author.as_str(), hit.chat_name.as_str()),
            ("Asha", "Asha")
        );
        // Edits and deletes keep the index right.
        s.write(|w| {
            w.edit(A, A, false, "1", "tea later")?;
            w.revoke(A, ME, true, "2")
        })
        .unwrap();
        assert!(ids(&s, "cafe", None).is_empty());
        assert_eq!(ids(&s, "tea", None), vec![1]);
    }

    #[test]
    fn a_chats_own_background_is_kept_and_follows_its_person() {
        let mut s = store();
        let get = |s: &Store| s.chats().unwrap()[0].background;
        s.write(|w| {
            w.insert_message(&msg(A_LID, A_LID, "1", 1, "hi"))?;
            w.set_background(A_LID, Some(ChatColour::Rose))
        })
        .unwrap();
        assert_eq!(get(&s), Some(ChatColour::Rose));
        // Their number turns up: the same chat under another address.
        s.write(|w| w.add_alias(A_LID, A)).unwrap();
        assert_eq!(s.chats().unwrap()[0].jid, A);
        assert_eq!(get(&s), Some(ChatColour::Rose));
        s.write(|w| w.set_background(A, None)).unwrap();
        assert_eq!(get(&s), None);
        // Every colour is found again by what is kept of it.
        for colour in ChatColour::ALL {
            assert_eq!(ChatColour::named(colour.label()), Some(colour));
        }
    }

    #[test]
    fn drafts_are_kept_and_cleared() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 1, "hi"))?;
            w.set_draft(A, "half a thought")
        })
        .unwrap();
        assert_eq!(
            s.chats().unwrap()[0].draft.as_deref(),
            Some("half a thought")
        );
        s.write(|w| w.set_draft(A, "  ")).unwrap();
        assert_eq!(s.chats().unwrap()[0].draft, None);
    }

    fn sticker_raw(hash: u8) -> Vec<u8> {
        use whatsapp_rust::waproto::protobuf::{Message as _, MessageField};
        use whatsapp_rust::waproto::whatsapp as wa;
        let mut sticker = wa::message::StickerMessage::default();
        sticker.file_sha256 = Some(vec![hash; 32]);
        sticker.media_key = Some(vec![1; 32]);
        sticker.direct_path = Some(format!("/v/{hash}"));
        let mut m = wa::Message::default();
        m.sticker_message = MessageField::some(sticker);
        m.encode_to_vec()
    }

    #[test]
    fn recent_stickers_are_newest_first_and_each_file_once() {
        let mut s = store();
        s.write(|w| {
            for (id, ts, raw) in [
                ("1", 1, Some(sticker_raw(1))),
                ("2", 2, Some(sticker_raw(2))),
                ("3", 3, Some(sticker_raw(1))),
                ("4", 4, None),
            ] {
                let mut m = msg(A, A, id, ts, "");
                (m.kind, m.body, m.raw) = (Kind::Sticker, None, raw);
                w.insert_message(&m)?;
            }
            w.insert_message(&msg(A, A, "t", 5, "just text"))?;
            Ok(())
        })
        .unwrap();
        let ids = |s: &Store| -> Vec<String> {
            s.recent_stickers(10)
                .unwrap()
                .into_iter()
                .map(|m| m.msg_id)
                .collect()
        };
        assert_eq!(ids(&s), ["3", "2"]);
        assert_eq!(s.recent_stickers(1).unwrap().len(), 1);

        // Sending one again is a new sticker, not a forward.
        let row = s.recent_stickers(1).unwrap()[0].row;
        s.write(|w| {
            assert!(w.queue_sticker(G, "S1", row, 10)?);
            let text = s_row(w, A, "t");
            assert!(!w.queue_sticker(G, "S2", text, 11)?);
            Ok(())
        })
        .unwrap();
        let out = s.write(|w| w.outbox_pending()).unwrap();
        assert_eq!(out.len(), 1);
        assert!(out[0].forward.is_none() && out[0].media.is_some());
        let sent = &s.messages(G, None, 10).unwrap()[0];
        assert!(sent.from_me && !sent.forwarded && sent.kind == Kind::Sticker);
        // The new one is in the list too, but it's the same file.
        assert_eq!(ids(&s), ["S1", "2"]);
    }

    fn s_row(w: &Writer<'_>, chat: &str, id: &str) -> i64 {
        w.tx.query_row(
            "SELECT row FROM messages WHERE chat_jid=?1 AND msg_id=?2",
            [chat, id],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn forwards_carry_the_original_or_fall_back_to_text() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 1, "pass it on"))?;
            let mut no_raw = msg(A, A, "2", 2, "old text");
            no_raw.raw = None;
            w.insert_message(&no_raw)?;
            let mut photo = msg(A, A, "3", 3, "");
            (photo.kind, photo.body, photo.raw) = (Kind::Image, None, None);
            w.insert_message(&photo)
        })
        .unwrap();
        let rows: Vec<i64> = s
            .messages(A, None, 10)
            .unwrap()
            .iter()
            .map(|m| m.row)
            .collect();
        s.write(|w| {
            assert!(w.queue_forward(G, "F1", rows[0], 10)?);
            assert!(w.queue_forward(G, "F2", rows[1], 11)?);
            // A photo whose original wasn't kept can't be sent on.
            assert!(!w.queue_forward(G, "F3", rows[2], 12)?);
            Ok(())
        })
        .unwrap();
        let out = s.write(|w| w.outbox_pending()).unwrap();
        assert!(matches!(out[0].forward, Some(ForwardBody::Raw(_))));
        assert!(matches!(out[1].forward, Some(ForwardBody::Text)));
        assert_eq!(out.len(), 2);
        let shown = s.messages(G, None, 10).unwrap();
        assert!(shown.iter().all(|m| m.forwarded && m.from_me));
    }

    #[test]
    fn rejected_sends_are_marked_failed() {
        let mut s = store();
        s.write(|w| w.queue_text(A, "X1", "hi", 10, None)).unwrap();
        s.write(|w| w.server_ack("X1", false)).unwrap();
        assert_eq!(s.messages(A, None, 10).unwrap()[0].status, Status::Failed);
    }

    /// What an import leaves in the search index, whatever happened to its
    /// messages on the way.
    #[test]
    fn an_import_is_searchable_and_keeps_the_index_sound() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "old", 1, "first words"))?;
            w.insert_message(&msg(A, A, "last", 2, "second words"))
        })
        .unwrap();
        s.import(|w| {
            // Its row is free again, and the next message takes it.
            w.revoke(A, A, false, "old")?;
            w.hide(A, A, false, "last")?;
            w.insert_message(&msg(A, A, "n1", 3, "third words"))?;
            w.insert_message(&msg(A, A, "n2", 4, "fourth words"))?;
            w.insert_message(&msg(A, A, "n3", 5, "fifth words"))?;
            w.edit(A, A, false, "n2", "changed words")?;
            w.revoke(A, A, false, "n3")
        })
        .unwrap();
        let found = |s: &Store, q: &str| s.search(q, None, 10).unwrap().len();
        assert_eq!(found(&s, "words"), 2);
        assert_eq!(found(&s, "changed"), 1);
        for gone in ["first", "second", "fourth", "fifth"] {
            assert_eq!(found(&s, gone), 0, "{gone}");
        }
        // One that fails leaves nothing held back.
        assert!(
            s.import(|w| -> Result<()> {
                w.insert_message(&msg(A, A, "n4", 6, "sixth words"))?;
                anyhow::bail!("stop")
            })
            .is_err()
        );
        s.write(|w| w.insert_message(&msg(A, A, "n5", 7, "seventh words")))
            .unwrap();
        assert_eq!(found(&s, "sixth"), 0);
        assert_eq!(found(&s, "seventh"), 1);
        s.conn
            .execute_batch(
                "INSERT INTO messages_fts (messages_fts, rank) VALUES ('integrity-check', 1)",
            )
            .unwrap();
    }

    #[test]
    fn hearing_the_same_again_is_no_change() {
        let mut s = store();
        s.write(|w| {
            w.set_contact(A, Some("Asha Rao"), Some("Asha"))?;
            w.insert_message(&msg(A, A, "m1", 1, "hello"))
        })
        .unwrap();
        let before = s.thread_version(A).unwrap();
        s.write(|w| {
            w.set_contact(A, None, Some("Asha"))?;
            w.insert_message(&msg(A, A, "m1", 1, "hello"))
        })
        .unwrap();
        assert_eq!(s.thread_version(A).unwrap(), before);
        s.write(|w| w.set_contact(A, None, Some("Asha R"))).unwrap();
        assert_ne!(s.thread_version(A).unwrap(), before);
        assert_eq!(s.chat_name(A).unwrap(), "Asha Rao");
    }

    #[test]
    fn a_refresh_reads_what_is_loaded_and_newer() {
        let mut s = store();
        s.write(|w| {
            for i in 0..700 {
                // Several share a second: their rows order them.
                w.insert_message(&msg(A, A, &format!("m{i}"), 1 + i / 3, "x"))?;
                w.react(A, &format!("m{i}"), B, false, "👍", 1)?;
            }
            Ok(())
        })
        .unwrap();
        let all = s.messages(A, None, 1000).unwrap();
        for at in [0, 1, 350, 640, 699] {
            let from = (all[at].ts, all[at].row);
            assert_eq!(s.messages_from(A, from).unwrap(), all[at..], "{at}");
        }
    }

    #[test]
    fn a_chat_version_moves_only_with_its_own_changes() {
        let mut db = store();
        let start = db.thread_version(A).unwrap();
        db.write(|w| w.insert_message(&msg(A, A, "1", 1, "hi")))
            .unwrap();
        let after_message = db.thread_version(A).unwrap();
        assert_ne!(after_message, start);

        // Another chat's message leaves it alone.
        db.write(|w| w.insert_message(&msg(B, B, "2", 2, "hello")))
            .unwrap();
        assert_eq!(db.thread_version(A).unwrap(), after_message);

        db.write(|w| w.react(A, "1", B, false, "👍", 3)).unwrap();
        let after_reaction = db.thread_version(A).unwrap();
        assert_ne!(after_reaction, after_message);

        // Names show in every chat.
        db.write(|w| w.set_contact(B, Some("Bea"), None)).unwrap();
        assert_ne!(db.thread_version(A).unwrap().1, after_reaction.1);
    }

    #[test]
    fn receipts_never_move_ticks_back() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, ME, "1", 10, "hi"))?;
            w.apply_receipt(A, &["1".into()], Status::Read)?;
            w.apply_receipt(A, &["1".into()], Status::Delivered)
        })
        .unwrap();
        assert_eq!(s.messages(A, None, 50).unwrap()[0].status, Status::Read);
    }

    #[test]
    fn learning_an_alias_cannot_restore_deleted_content() {
        for (deleted, original) in [(A_LID, A), (A, A_LID)] {
            let mut s = store();
            s.write(|w| {
                w.hide(deleted, deleted, false, "hidden")?;
                w.revoke(G, deleted, false, "revoked")?;
                w.insert_message(&msg(original, original, "hidden", 10, "secret"))?;
                w.insert_message(&msg(G, original, "revoked", 11, "secret"))?;
                w.insert_message(&msg(G, B, "revoked", 12, "other sender"))?;
                w.add_alias(A_LID, A)?;
                assert!(!w.insert_message(&msg(original, original, "hidden", 10, "secret"))?);
                Ok(())
            })
            .unwrap();
            assert!(s.messages(A, None, 10).unwrap().is_empty());
            let group = s.messages(G, None, 10).unwrap();
            assert_eq!(group.len(), 2);
            assert_eq!(group[0].kind, Kind::Deleted);
            assert_eq!(group[1].body.as_deref(), Some("other sender"));
            assert!(s.search("secret", None, 10).unwrap().is_empty());
        }
    }

    #[test]
    fn migration_reconciles_earlier_aliases() {
        let mut s = store();
        s.write(|w| {
            w.hide(A_LID, A_LID, false, "old")?;
            w.insert_message(&msg(A, A, "old", 10, "secret"))?;
            w.tx.run("INSERT INTO aliases VALUES (?1, ?2)", params![A_LID, A])?;
            Ok(())
        })
        .unwrap();
        s.conn
            .execute_batch(
                "DROP INDEX hidden_by_sender;
             DROP INDEX tombstones_by_sender;
             PRAGMA user_version = 32;",
            )
            .unwrap();
        s.migrate().unwrap();
        assert!(s.messages(A, None, 10).unwrap().is_empty());
        assert!(
            !s.write(|w| w.insert_message(&msg(A, A, "old", 10, "secret")))
                .unwrap()
        );
    }

    #[test]
    fn alias_merges_two_chats_for_one_person() {
        let mut s = store();
        s.write(|w| {
            w.insert_message(&msg(A, A, "1", 10, "old"))?;
            w.insert_message(&msg(A_LID, A_LID, "2", 20, "new"))?;
            w.insert_message(&msg(A_LID, A_LID, "1", 10, "old dup"))?;
            w.set_draft(A_LID, "unfinished")?;
            w.set_muted(A_LID, -1)?;
            w.set_muted(A, 1000)?;
            w.add_alias(A_LID, A)
        })
        .unwrap();
        let chats = s.chats().unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].jid, A);
        assert_eq!(chats[0].draft.as_deref(), Some("unfinished"));
        assert!(chats[0].muted);
        assert_eq!(s.messages(A, None, 50).unwrap().len(), 2);
        // Later messages under the alias land in the same chat.
        s.write(|w| {
            w.insert_message(&msg(A_LID, A_LID, "3", 30, "later"))
                .map(|_| ())
        })
        .unwrap();
        assert_eq!(s.messages(A, None, 50).unwrap().len(), 3);
    }

    #[test]
    fn pages_go_backwards_without_gaps() {
        let mut s = store();
        s.write(|w| {
            for i in 0..25 {
                w.insert_message(&msg(A, A, &i.to_string(), i, "m"))?;
            }
            Ok(())
        })
        .unwrap();
        let newest = s.messages(A, None, 10).unwrap();
        assert_eq!(newest.first().unwrap().ts, 15);
        let older = s
            .messages(A, Some((newest[0].ts, newest[0].row)), 10)
            .unwrap();
        assert_eq!(older.last().unwrap().ts, 14);
        assert_eq!(older.first().unwrap().ts, 5);
        let from = s.messages_from(A, (older[0].ts, older[0].row)).unwrap();
        assert_eq!(from.len(), 20);
        assert_eq!(from.first().unwrap().ts, 5);
    }
}
