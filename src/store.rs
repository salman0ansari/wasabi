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
mod calls;
mod chats;
mod contact;
#[cfg(test)]
mod cost_tests;
mod edits;
mod expiry;
mod groups;
mod marks;
mod media;
mod messages;
mod notices;
mod outbox;
mod people;
mod polls;
mod reading;
mod schema;
mod search;
mod sql;

pub use calls::CallEntry;
pub use search::was_stopped;
use sql::Sql;
pub use usage::{ChatUsage, StoredFile};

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
/// The migration after which earlier deletions reach both addresses of a
/// person. Needed since the 33rd, but today's code for it also uses the table
/// of the 36th. Doing it twice changes nothing.
const RECONCILE_DELETIONS: usize = 36;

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

pub struct Store {
    pub(crate) conn: Connection,
}

impl Store {
    /// Run several writes as one transaction.
    pub fn write<T>(&mut self, f: impl FnOnce(&Writer<'_>) -> Result<T>) -> Result<T> {
        let tx = self.conn.transaction()?;
        let out = f(&Writer { tx: &tx })?;
        tx.commit()?;
        Ok(out)
    }

    /// Pretend the disk has this much room, in kilobytes, beyond what is used.
    #[cfg(test)]
    pub fn room(&self, kb: u32) {
        let count = |what: &str| -> u32 { self.conn.one(what, [], |r| r.get(0)).unwrap() };
        let pages = count("PRAGMA page_count") + kb * 1024 / count("PRAGMA page_size");
        count(&format!("PRAGMA max_page_count = {pages}"));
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

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .one("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }
}

/// Writes inside one transaction. Every write is idempotent: replaying the
/// same event twice leaves the same result.
pub struct Writer<'a> {
    tx: &'a rusqlite::Transaction<'a>,
}

impl Writer<'_> {
    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.tx.run(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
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

// Let libtest schedule independent on-disk cases across its existing workers.
// Interleave versions so the most expensive upgrades don't all run together.
#[cfg(test)]
macro_rules! parallel_cases {
    ($name:ident, $cases:expr, $check:ident) => {
        mod $name {
            use super::*;

            macro_rules! batch {
                ($test:ident, $offset:literal) => {
                    #[test]
                    fn $test() {
                        $check(($cases).skip($offset).step_by(6));
                    }
                };
            }
            batch!(part_1, 0);
            batch!(part_2, 1);
            batch!(part_3, 2);
            batch!(part_4, 3);
            batch!(part_5, 4);
            batch!(part_6, 5);
        }
    };
}

#[cfg(test)]
pub(crate) mod migration_tests;
#[cfg(test)]
mod rough_tests;
#[cfg(test)]
mod tests;
mod usage;
