#![forbid(unsafe_code)]

//! Local chat log and lease-based delivery outbox. There are no network or
//! account operations in this crate. Delivery results come only from the
//! caller, and interrupted attempts require explicit reconciliation.

#[cfg(target_os = "linux")]
pub mod attachments;
pub mod delivery_driver;
pub mod drafts;
#[cfg(target_os = "linux")]
pub mod image_gallery;
#[cfg(target_os = "linux")]
pub mod image_message;
#[cfg(target_os = "linux")]
pub mod image_preview;

use std::{
    fmt,
    fs::{self, DirBuilder, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};

use queued_text_edit::project_message_sql;

#[cfg(target_os = "linux")]
pub mod closed_inbound;
#[cfg(target_os = "linux")]
pub mod closed_outbound;
mod conversation_identity;
pub mod desktop_preferences;
pub mod forward_text;
pub mod group_info;
pub mod group_polls;
pub mod groups;
mod inbound;
pub mod inbox_state;
pub mod local_chat_names;
pub mod local_chats;
#[cfg(target_os = "linux")]
pub mod local_documents;
pub mod local_message_info;
mod message_context;
pub mod message_reactions;
pub mod message_stars;
pub mod queued_text_cancel;
pub mod queued_text_edit;
pub mod reading_positions;
pub mod receipts;
mod search;
#[cfg(target_os = "linux")]
pub mod whatsapp_text;
pub mod workspace_message_pins;
pub use inbound::{InboundReceipt, InboundText};
pub use message_context::MessageContext;
pub use search::{
    SearchPage, SearchText, SearchVisibility, VisibleSearchCursor, VisibleSearchPage,
    VisibleSearchText,
};

const APPLICATION_ID: i64 = 0x5753_4232; // WSB2
const SCHEMA: i64 = 47;
const MAX_MESSAGE_TEXT_BYTES: usize = 16_384;
const NAME: &str = "wasabi-backend.sqlite3";
const INITIAL: &str = include_str!("../migrations/0001-initial.sql");
const INBOUND: &str = include_str!("../migrations/0002-inbound.sql");
const FIXTURE_RECEIPTS: &str = include_str!("../migrations/0003-fixture-receipts.sql");
const FIXTURE_GROUPS: &str = include_str!("../migrations/0006-group-roster.sql");
const IMAGE_MESSAGES: &str = include_str!("../migrations/0007-image-messages.sql");
const FIXTURE_GROUP_POLLS: &str = include_str!("../migrations/0008-group-polls.sql");
const FIXTURE_POLL_DISCOVERY: &str = include_str!("../migrations/0010-fixture-poll-discovery.sql");

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Sql(rusqlite::Error),
    #[cfg(target_os = "linux")]
    Attachment(attachments::Error),
    #[cfg(target_os = "linux")]
    ImageCacheUnavailable,
    Invalid(&'static str),
    ForeignDatabase,
    UnsupportedVersion(i64),
    Conflict,
    MissingReference,
    StaleLease,
    NotUncertain,
    InboundGap {
        expected: i64,
        found: i64,
    },
    InboundLedger,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(_) => f.write_str("Could not open the isolated local profile"),
            Self::Sql(_) => f.write_str("Local database operation failed"),
            #[cfg(target_os = "linux")]
            Self::Attachment(error) => error.fmt(f),
            #[cfg(target_os = "linux")]
            Self::ImageCacheUnavailable => f.write_str("The private image cache is unavailable"),
            Self::Invalid(label) => write!(f, "Invalid {label}"),
            Self::ForeignDatabase => {
                f.write_str("This file does not belong to the new Wasabi backend")
            }
            Self::UnsupportedVersion(version) => {
                write!(f, "Unsupported database schema: {version}")
            }
            Self::Conflict => f.write_str("The identifier already belongs to a different record"),
            Self::MissingReference => f.write_str("Conversation or quoted message not found"),
            Self::StaleLease => f.write_str("The delivery attempt no longer owns this message"),
            Self::NotUncertain => f.write_str("Message is not eligible for reconciliation"),
            Self::InboundGap { expected, found } => {
                write!(
                    f,
                    "Inbound sequence gap: expected {expected}, found {found}"
                )
            }
            Self::InboundLedger => {
                f.write_str("Inbound sequence does not match its durable ledger")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(source) => Some(source),
            Self::Sql(source) => Some(source),
            #[cfg(target_os = "linux")]
            Self::Attachment(source) => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sql(value)
    }
}

#[cfg(target_os = "linux")]
impl From<attachments::Error> for Error {
    fn from(error: attachments::Error) -> Self {
        Self::Attachment(error)
    }
}

type Result<T> = std::result::Result<T, Error>;
pub type ConversationId = i64;
pub type MessageId = i64;

#[repr(i64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Queued = 0,
    Leased = 1,
    RetryScheduled = 2,
    Uncertain = 3,
    Confirmed = 4,
    Rejected = 5,
    Received = 6,
    /// Local terminal state before the first claim; not a stored phase or remote outcome.
    CanceledLocally = 7,
    WhatsAppReceived = 8,
    WhatsAppSubmissionUnknown = 9,
    WhatsAppSubmitted = 10,
    WhatsAppNotStarted = 11,
    WhatsAppGroupReceived = 12,
    WhatsAppSent = 13,
    WhatsAppDelivered = 14,
    WhatsAppRead = 15,
    WhatsAppMediaReceived = 16,
    WhatsAppGroupMediaReceived = 17,
    WhatsAppPollReceived = 18,
    WhatsAppGroupPollReceived = 19,
    WhatsAppLocationReceived = 20,
    WhatsAppGroupLocationReceived = 21,
    WhatsAppSelfEcho = 22,
    WhatsAppOtherDevice = 23,
}

impl Delivery {
    fn parse(row: &Row<'_>, index: usize) -> rusqlite::Result<Self> {
        match row.get(index)? {
            0_i64 => Ok(Self::Queued),
            1 => Ok(Self::Leased),
            2 => Ok(Self::RetryScheduled),
            3 => Ok(Self::Uncertain),
            4 => Ok(Self::Confirmed),
            5 => Ok(Self::Rejected),
            6 => Ok(Self::Received),
            7 => Ok(Self::CanceledLocally),
            8 => Ok(Self::WhatsAppReceived),
            9 => Ok(Self::WhatsAppSubmissionUnknown),
            10 => Ok(Self::WhatsAppSubmitted),
            11 => Ok(Self::WhatsAppNotStarted),
            12 => Ok(Self::WhatsAppGroupReceived),
            13 => Ok(Self::WhatsAppSent),
            14 => Ok(Self::WhatsAppDelivered),
            15 => Ok(Self::WhatsAppRead),
            16 => Ok(Self::WhatsAppMediaReceived),
            17 => Ok(Self::WhatsAppGroupMediaReceived),
            18 => Ok(Self::WhatsAppPollReceived),
            19 => Ok(Self::WhatsAppGroupPollReceived),
            20 => Ok(Self::WhatsAppLocationReceived),
            21 => Ok(Self::WhatsAppGroupLocationReceived),
            22 => Ok(Self::WhatsAppSelfEcho),
            23 => Ok(Self::WhatsAppOtherDevice),
            other => Err(rusqlite::Error::IntegralValueOutOfRange(index, other)),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    pub id: MessageId,
    pub conversation: ConversationId,
    pub body: String,
    pub reply_to: Option<MessageId>,
    pub created_ms: i64,
    pub delivery: Delivery,
    #[cfg(target_os = "linux")]
    pub group_author: Option<whatsapp_text::GroupAuthor>,
    #[cfg(target_os = "linux")]
    pub received_media: Option<whatsapp_text::media::ReceivedMedia>,
    #[cfg(target_os = "linux")]
    pub linked_poll: Option<whatsapp_text::polls::Definition>,
    #[cfg(target_os = "linux")]
    pub linked_quote: Option<whatsapp_text::relations::QuoteSnippet>,
    #[cfg(target_os = "linux")]
    pub linked_reactions: [u32; 7],
    #[cfg(target_os = "linux")]
    pub edited_on_whatsapp: bool,
    #[cfg(target_os = "linux")]
    pub revoked_on_whatsapp: bool,
    /// This local row was produced by explicit text forwarding. It carries
    /// no origin identity, original quote, or remote delivery information.
    pub forwarded_locally: bool,
    /// The queued local text was changed before its first claim. The body
    /// above is its effective text, not a remote edit or erasure claim.
    pub edited_locally: bool,
    /// A queued local image is not eligible for the text fixture driver.
    #[cfg(target_os = "linux")]
    pub image: Option<image_message::ImageReference>,
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("id", &self.id)
            .field("conversation", &self.conversation)
            .field("delivery", &self.delivery)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy)]
pub struct SendText<'a> {
    pub conversation: ConversationId,
    pub request_key: &'a str,
    pub text: &'a str,
    pub reply_to: Option<MessageId>,
    pub now_ms: i64,
}

impl SendText<'_> {
    fn validate(&self) -> Result<()> {
        if self.conversation <= 0 || self.reply_to.is_some_and(|id| id <= 0) {
            return Err(Error::Invalid("conversation or quote"));
        }
        validate_message_text(self.text)?;
        validate_request_key(self.request_key)?;
        validate_time(self.now_ms)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseToken {
    profile: [u8; 16],
    message: MessageId,
    attempt: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Claimed {
    pub token: LeaseToken,
    pub message: Message,
    pub deadline_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The caller has confirmation of acceptance.
    Confirmed,
    /// Retry only after an authoritative result that nothing was accepted.
    NotSentRetryAt(i64),
    /// A definitive, permanent rejection.
    Rejected,
    /// Delivery may have happened. Do not retry automatically.
    Uncertain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reconciled {
    AcceptanceConfirmed,
    NonAcceptanceConfirmed,
}

pub struct Store {
    conn: Connection,
    profile: [u8; 16],
    #[cfg(target_os = "linux")]
    attachment_profile: Option<attachments::AttachmentProfile>,
}

fn private_profile(directory: &Path) -> Result<std::path::PathBuf> {
    if !directory.is_absolute() {
        return Err(Error::Invalid("profile path (absolute path required)"));
    }
    match DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    let dir = fs::symlink_metadata(directory)?;
    if !dir.is_dir() || dir.permissions().mode() & 0o077 != 0 {
        return Err(Error::Invalid(
            "profile directory (must be private and not a symlink)",
        ));
    }
    let path = directory.join(NAME);
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(_) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    let file = fs::symlink_metadata(&path)?;
    if !file.is_file() || file.permissions().mode() & 0o077 != 0 {
        return Err(Error::Invalid(
            "profile database (must be a private regular file)",
        ));
    }
    Ok(path)
}

impl Store {
    /// Opens a caller-selected, private directory. Never derives a path from
    /// account IDs, uses an incumbent data directory, or reads account files.
    pub fn open(directory: &Path) -> Result<Self> {
        let path = private_profile(directory)?;
        #[cfg(target_os = "linux")]
        let attachment_profile = attachments::AttachmentProfile::capture(directory).ok();
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_secs(2))?;
        conn.pragma_update(None, "trusted_schema", false)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        migrate(&mut conn)?;
        let profile = conn.query_row(
            "SELECT token_scope FROM profile WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        // Capture only the profile identity. A text-only open and a lookup
        // of an absent image must never create the media directory.
        #[cfg(target_os = "linux")]
        let attachment_profile =
            attachment_profile.filter(|handle| handle.still_at(directory).unwrap_or(false));
        Ok(Self {
            conn,
            profile,
            #[cfg(target_os = "linux")]
            attachment_profile,
        })
    }

    pub fn put_conversation(&mut self, conversation: ConversationId, label: &str) -> Result<()> {
        if conversation <= 0 {
            return Err(Error::Invalid("conversation"));
        }
        if label.trim().is_empty() || label.len() > 160 || label.contains('\0') {
            return Err(Error::Invalid("conversation label"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old: Option<String> = tx
            .query_row(
                "SELECT label FROM conversations WHERE id=?1",
                [conversation],
                |r| r.get(0),
            )
            .optional()?;
        match old {
            Some(old) if old != label => return Err(Error::Conflict),
            Some(_) => (),
            None => {
                tx.execute(
                    "INSERT INTO conversations(id,label) VALUES (?1,?2)",
                    params![conversation, label],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Stores the local message and its pending delivery in one commit.
    /// A caller retrying the same token and payload gets the original row.
    pub fn enqueue_text(&mut self, cmd: SendText<'_>) -> Result<MessageId> {
        cmd.validate()?;
        self.enqueue_outgoing(
            cmd,
            #[cfg(target_os = "linux")]
            None,
        )
    }

    fn enqueue_outgoing(
        &mut self,
        cmd: SendText<'_>,
        #[cfg(target_os = "linux")] image: Option<image_message::ImageReference>,
    ) -> Result<MessageId> {
        #[cfg(target_os = "linux")]
        let digest = image.map(|item| item.id.to_string());
        #[cfg(not(target_os = "linux"))]
        let digest: Option<String> = None;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(id) = existing_request(&tx, cmd, digest.as_deref())? {
            tx.commit()?;
            return Ok(id);
        }
        let id = insert_text_outbox(&tx, cmd)?;
        #[cfg(target_os = "linux")]
        if let Some(image) = image {
            image_message::bind_image(&tx, id, image)?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// Latest committed rows first, independent of clocks. `before` is an
    /// exclusive local message ID, so newly inserted rows cannot shift an
    /// older page already anchored by the caller.
    pub fn page(
        &self,
        conversation: ConversationId,
        before: Option<MessageId>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        if conversation <= 0 || before.is_some_and(|id| id <= 0) || !(1..=200).contains(&limit) {
            return Err(Error::Invalid("timeline cursor or limit"));
        }
        // The inclusive bound keeps every query indexable, including the
        // newest page. Input validation guarantees no underflow.
        let through = before.map_or(i64::MAX, |id| id - 1);
        let mut stmt = self.conn.prepare(project_message_sql!(
            "",
            "CASE WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/0' THEN 9
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/1' THEN 10
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/2' THEN 11
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/3' THEN 13
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/4' THEN 14
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-out/v1/*/5' THEN 15
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-self/v1/*'
                           AND length(m.request_key)=82
                           AND substr(m.request_key,19) NOT GLOB '*[^0-9a-f]*'
                           AND substr(m.request_key,19) GLOB '*[1-9a-f]*' THEN 22
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-device-out/v1/*'
                           AND length(m.request_key)=88
                           AND substr(m.request_key,25) NOT GLOB '*[^0-9a-f]*'
                           AND substr(m.request_key,25) GLOB '*[1-9a-f]*' THEN 23
                      WHEN i.message_id IS NULL AND o.message_id IS NULL
                           AND m.request_key GLOB '/whatsapp-group-device-out/v1/*'
                           AND length(m.request_key)=94
                           AND substr(m.request_key,31) NOT GLOB '*[^0-9a-f]*'
                           AND substr(m.request_key,31) GLOB '*[1-9a-f]*' THEN 23
                      WHEN i.stream_key GLOB '/whatsapp-group-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key GLOB '*/attachment' THEN 17
                      WHEN i.stream_key GLOB '/whatsapp-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key GLOB '*/attachment' THEN 16
                      WHEN i.stream_key GLOB '/whatsapp-group-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key GLOB '*/poll' THEN 19
                      WHEN i.stream_key GLOB '/whatsapp-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key GLOB '*/poll' THEN 18
                      WHEN i.stream_key GLOB '/whatsapp-group-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/location' THEN 21
                      WHEN i.stream_key GLOB '/whatsapp-in/v1/*' AND o.message_id IS NULL
                           AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/location' THEN 20
                      WHEN i.stream_key GLOB '/whatsapp-group-in/v1/*' AND o.message_id IS NULL THEN 12
                      WHEN i.stream_key GLOB '/whatsapp-in/v1/*' AND o.message_id IS NULL THEN 8
                      WHEN i.message_id IS NOT NULL AND o.message_id IS NULL THEN 6
                      WHEN i.message_id IS NULL AND typeof(o.phase)='integer' AND o.phase=0
                           AND typeof(o.attempt)='integer' AND o.attempt=0
                           AND o.leased_ms IS NULL AND o.deadline_ms IS NULL
                           AND typeof(o.canceled_local_ms)='integer' AND o.canceled_local_ms>=0 THEN 7
                      WHEN i.message_id IS NULL AND typeof(o.phase)='integer'
                           AND o.phase BETWEEN 0 AND 5 AND o.canceled_local_ms IS NULL THEN o.phase ELSE NULL END,
                 a.digest, a.kind, a.byte_size,
                 EXISTS(SELECT 1 FROM forward_text_enqueues f WHERE f.message_id=m.id)",
            "FROM messages m LEFT JOIN outbox o ON m.id=o.message_id
                 LEFT JOIN inbound_events i ON m.id=i.message_id
                 LEFT JOIN message_images a ON a.message_id=m.id",
            "WHERE m.conversation_id=?1 AND m.id<=?2
                 ORDER BY m.id DESC LIMIT ?3",
        ))?;
        let rows = stmt.query_map(
            params![conversation, through, limit as i64],
            decode_message_with_image,
        )?;
        let mut rows: Vec<_> = rows.collect::<rusqlite::Result<_>>()?;
        decorate_whatsapp_metadata(&self.conn, &mut rows)?;
        Ok(rows)
    }

    /// A timed-out lease may already have submitted the effect. Keep it
    /// visible for verification instead of requeueing it after restart.
    pub fn expire_leases(&mut self, now_ms: i64) -> Result<usize> {
        validate_time(now_ms)?;
        Ok(expire(&self.conn, now_ms)?)
    }

    /// Claim an eligible text row atomically. Images stay queued locally
    /// until a media driver exists; they block later work in that chat only.
    /// Unresolved rows do not stall another conversation. Invalid predecessor
    /// state must not masquerade as a terminal row that releases later work.
    pub fn claim_next(&mut self, now_ms: i64, lease_ms: i64) -> Result<Option<Claimed>> {
        self.claim_next_checked(now_ms, lease_ms, |_, _, _| Ok(true))
    }

    fn claim_next_checked(
        &mut self,
        now_ms: i64,
        lease_ms: i64,
        check: impl FnOnce(&Connection, usize, Option<MessageId>) -> Result<bool>,
    ) -> Result<Option<Claimed>> {
        validate_time(now_ms)?;
        let deadline_ms = now_ms
            .checked_add(lease_ms)
            .filter(|_| lease_ms > 0)
            .ok_or(Error::Invalid("lease deadline"))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let expired = expire(&tx, now_ms)?;
        let row = tx.query_row(
            project_message_sql!(
                "",
                "o.phase, o.attempt,
                 EXISTS(SELECT 1 FROM forward_text_enqueues f WHERE f.message_id=m.id)",
                "FROM outbox o JOIN messages m ON m.id=o.message_id",
                "WHERE o.phase IN (0,2) AND o.ready_ms<=?1 AND o.canceled_local_ms IS NULL
                   AND NOT EXISTS (SELECT 1 FROM message_images a WHERE a.message_id=m.id)
                   AND NOT EXISTS (
                      SELECT 1 FROM messages older JOIN outbox predecessor ON predecessor.message_id=older.id
                      WHERE older.conversation_id=m.conversation_id AND older.id<m.id
                        AND NOT (typeof(predecessor.phase)='integer'
                            AND predecessor.phase IN (4,5)
                            AND predecessor.canceled_local_ms IS NULL)
                        AND NOT (typeof(predecessor.canceled_local_ms)='integer'
                            AND predecessor.canceled_local_ms>=0
                            AND typeof(predecessor.phase)='integer' AND predecessor.phase=0
                            AND typeof(predecessor.attempt)='integer' AND predecessor.attempt=0
                            AND predecessor.leased_ms IS NULL AND predecessor.deadline_ms IS NULL))
                 ORDER BY m.id LIMIT 1",
            ),
            [now_ms], |r| Ok((decode_message(r, 7)?, r.get::<_,i64>(6)?)),
        ).optional()?;
        // Inspect the actual winner (also when absent) under this very writer
        // transaction. A refusal can never leave the preceding expiry behind.
        let decision = check(&tx, expired, row.as_ref().map(|(message, _)| message.id));
        if !matches!(&decision, Ok(true)) {
            tx.rollback()?;
            return decision.map(|_| None);
        }
        let claim = if let Some((mut message, attempt)) = row {
            let attempt = attempt
                .checked_add(1)
                .ok_or(Error::Invalid("lease attempt"))?;
            let changed = tx.execute(
                "UPDATE outbox SET phase=1, attempt=?2, leased_ms=?3, deadline_ms=?4
                 WHERE message_id=?1 AND canceled_local_ms IS NULL",
                params![message.id, attempt, now_ms, deadline_ms],
            )?;
            if changed != 1 {
                return Err(Error::Conflict);
            }
            let token = LeaseToken {
                profile: self.profile,
                message: message.id,
                attempt,
            };
            message.delivery = Delivery::Leased;
            Some(Claimed {
                token,
                message,
                deadline_ms,
            })
        } else {
            None
        };
        tx.commit()?;
        Ok(claim)
    }

    /// Late, repeated and already replaced lease tokens cannot settle a row.
    pub fn finish(&mut self, token: LeaseToken, outcome: Outcome, now_ms: i64) -> Result<()> {
        validate_time(now_ms)?;
        if token.profile != self.profile {
            return Err(Error::StaleLease);
        }
        let (phase, ready) = match outcome {
            Outcome::Confirmed => (Delivery::Confirmed, now_ms),
            Outcome::NotSentRetryAt(ready) if ready > now_ms => (Delivery::RetryScheduled, ready),
            Outcome::NotSentRetryAt(_) => return Err(Error::Invalid("retry time")),
            Outcome::Rejected => (Delivery::Rejected, now_ms),
            Outcome::Uncertain => (Delivery::Uncertain, now_ms),
        };
        let changed = self.conn.execute(
            "UPDATE outbox SET phase=?1, ready_ms=?2, leased_ms=NULL, deadline_ms=NULL
             WHERE message_id=?3 AND phase=1 AND attempt=?4 AND leased_ms<=?5 AND deadline_ms>?5
               AND canceled_local_ms IS NULL",
            params![phase as i64, ready, token.message, token.attempt, now_ms],
        )?;
        if changed != 1 {
            return Err(Error::StaleLease);
        }
        Ok(())
    }

    /// A separate reconciliation decision is necessary for an uncertain row.
    pub fn reconcile(&mut self, message: MessageId, result: Reconciled, now_ms: i64) -> Result<()> {
        validate_time(now_ms)?;
        if message <= 0 {
            return Err(Error::Invalid("message"));
        }
        let phase = match result {
            Reconciled::AcceptanceConfirmed => Delivery::Confirmed,
            Reconciled::NonAcceptanceConfirmed => Delivery::Queued,
        };
        let changed = self.conn.execute(
            "UPDATE outbox SET phase=?1, ready_ms=?2
             WHERE message_id=?3 AND phase=3 AND canceled_local_ms IS NULL",
            params![phase as i64, now_ms, message],
        )?;
        if changed != 1 {
            return Err(Error::NotUncertain);
        }
        Ok(())
    }
}

fn expire(conn: &Connection, now_ms: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE outbox SET phase=3, leased_ms=NULL, deadline_ms=NULL
         WHERE phase=1 AND deadline_ms<=?1 AND canceled_local_ms IS NULL",
        [now_ms],
    )
}

fn validate_message_text(text: &str) -> Result<()> {
    if text.len() > MAX_MESSAGE_TEXT_BYTES || text.trim().is_empty() || text.contains('\0') {
        return Err(Error::Invalid("message text"));
    }
    Ok(())
}

fn validate_request_key(request_key: &str) -> Result<()> {
    if request_key.is_empty()
        || request_key.len() > 96
        || !request_key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-:".contains(&c))
    {
        return Err(Error::Invalid("request key"));
    }
    Ok(())
}

fn validate_time(ms: i64) -> Result<()> {
    if ms < 0 {
        return Err(Error::Invalid("time"));
    }
    Ok(())
}

fn decode_message(row: &Row<'_>, forwarded_at: usize) -> rusqlite::Result<Message> {
    Ok(Message {
        id: row.get(0)?,
        conversation: row.get(1)?,
        body: row.get(2)?,
        reply_to: row.get(3)?,
        created_ms: row.get(4)?,
        delivery: Delivery::parse(row, 5)?,
        #[cfg(target_os = "linux")]
        group_author: None,
        #[cfg(target_os = "linux")]
        received_media: None,
        #[cfg(target_os = "linux")]
        linked_poll: None,
        #[cfg(target_os = "linux")]
        linked_quote: None,
        #[cfg(target_os = "linux")]
        linked_reactions: [0; 7],
        #[cfg(target_os = "linux")]
        edited_on_whatsapp: false,
        #[cfg(target_os = "linux")]
        revoked_on_whatsapp: false,
        forwarded_locally: row.get(forwarded_at)?,
        edited_locally: row.get(forwarded_at + 1)?,
        #[cfg(target_os = "linux")]
        image: None,
    })
}

pub(crate) fn decorate_whatsapp_metadata(conn: &Connection, rows: &mut [Message]) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        whatsapp_text::groups::decorate_authors(conn, rows)?;
        whatsapp_text::media::decorate(conn, rows)?;
        whatsapp_text::relations::decorate(conn, rows)?;
        whatsapp_text::lifecycle::decorate(conn, rows)?;
        whatsapp_text::polls::decorate(conn, rows)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (conn, rows);
        Ok(())
    }
}

fn decode_message_with_image(row: &Row<'_>) -> rusqlite::Result<Message> {
    let message = decode_message(row, 9)?;
    #[cfg(target_os = "linux")]
    let message = Message {
        image: image_message::decode_image(row, 6)?,
        ..message
    };
    Ok(message)
}

/// Insert message, index and queued outbox row inside the caller's
/// transaction. Callers resolve request identity and payload kind first;
/// image callers must bind their verified image before committing.
pub(crate) fn insert_text_outbox(
    tx: &rusqlite::Transaction<'_>,
    cmd: SendText<'_>,
) -> Result<MessageId> {
    let valid: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM conversations WHERE id=?1)
             AND (?2 IS NULL OR EXISTS (
                 SELECT 1 FROM messages WHERE conversation_id=?1 AND id=?2))",
        params![cmd.conversation, cmd.reply_to],
        |r| r.get(0),
    )?;
    if !valid {
        return Err(Error::MissingReference);
    }
    tx.execute(
        "INSERT INTO messages(conversation_id,request_key,body,reply_message_id,created_ms)
         VALUES (?1,?2,?3,?4,?5)",
        params![
            cmd.conversation,
            cmd.request_key,
            cmd.text,
            cmd.reply_to,
            cmd.now_ms
        ],
    )?;
    let id = tx.last_insert_rowid();
    search::index_text(tx, id, cmd.conversation, cmd.text)?;
    tx.execute(
        "INSERT INTO outbox(message_id,phase,ready_ms) VALUES (?1,0,?2)",
        params![id, cmd.now_ms],
    )?;
    Ok(id)
}

pub(crate) fn existing_request(
    conn: &Connection,
    cmd: SendText<'_>,
    image: Option<&str>,
) -> Result<Option<MessageId>> {
    let old = conn
        .query_row(
            "SELECT m.id, m.conversation_id, m.body, m.reply_message_id, a.digest,
                (EXISTS (SELECT 1 FROM draft_enqueues e WHERE e.message_id=m.id)
                 OR EXISTS(SELECT 1 FROM forward_text_enqueues f WHERE f.message_id=m.id))
         FROM messages m LEFT JOIN message_images a ON m.id=a.message_id
         WHERE m.request_key=?1",
            [cmd.request_key],
            |r| {
                Ok((
                    r.get::<_, MessageId>(0)?,
                    r.get::<_, ConversationId>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<MessageId>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            },
        )
        .optional()?;
    match old {
        None => Ok(None),
        Some((id, chat, body, quote, digest, false))
            if chat == cmd.conversation
                && body == cmd.text
                && quote == cmd.reply_to
                && digest.as_deref() == image =>
        {
            Ok(Some(id))
        }
        Some(_) => Err(Error::Conflict),
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let app_id: i64 = tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let mut current = if app_id == 0 && version == 0 {
        let has_user_schema: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%')",
            [],
            |r| r.get(0),
        )?;
        if has_user_schema {
            return Err(Error::ForeignDatabase);
        }
        tx.execute_batch(INITIAL)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", 1)?;
        1
    } else if app_id != APPLICATION_ID {
        return Err(Error::ForeignDatabase);
    } else if !(1..=SCHEMA).contains(&version) {
        return Err(Error::UnsupportedVersion(version));
    } else {
        version
    };
    if current == 1 {
        tx.execute_batch(INBOUND)?;
        tx.pragma_update(None, "user_version", 2)?;
        current = 2;
    }
    if current == 2 {
        tx.execute_batch(FIXTURE_RECEIPTS)?;
        tx.pragma_update(None, "user_version", 3)?;
        current = 3;
    }
    if current == 3 {
        tx.execute_batch(search::MIGRATION)?;
        tx.pragma_update(None, "user_version", 4)?;
        current = 4;
    }
    if current == 4 {
        tx.execute_batch(inbox_state::MIGRATION)?;
        tx.pragma_update(None, "user_version", 5)?;
        current = 5;
    }
    if current == 5 {
        tx.execute_batch(FIXTURE_GROUPS)?;
        tx.pragma_update(None, "user_version", 6)?;
        current = 6;
    }
    if current == 6 {
        tx.execute_batch(IMAGE_MESSAGES)?;
        tx.pragma_update(None, "user_version", 7)?;
        current = 7;
    }
    if current == 7 {
        tx.execute_batch(FIXTURE_GROUP_POLLS)?;
        tx.pragma_update(None, "user_version", 8)?;
        current = 8;
    }
    if current == 8 {
        tx.execute_batch(drafts::MIGRATION)?;
        tx.pragma_update(None, "user_version", 9)?;
        current = 9;
    }
    if current == 9 {
        tx.execute_batch(FIXTURE_POLL_DISCOVERY)?;
        tx.pragma_update(None, "user_version", 10)?;
        current = 10;
    }
    if current == 10 {
        tx.execute_batch(desktop_preferences::MIGRATION)?;
        tx.pragma_update(None, "user_version", 11)?;
        current = 11;
    }
    if current == 11 {
        tx.execute_batch(reading_positions::MIGRATION)?;
        tx.pragma_update(None, "user_version", 12)?;
        current = 12;
    }
    if current == 12 {
        tx.execute_batch(local_chats::MIGRATION)?;
        tx.pragma_update(None, "user_version", 13)?;
        current = 13;
    }
    if current == 13 {
        tx.execute_batch(message_stars::MIGRATION)?;
        tx.pragma_update(None, "user_version", 14)?;
        current = 14;
    }
    if current == 14 {
        tx.execute_batch(inbox_state::FAVOURITES_MIGRATION)?;
        tx.pragma_update(None, "user_version", 15)?;
        current = 15;
    }
    if current == 15 {
        tx.execute_batch(forward_text::MIGRATION)?;
        tx.pragma_update(None, "user_version", 16)?;
        current = 16;
    }
    if current == 16 {
        tx.execute_batch(queued_text_edit::MIGRATION)?;
        tx.pragma_update(None, "user_version", 17)?;
        current = 17;
    }
    if current == 17 {
        tx.execute_batch(queued_text_cancel::MIGRATION)?;
        tx.pragma_update(None, "user_version", 18)?;
        current = 18;
    }
    if current == 18 {
        local_chat_names::validate_v18_creation_names(&tx)?;
        tx.execute_batch(local_chat_names::MIGRATION)?;
        tx.pragma_update(None, "user_version", 19)?;
        current = 19;
    }
    if current == 19 {
        tx.execute_batch(message_reactions::MIGRATION)?;
        tx.pragma_update(None, "user_version", 20)?;
        current = 20;
    }
    if current == 20 {
        tx.execute_batch(workspace_message_pins::MIGRATION)?;
        tx.pragma_update(None, "user_version", 21)?;
        current = 21;
    }
    if current == 21 {
        tx.execute_batch(group_info::MIGRATION)?;
        tx.pragma_update(None, "user_version", 22)?;
        current = 22;
    }
    if current == 22 {
        tx.execute_batch(include_str!("../migrations/0023-local-pdfs.sql"))?;
        tx.pragma_update(None, "user_version", 23)?;
        current = 23;
    }
    if current == 23 {
        tx.execute_batch(include_str!("../migrations/0024-linked-whatsapp-text.sql"))?;
        tx.pragma_update(None, "user_version", 24)?;
        current = 24;
    }
    if current == 24 {
        tx.execute_batch(include_str!(
            "../migrations/0025-linked-whatsapp-attempts.sql"
        ))?;
        tx.pragma_update(None, "user_version", 25)?;
        current = 25;
    }
    if current == 25 {
        tx.execute_batch(include_str!(
            "../migrations/0026-linked-contact-directory.sql"
        ))?;
        tx.pragma_update(None, "user_version", 26)?;
        current = 26;
    }
    if current == 26 {
        tx.execute_batch(include_str!(
            "../migrations/0027-linked-whatsapp-groups.sql"
        ))?;
        tx.pragma_update(None, "user_version", 27)?;
        current = 27;
    }
    if current == 27 {
        tx.execute_batch(include_str!(
            "../migrations/0028-linked-whatsapp-receipts.sql"
        ))?;
        tx.pragma_update(None, "user_version", 28)?;
        current = 28;
    }
    if current == 28 {
        tx.execute_batch(include_str!(
            "../migrations/0029-linked-whatsapp-attachment-metadata.sql"
        ))?;
        tx.pragma_update(None, "user_version", 29)?;
        current = 29;
    }
    if current == 29 {
        tx.execute_batch(include_str!(
            "../migrations/0030-linked-whatsapp-relations.sql"
        ))?;
        tx.pragma_update(None, "user_version", 30)?;
        current = 30;
    }
    if current == 30 {
        tx.execute_batch(include_str!(
            "../migrations/0031-linked-whatsapp-lifecycle.sql"
        ))?;
        tx.pragma_update(None, "user_version", 31)?;
        current = 31;
    }
    if current == 31 {
        tx.execute_batch(include_str!("../migrations/0032-linked-whatsapp-stars.sql"))?;
        tx.pragma_update(None, "user_version", 32)?;
        current = 32;
    }
    if current == 32 {
        tx.execute_batch(include_str!(
            "../migrations/0033-linked-whatsapp-inbox-settings.sql"
        ))?;
        tx.pragma_update(None, "user_version", 33)?;
        current = 33;
    }
    if current == 33 {
        tx.execute_batch(include_str!(
            "../migrations/0034-linked-whatsapp-read-marks.sql"
        ))?;
        tx.pragma_update(None, "user_version", 34)?;
        current = 34;
    }
    if current == 34 {
        tx.execute_batch(include_str!(
            "../migrations/0035-linked-whatsapp-own-targets.sql"
        ))?;
        tx.pragma_update(None, "user_version", 35)?;
        current = 35;
    }
    if current == 35 {
        tx.execute_batch(include_str!("../migrations/0036-linked-whatsapp-audio.sql"))?;
        tx.pragma_update(None, "user_version", 36)?;
        current = 36;
    }
    if current == 36 {
        tx.execute_batch(include_str!("../migrations/0037-linked-whatsapp-polls.sql"))?;
        tx.pragma_update(None, "user_version", 37)?;
        current = 37;
    }
    if current == 37 {
        tx.execute_batch(include_str!(
            "../migrations/0038-linked-whatsapp-context.sql"
        ))?;
        tx.pragma_update(None, "user_version", 38)?;
        current = 38;
    }
    if current == 38 {
        tx.execute_batch(include_str!(
            "../migrations/0039-linked-whatsapp-static-stickers.sql"
        ))?;
        tx.pragma_update(None, "user_version", 39)?;
        current = 39;
    }
    if current == 39 {
        tx.execute_batch(include_str!(
            "../migrations/0040-linked-whatsapp-ordinary-video.sql"
        ))?;
        tx.pragma_update(None, "user_version", 40)?;
        current = 40;
    }
    if current == 40 {
        tx.execute_batch(include_str!(
            "../migrations/0041-linked-whatsapp-static-location.sql"
        ))?;
        tx.pragma_update(None, "user_version", 41)?;
        current = 41;
    }
    if current == 41 {
        tx.execute_batch(include_str!(
            "../migrations/0042-linked-whatsapp-delete-for-me.sql"
        ))?;
        tx.pragma_update(None, "user_version", 42)?;
        current = 42;
    }
    if current == 42 {
        tx.execute_batch(include_str!(
            "../migrations/0043-linked-whatsapp-link-previews.sql"
        ))?;
        tx.pragma_update(None, "user_version", 43)?;
        current = 43;
    }
    if current == 43 {
        tx.execute_batch(include_str!(
            "../migrations/0044-linked-saved-date-navigation.sql"
        ))?;
        tx.pragma_update(None, "user_version", 44)?;
        current = 44;
    }
    if current == 44 {
        tx.execute_batch(include_str!(
            "../migrations/0045-linked-direct-device-echoes.sql"
        ))?;
        tx.pragma_update(None, "user_version", 45)?;
        current = 45;
    }
    if current == 45 {
        tx.execute_batch(include_str!(
            "../migrations/0046-linked-group-device-echoes.sql"
        ))?;
        tx.pragma_update(None, "user_version", 46)?;
        current = 46;
    }
    if current == 46 {
        tx.execute_batch(include_str!(
            "../migrations/0047-linked-whatsapp-group-mentions.sql"
        ))?;
        tx.pragma_update(None, "user_version", 47)?;
    }
    tx.commit()?;
    Ok(())
}

pub mod application;

#[cfg(test)]
mod tests;
