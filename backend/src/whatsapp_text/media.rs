use crate::{
    ConversationId, Delivery, Error, Message, MessageId, Result, Store,
    attachments::AttachmentProfile,
    local_documents::{PdfCopyOutcome, PdfCopyRoot, PdfCopyUnavailable, publish_linked_copy},
};

use super::{Scope, lower_hex};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

pub(crate) const NO_CAPTION_MARKER: &str = "[WhatsApp attachment]";
pub(crate) const MAX_DECLARED_SIZE: u64 = 2_147_483_648;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum MediaKind {
    ImageJpeg = 1,
    ImagePng = 2,
    Pdf = 3,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DeclaredMedia {
    pub kind: MediaKind,
    pub byte_size: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReceivedMedia {
    pub declared: DeclaredMedia,
    pub has_caption: bool,
}

fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReceivedMedia> {
    let kind = match row.get(0)? {
        1_i64 => MediaKind::ImageJpeg,
        2 => MediaKind::ImagePng,
        3 => MediaKind::Pdf,
        n => return Err(rusqlite::Error::IntegralValueOutOfRange(0, n)),
    };
    let byte_size: Option<u64> = row.get(1)?;
    if byte_size.is_some_and(|n| !(1..=MAX_DECLARED_SIZE).contains(&n)) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let has_caption = match row.get(2)? {
        0_i64 => false,
        1 => true,
        n => return Err(rusqlite::Error::IntegralValueOutOfRange(2, n)),
    };
    Ok(ReceivedMedia {
        declared: DeclaredMedia { kind, byte_size },
        has_caption,
    })
}

pub(crate) fn attest(
    tx: &Transaction<'_>,
    chat: ConversationId,
    message: MessageId,
    want: Option<ReceivedMedia>,
    applied: bool,
) -> Result<()> {
    if applied {
        if let Some(media) = want {
            tx.execute(
                "INSERT INTO whatsapp_received_attachments(message_id,conversation_id,content_kind,declared_size,has_caption)
                 VALUES(?1,?2,?3,?4,?5)",
                params![message,chat,media.declared.kind as i64,media.declared.byte_size,media.has_caption],
            )?;
        }
        return Ok(());
    }
    let prior = tx
        .query_row(
            "SELECT content_kind,declared_size,has_caption FROM whatsapp_received_attachments
         WHERE conversation_id=?1 AND message_id=?2",
            params![chat, message],
            decode,
        )
        .optional()?;
    if prior == want {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

pub(crate) fn decorate(conn: &Connection, rows: &mut [Message]) -> Result<()> {
    let is_media = |r: &Message| {
        matches!(
            r.delivery,
            Delivery::WhatsAppMediaReceived | Delivery::WhatsAppGroupMediaReceived
        )
    };
    if !rows.iter().any(is_media) {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT content_kind,declared_size,has_caption FROM whatsapp_received_attachments
         WHERE conversation_id=?1 AND message_id=?2",
    )?;
    for row in rows.iter_mut().filter(|row| is_media(row)) {
        let media = stmt
            .query_row(params![row.conversation, row.id], decode)
            .optional()?
            .ok_or(Error::InboundLedger)?;
        if !media.has_caption && row.body != NO_CAPTION_MARKER {
            return Err(Error::InboundLedger);
        }
        row.received_media = Some(media);
    }
    Ok(())
}

pub const MAX_LINKED_COPY: u64 = 8 * 1024 * 1024;

/// A read-only attestation of the exact saved attachment, not a download
/// credential. Only the currently linked worker can resolve the two keys.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LinkedMediaReference {
    pub peer: Scope,
    pub event: Scope,
    pub kind: MediaKind,
    pub bytes: u64,
    message: MessageId,
    directory: (u64, u64),
}

impl LinkedMediaReference {
    /// Takes already authenticated bytes from the private worker pipe only.
    /// No arbitrary names or profiles are accepted. A format signature is
    /// merely a basic type check, never a claim that this file is safe to open.
    pub fn save_copy(
        self,
        root: &PdfCopyRoot,
        bytes: &[u8],
        still_requested: impl Fn() -> bool,
    ) -> std::result::Result<PdfCopyOutcome, PdfCopyUnavailable> {
        let signature = match self.kind {
            MediaKind::ImageJpeg => bytes.starts_with(&[0xff, 0xd8, 0xff]),
            MediaKind::ImagePng => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            MediaKind::Pdf => bytes.starts_with(b"%PDF-"),
        };
        if !signature || !root.binds(self.directory) || bytes.len() as u64 != self.bytes {
            return Err(PdfCopyUnavailable);
        }
        publish_linked_copy(root, self.message, self.kind, bytes, still_requested)
    }
}

fn opaque_event(text: &str) -> Option<Scope> {
    let mut out = [0; 32];
    if text.len() != out.len() * 2 {
        return None;
    }
    let nibble = |byte| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    for (pair, byte) in text.as_bytes().chunks_exact(2).zip(&mut out) {
        *byte = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    (out != [0; 32]).then_some(out)
}

impl Store {
    pub(crate) fn linked_media_reference(
        &self,
        account: Scope,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<LinkedMediaReference> {
        let directory = self
            .attachment_profile
            .as_ref()
            .map(AttachmentProfile::identity)
            .ok_or(Error::MissingReference)?;
        let (media, peer, group, stream, event) = self.conn.query_row(
            "SELECT a.content_kind,a.declared_size,a.has_caption,r.peer,r.kind,e.stream_key,e.event_key
             FROM whatsapp_received_attachments a
             JOIN whatsapp_text_routes r ON r.conversation_id=a.conversation_id
             JOIN messages m ON m.id=a.message_id AND m.conversation_id=a.conversation_id
             JOIN inbound_events e ON e.message_id=m.id
             LEFT JOIN conversation_preferences p ON p.conversation_id=m.conversation_id
             WHERE a.message_id=?1 AND a.conversation_id=?2 AND r.account_scope=?3
               AND COALESCE(p.archived,0)=0 AND a.declared_size BETWEEN 1 AND ?4
               AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
                    WHERE l.message_id=m.id AND l.conversation_id=m.conversation_id AND l.kind=2)
               AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)",
            params![message, chat, account, MAX_LINKED_COPY],
            |r| Ok((decode(r)?, r.get::<_, Scope>(3)?, r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?, r.get::<_, String>(6)?)),
        ).optional()?.ok_or(Error::MissingReference)?;
        let prefix = match group {
            0 => "/whatsapp-in/v1",
            1 => "/whatsapp-group-in/v1",
            _ => return Err(Error::InboundLedger),
        };
        if peer == [0; 32] || stream != format!("{prefix}/{}", lower_hex(&peer)) {
            return Err(Error::InboundLedger);
        }
        Ok(LinkedMediaReference {
            peer,
            event: opaque_event(&event).ok_or(Error::InboundLedger)?,
            kind: media.declared.kind,
            bytes: media
                .declared
                .byte_size
                .filter(|n| (1..=MAX_LINKED_COPY).contains(n))
                .ok_or(Error::InboundLedger)?,
            message,
            directory,
        })
    }
}
