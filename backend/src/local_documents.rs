//! Workspace Direct local PDF collection, separate from messages and delivery.
//! Owned, bounded bytes and the immutable receipt share a SQLite transaction.
//! No original path, extraction, rendering, cache or remote action.

use std::{fmt, fs::File, num::NonZeroI64, sync::Arc};

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::{
    ConversationId, Error, Result, Store, application::PdfMediaPermit,
    conversation_identity::FIRST_ALLOCATED_CONVERSATION, local_chat_names, validate_time,
};

mod format;
mod pdf_copy;
pub use pdf_copy::{PdfCopyOutcome, PdfCopyRoot, PdfCopyUnavailable};
pub(crate) use pdf_copy::{publish_linked_copy, publish_pdf_copy};

pub const MAX_PDF_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PDF_RECORDS: usize = 64;
pub const MAX_PDF_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_DOCUMENT_PAGE: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DocumentId(NonZeroI64);

impl DocumentId {
    pub fn new(value: i64) -> Option<Self> {
        NonZeroI64::new(value).filter(|id| id.get() > 0).map(Self)
    }

    pub fn get(self) -> i64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    profile: [u8; 16],
    directory: (u64, u64),
    chat: ConversationId,
    origin: [u8; 16],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DocumentChatStamp {
    owner: Owner,
    epoch: [u8; 32],
}

impl DocumentChatStamp {
    pub fn conversation(self) -> ConversationId {
        self.owner.chat
    }

    pub(crate) fn belongs_to(self, profile: [u8; 16], directory: (u64, u64)) -> bool {
        self.owner.profile == profile && self.owner.directory == directory
    }
}

#[derive(PartialEq, Eq)]
pub struct DocumentChat {
    pub conversation: ConversationId,
    pub title: String,
    pub stamp: DocumentChatStamp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DocumentCursor {
    owner: Owner,
    id: DocumentId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SavedDocumentRef {
    stamp: DocumentChatStamp,
    id: DocumentId,
    digest: [u8; 32],
    byte_size: u64,
    saved_ms: i64,
}

impl SavedDocumentRef {
    pub(crate) fn id(self) -> DocumentId {
        self.id
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SavedDocument {
    pub id: DocumentId,
    pub conversation: ConversationId,
    pub byte_size: u64,
    pub saved_ms: i64,
    pub reference: SavedDocumentRef,
}

#[derive(PartialEq, Eq)]
pub struct DocumentPage {
    pub rows: Vec<SavedDocument>,
    pub next: Option<DocumentCursor>,
}

/// Observed at the opener on the same held descriptor, before handing it to
/// the media actor. This is a custody check, not permission to read a file or
/// a claim against arbitrary same-UID timestamp manipulation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PdfFileProof {
    device: u64,
    inode: u64,
    byte_size: u64,
    modified_secs: i64,
    modified_nsecs: i64,
}

impl PdfFileProof {
    pub fn new(
        device: u64,
        inode: u64,
        byte_size: u64,
        modified_secs: i64,
        modified_nsecs: i64,
    ) -> Result<Self> {
        if !(1..=MAX_PDF_BYTES as u64).contains(&byte_size)
            || !(0..1_000_000_000).contains(&modified_nsecs)
        {
            return Err(Error::Invalid("local PDF file proof or size"));
        }
        Ok(Self {
            device,
            inode,
            byte_size,
            modified_secs,
            modified_nsecs,
        })
    }
}

// A live media permit follows the single owned payload into the Save command.
// Public synchronous Store callers use the same bytes/validation without an
// actor or a media permit. No mutable slice or owning bytes leave this module.
pub struct PreparedPdf {
    stamp: DocumentChatStamp,
    digest: [u8; 32],
    bytes: Box<[u8]>,
    permit: Option<Arc<PdfMediaPermit>>,
}

impl PreparedPdf {
    pub fn byte_size(&self) -> u64 {
        self.bytes.len() as u64
    }

    pub fn save_intent(&self, request_key: [u8; 16], now_ms: i64) -> Result<PdfSaveIntent> {
        let intent = PdfSaveIntent {
            stamp: self.stamp,
            request_key,
            digest: self.digest,
            byte_size: self.byte_size(),
            saved_ms: now_ms,
        };
        intent.validate()?;
        Ok(intent)
    }

    pub(crate) fn from_file(
        stamp: DocumentChatStamp,
        file: File,
        proof: PdfFileProof,
        permit: Option<Arc<PdfMediaPermit>>,
    ) -> Result<Self> {
        let bytes = format::snapshot(file, proof, || {
            permit.as_ref().is_some_and(|job| job.cancelled())
        })?;
        let digest = Sha256::digest(&bytes).into();
        Ok(Self {
            stamp,
            digest,
            bytes,
            permit,
        })
    }

    pub(crate) fn permit(&self) -> Option<&Arc<PdfMediaPermit>> {
        self.permit.as_ref()
    }

    pub(crate) fn validate_intent(&self, intent: PdfSaveIntent) -> Result<()> {
        if self.save_intent(intent.request_key, intent.saved_ms)? != intent {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

/// Frozen exact intent. No open descriptor, bytes, name, or path is retained.
/// The explicit receipt read is safe after a dropped/different reply ticket.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PdfSaveIntent {
    stamp: DocumentChatStamp,
    request_key: [u8; 16],
    digest: [u8; 32],
    byte_size: u64,
    saved_ms: i64,
}

impl PdfSaveIntent {
    fn validate(self) -> Result<()> {
        if self.request_key == [0; 16] {
            return Err(Error::Invalid("local PDF request key"));
        }
        if !(1..=MAX_PDF_BYTES as u64).contains(&self.byte_size) {
            return Err(Error::Invalid("local PDF size"));
        }
        validate_time(self.saved_ms)
    }

    fn proof(self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"wasabi/local-pdf/save-receipt/v1\0");
        hash.update(self.stamp.owner.profile);
        // Filesystem identity is verified on every request, not persisted in
        // the receipt digest. A stored document can reopen in its owner.
        hash.update(self.stamp.owner.chat.to_be_bytes());
        hash.update(self.stamp.owner.origin);
        hash.update(self.stamp.epoch);
        hash.update(self.request_key);
        hash.update(self.digest);
        hash.update(self.byte_size.to_be_bytes());
        hash.update(self.saved_ms.to_be_bytes());
        hash.finalize().into()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PdfSaveOutcome {
    Saved(SavedDocument),
    AlreadyStored(SavedDocument),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PdfReceipt {
    Missing,
    Stored(SavedDocument),
}

macro_rules! private_debug {
    ($($ty:ident),+ $(,)?) => {
        $(impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($ty)).finish_non_exhaustive()
            }
        })+
    };
}

private_debug!(
    DocumentId,
    DocumentChat,
    DocumentChatStamp,
    DocumentCursor,
    DocumentPage,
    PreparedPdf,
    PdfFileProof,
    PdfSaveIntent,
    SavedDocument,
    SavedDocumentRef,
    PdfSaveOutcome,
    PdfReceipt,
);

pub(crate) fn validate_chat(chat: ConversationId) -> Result<()> {
    if chat <= 0 {
        return Err(Error::Invalid("local PDF chat"));
    }
    Ok(())
}

pub(crate) fn validate_page(
    stamp: DocumentChatStamp,
    before: Option<DocumentCursor>,
    limit: usize,
) -> Result<()> {
    if before.is_some_and(|cursor| cursor.owner != stamp.owner)
        || !(1..=MAX_DOCUMENT_PAGE).contains(&limit)
    {
        return Err(Error::Invalid("local PDF page scope or limit"));
    }
    Ok(())
}

// Use the v19 bounded canonical title/origin validation in this same snapshot.
// No title is read for a non-ledger chat, an archived chat or a different owner.
const OWNER_SQL: &str = "SELECT
        CASE WHEN typeof(l.request_key)='blob' AND length(l.request_key)=16
             AND l.request_key<>zeroblob(16) THEN l.request_key END,
        COALESCE(p.revision,0)
    FROM local_chat_creations l
    JOIN conversations c ON c.id=l.conversation_id
    LEFT JOIN fixture_groups g ON g.conversation_id=c.id
    LEFT JOIN conversation_preferences p ON p.conversation_id=c.id
    WHERE c.id=?1 AND g.conversation_id IS NULL AND COALESCE(p.archived,0)=0
        AND COALESCE(p.revision,0)>=0";

fn read_chat(
    conn: &Connection,
    profile: [u8; 16],
    directory: (u64, u64),
    chat: ConversationId,
    expected: Option<DocumentChatStamp>,
) -> Result<DocumentChat> {
    validate_chat(chat)?;
    if chat < FIRST_ALLOCATED_CONVERSATION {
        return Err(Error::MissingReference);
    }
    let (origin, prefs_revision) = conn
        .query_row(OWNER_SQL, [chat], |r| {
            Ok((r.get::<_, Option<[u8; 16]>>(0)?, r.get::<_, i64>(1)?))
        })
        .optional()?
        .ok_or(Error::MissingReference)?;
    if expected.is_some_and(|stamp| Some(stamp.owner.origin) != origin) {
        return Err(Error::MissingReference);
    }
    let origin = origin.ok_or(Error::MissingReference)?;
    let name = local_chat_names::read_name(conn, profile, chat)?.ok_or(Error::MissingReference)?;
    let mut epoch = Sha256::new();
    epoch.update(b"wasabi/local-pdf/direct-chat-review/v1\0");
    epoch.update(name.version.revision_for_documents().to_be_bytes());
    epoch.update(prefs_revision.to_be_bytes());
    epoch.update(name.chat.label.as_bytes());
    let stamp = DocumentChatStamp {
        owner: Owner {
            profile,
            directory,
            chat,
            origin,
        },
        epoch: epoch.finalize().into(),
    };
    if expected.is_some_and(|expected| expected != stamp) {
        return Err(Error::Conflict);
    }
    Ok(DocumentChat {
        conversation: chat,
        title: name.chat.label,
        stamp,
    })
}

// Receipt readback accepts rename/Archive of the same original Direct, not
// reuse of its numeric chat ID. It does not look at replacement titles.
const RECEIPT_OWNER_SQL: &str = "SELECT 1 FROM local_chat_creations l
    JOIN conversations c ON c.id=l.conversation_id
    LEFT JOIN fixture_groups g ON g.conversation_id=c.id
    WHERE c.id=?1 AND l.request_key=?2 AND g.conversation_id IS NULL";

fn check_receipt_owner(conn: &Connection, owner: Owner) -> Result<()> {
    conn.query_row(RECEIPT_OWNER_SQL, params![owner.chat, owner.origin], |_| {
        Ok(())
    })
    .optional()?
    .ok_or(Error::MissingReference)
}

const RECEIPT_SQL: &str = "SELECT r.id,r.conversation_id,
       CASE WHEN length(r.direct_origin)=16 THEN r.direct_origin END,
       CASE WHEN length(r.digest)=32 THEN r.digest END,
       r.byte_size,r.saved_ms,
       b.document_id IS NOT NULL AND b.byte_size=r.byte_size AND length(b.data)=r.byte_size,
       CASE WHEN length(r.intent)=32 THEN r.intent END
    FROM local_pdf_receipts r LEFT JOIN local_pdf_bytes b ON b.document_id=r.id
    WHERE r.request_key=?1";

const PAGE_SQL: &str = "SELECT r.id,r.conversation_id,
       CASE WHEN length(r.direct_origin)=16 THEN r.direct_origin END,
       CASE WHEN length(r.digest)=32 THEN r.digest END,
       r.byte_size,r.saved_ms,
       b.document_id IS NOT NULL AND b.byte_size=r.byte_size AND length(b.data)=r.byte_size
    FROM local_pdf_receipts r LEFT JOIN local_pdf_bytes b ON b.document_id=r.id
    WHERE r.conversation_id=?1 AND r.id<=?2 ORDER BY r.id DESC LIMIT ?3";

fn saved_row(row: &Row<'_>, stamp: DocumentChatStamp) -> Result<SavedDocument> {
    let id = DocumentId::new(row.get(0)?).ok_or(Error::Conflict)?;
    let conversation: ConversationId = row.get(1)?;
    let origin: Option<[u8; 16]> = row.get(2)?;
    let digest: Option<[u8; 32]> = row.get(3)?;
    let size: i64 = row.get(4)?;
    let saved_ms: i64 = row.get(5)?;
    if conversation != stamp.owner.chat
        || origin != Some(stamp.owner.origin)
        || !(1..=MAX_PDF_BYTES as i64).contains(&size)
        || saved_ms < 0
        || !row.get::<_, bool>(6)?
    {
        return Err(Error::Conflict);
    }
    let digest = digest.ok_or(Error::Conflict)?;
    let byte_size = size as u64;
    Ok(SavedDocument {
        id,
        conversation,
        byte_size,
        saved_ms,
        reference: SavedDocumentRef {
            stamp,
            id,
            digest,
            byte_size,
            saved_ms,
        },
    })
}

fn receipt(conn: &Connection, intent: PdfSaveIntent) -> Result<PdfReceipt> {
    let mut select = conn.prepare_cached(RECEIPT_SQL)?;
    let mut rows = select.query([intent.request_key])?;
    let Some(row) = rows.next()? else {
        return Ok(PdfReceipt::Missing);
    };
    let doc = saved_row(row, intent.stamp)?;
    let proof: Option<[u8; 32]> = row.get(7)?;
    if proof != Some(intent.proof())
        || doc.reference.digest != intent.digest
        || doc.byte_size != intent.byte_size
        || doc.saved_ms != intent.saved_ms
    {
        return Err(Error::Conflict);
    }
    Ok(PdfReceipt::Stored(doc))
}

// A bounded aggregate sees every permitted record plus a corruption sentinel.
// Do not load bytes; SQLite obtains blob lengths without returning the data.
const QUOTA_SQL: &str = "SELECT count(*),COALESCE(sum(r.byte_size),0),
       count(b.document_id),COALESCE(sum(length(b.data)),0)
    FROM (SELECT id,byte_size FROM local_pdf_receipts ORDER BY id LIMIT ?1) r
    LEFT JOIN local_pdf_bytes b ON b.document_id=r.id AND b.byte_size=r.byte_size";

fn check_quota(conn: &Connection, bytes: u64) -> Result<()> {
    let (records, total, attached, actual): (i64, i64, i64, i64) =
        conn.query_row(QUOTA_SQL, [(MAX_PDF_RECORDS + 1) as i64], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
    if records != attached || actual != total || total < 0 {
        return Err(Error::Conflict);
    }
    if records >= MAX_PDF_RECORDS as i64
        || (total as u64)
            .checked_add(bytes)
            .is_none_or(|sum| sum > MAX_PDF_TOTAL_BYTES)
    {
        return Err(Error::Invalid("local PDF storage limit"));
    }
    Ok(())
}

const VERIFIED_SQL: &str = "SELECT b.data
    FROM local_pdf_receipts r JOIN local_pdf_bytes b ON b.document_id=r.id AND b.byte_size=r.byte_size
    WHERE r.id=?1 AND r.conversation_id=?2 AND r.direct_origin=?3 AND r.digest=?4
        AND r.byte_size=?5 AND r.saved_ms=?6 AND length(b.data)=r.byte_size
        AND r.byte_size BETWEEN 1 AND 8388608";

impl Store {
    fn pdf_directory(&self) -> Result<(u64, u64)> {
        self.attachment_profile
            .as_ref()
            .map(crate::attachments::AttachmentProfile::identity)
            .ok_or(Error::MissingReference)
    }

    fn verify_owner(&self, stamp: DocumentChatStamp) -> Result<(u64, u64)> {
        let directory = self.pdf_directory()?;
        if !stamp.belongs_to(self.profile, directory) {
            return Err(Error::MissingReference);
        }
        Ok(directory)
    }

    pub fn pdf_chat(&self, chat: ConversationId) -> Result<DocumentChat> {
        let directory = self.pdf_directory()?;
        let tx = self.conn.unchecked_transaction()?;
        let resolved = read_chat(&tx, self.profile, directory, chat, None)?;
        tx.commit()?;
        Ok(resolved)
    }

    pub(crate) fn check_pdf_chat(&self, stamp: DocumentChatStamp) -> Result<()> {
        let directory = self.verify_owner(stamp)?;
        let tx = self.conn.unchecked_transaction()?;
        read_chat(&tx, self.profile, directory, stamp.owner.chat, Some(stamp))?;
        tx.commit()?;
        Ok(())
    }

    /// Synchronous File-only API for non-render callers. Studio prepares on
    /// its bounded media worker and never passes an original pathname.
    pub fn prepare_pdf(
        &self,
        stamp: DocumentChatStamp,
        file: File,
        proof: PdfFileProof,
    ) -> Result<PreparedPdf> {
        self.check_pdf_chat(stamp)?;
        PreparedPdf::from_file(stamp, file, proof, None)
    }

    pub fn save_pdf(
        &mut self,
        prepared: PreparedPdf,
        intent: PdfSaveIntent,
    ) -> Result<PdfSaveOutcome> {
        prepared.validate_intent(intent)?;
        let directory = self.verify_owner(intent.stamp)?;
        let owner = intent.stamp.owner;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_receipt_owner(&tx, owner)?;
        if let PdfReceipt::Stored(saved) = receipt(&tx, intent)? {
            return Ok(PdfSaveOutcome::AlreadyStored(saved));
        }
        read_chat(&tx, self.profile, directory, owner.chat, Some(intent.stamp))?;
        check_quota(&tx, intent.byte_size)?;
        let proof = intent.proof();
        let inserted = tx.execute(
            "INSERT INTO local_pdf_receipts(conversation_id,direct_origin,request_key,intent,digest,byte_size,saved_ms)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![owner.chat, owner.origin, intent.request_key, proof, intent.digest, intent.byte_size as i64, intent.saved_ms],
        )?;
        let id = DocumentId::new(tx.last_insert_rowid()).ok_or(Error::Conflict)?;
        if inserted != 1
            || tx.execute(
                "INSERT INTO local_pdf_bytes(document_id,byte_size,data) VALUES(?1,?2,?3)",
                params![id.get(), intent.byte_size as i64, prepared.bytes.as_ref()],
            )? != 1
        {
            return Err(Error::Conflict);
        }
        tx.commit()?;
        Ok(PdfSaveOutcome::Saved(SavedDocument {
            id,
            conversation: owner.chat,
            byte_size: intent.byte_size,
            saved_ms: intent.saved_ms,
            reference: SavedDocumentRef {
                stamp: intent.stamp,
                id,
                digest: intent.digest,
                byte_size: intent.byte_size,
                saved_ms: intent.saved_ms,
            },
        }))
    }

    /// Stored proof, not an automatic retry or proof that bytes were opened.
    pub fn pdf_receipt(&self, intent: PdfSaveIntent) -> Result<PdfReceipt> {
        intent.validate()?;
        self.verify_owner(intent.stamp)?;
        let tx = self.conn.unchecked_transaction()?;
        check_receipt_owner(&tx, intent.stamp.owner)?;
        let result = receipt(&tx, intent)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn pdf_page(
        &self,
        stamp: DocumentChatStamp,
        before: Option<DocumentCursor>,
        limit: usize,
    ) -> Result<DocumentPage> {
        validate_page(stamp, before, limit)?;
        let directory = self.verify_owner(stamp)?;
        let tx = self.conn.unchecked_transaction()?;
        read_chat(&tx, self.profile, directory, stamp.owner.chat, Some(stamp))?;
        let mut rows = Vec::with_capacity(limit);
        let mut next = None;
        {
            let mut select = tx.prepare_cached(PAGE_SQL)?;
            let through = before.map_or(i64::MAX, |cursor| cursor.id.get() - 1);
            let mut hits = select.query(params![stamp.owner.chat, through, (limit + 1) as i64])?;
            while let Some(row) = hits.next()? {
                if rows.len() == limit {
                    next = rows.last().map(|last: &SavedDocument| DocumentCursor {
                        owner: stamp.owner,
                        id: last.id,
                    });
                    break;
                }
                rows.push(saved_row(row, stamp)?);
            }
        }
        tx.commit()?;
        Ok(DocumentPage { rows, next })
    }

    /// Only internal worker code can fetch complete PDF bytes; even then the
    /// entire bounded SQLite blob is hash- and envelope-verified first.
    pub(crate) fn verified_pdf(&self, reference: SavedDocumentRef) -> Result<Box<[u8]>> {
        let directory = self.verify_owner(reference.stamp)?;
        let owner = reference.stamp.owner;
        let tx = self.conn.unchecked_transaction()?;
        read_chat(
            &tx,
            self.profile,
            directory,
            owner.chat,
            Some(reference.stamp),
        )?;
        let data: Vec<u8> = tx
            .query_row(
                VERIFIED_SQL,
                params![
                    reference.id().get(),
                    owner.chat,
                    owner.origin,
                    reference.digest,
                    reference.byte_size as i64,
                    reference.saved_ms
                ],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::MissingReference)?;
        let digest: [u8; 32] = Sha256::digest(&data).into();
        if data.len() as u64 != reference.byte_size
            || digest != reference.digest
            || !format::envelope(&data)
        {
            return Err(Error::Invalid("stored local PDF bytes"));
        }
        tx.commit()?;
        Ok(data.into_boxed_slice())
    }
}

#[cfg(test)]
mod tests;
