use crate::{
    ConversationId, Delivery, Error, Message, MessageId, Result, Store,
    attachments::AttachmentProfile,
    local_documents::{PdfCopyOutcome, PdfCopyRoot, PdfCopyUnavailable, publish_linked_copy},
};

pub mod shelf;
mod sticker;
mod video;

use super::{Scope, lower_hex};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

pub(crate) const NO_CAPTION_MARKER: &str = "[WhatsApp attachment]";
pub(crate) const MAX_DECLARED_SIZE: u64 = 2_147_483_648;
const MAX_AUDIO_SECONDS: u32 = 86_400;
const MAX_VIDEO_SECONDS: u32 = 7_200;
pub(crate) const MAX_STATIC_STICKER_BYTES: u64 = 512 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum MediaKind {
    ImageJpeg = 1,
    ImagePng = 2,
    Pdf = 3,
    AudioOpus = 4,
    VoiceOpus = 5,
    StickerWebp = 6,
    VideoMp4 = 7,
}

impl MediaKind {
    pub(crate) fn is_opus(self) -> bool {
        matches!(self, Self::AudioOpus | Self::VoiceOpus)
    }

    pub(crate) fn supported_copy(self, bytes: u64) -> bool {
        let limit = if self == Self::StickerWebp {
            MAX_STATIC_STICKER_BYTES
        } else {
            MAX_LINKED_COPY
        };
        (1..=limit).contains(&bytes)
    }

    fn valid_duration(self, seconds: u32) -> bool {
        let limit = match self {
            Self::AudioOpus | Self::VoiceOpus => MAX_AUDIO_SECONDS,
            Self::VideoMp4 => MAX_VIDEO_SECONDS,
            _ => return false,
        };
        (1..=limit).contains(&seconds)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ImageJpeg => "JPEG image attachment",
            Self::ImagePng => "PNG image attachment",
            Self::Pdf => "PDF attachment",
            Self::AudioOpus => "Opus audio attachment",
            Self::VoiceOpus => "WhatsApp voice note",
            Self::StickerWebp => "WhatsApp sticker (WebP)",
            Self::VideoMp4 => "Video attachment (MP4)",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DeclaredMedia {
    pub kind: MediaKind,
    pub byte_size: Option<u64>,
    pub duration_seconds: Option<u32>,
}

impl DeclaredMedia {
    pub(crate) fn valid(self, has_caption: bool) -> bool {
        self.byte_size
            .is_none_or(|n| (1..=MAX_DECLARED_SIZE).contains(&n))
            && self
                .duration_seconds
                .is_none_or(|n| self.kind.valid_duration(n))
            && (!(self.kind.is_opus() || self.kind == MediaKind::StickerWebp) || !has_caption)
            && (self.kind != MediaKind::StickerWebp
                || self.byte_size.is_none_or(|n| self.kind.supported_copy(n)))
    }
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
        4 => MediaKind::AudioOpus,
        5 => MediaKind::VoiceOpus,
        6 => MediaKind::StickerWebp,
        7 => MediaKind::VideoMp4,
        n => return Err(rusqlite::Error::IntegralValueOutOfRange(0, n)),
    };
    let byte_size: Option<u64> = row.get(1)?;
    let duration_seconds: Option<u32> = row.get(3)?;
    let has_caption = match row.get(2)? {
        0_i64 => false,
        1 => true,
        n => return Err(rusqlite::Error::IntegralValueOutOfRange(2, n)),
    };
    let declared = DeclaredMedia {
        kind,
        byte_size,
        duration_seconds,
    };
    if !declared.valid(has_caption) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(ReceivedMedia {
        declared,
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
                "INSERT INTO whatsapp_received_attachments
                  (message_id,conversation_id,content_kind,declared_size,has_caption,duration_seconds)
                 VALUES(?1,?2,?3,?4,?5,?6)",
                params![message,chat,media.declared.kind as i64,media.declared.byte_size,media.has_caption,
                    media.declared.duration_seconds],
            )?;
        }
        return Ok(());
    }
    let prior = tx
        .query_row(
            "SELECT content_kind,declared_size,has_caption,duration_seconds FROM whatsapp_received_attachments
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
        "SELECT content_kind,declared_size,has_caption,duration_seconds FROM whatsapp_received_attachments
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
    group_voice_author: Option<Scope>,
    direct_photo_target: Option<Scope>,
}

impl LinkedMediaReference {
    /// Only matches an observed account-private removal; not a CDN credential.
    pub fn direct_photo_target(self) -> Option<Scope> {
        self.direct_photo_target
    }

    /// Opaque same-row author witness for group voice review only.
    pub fn group_voice_author(self) -> Option<Scope> {
        self.group_voice_author
    }

    /// For the private companion's integrity-checked result only. The exact
    /// saved PNG reference must be re-authorized in the UI before display.
    /// No paths, cache, export, filenames or encoded bytes are returned.
    pub fn view_verified_png(self, bytes: Vec<u8>) -> Option<crate::image_preview::ImagePreview> {
        if self.kind != MediaKind::ImagePng
            || !self.kind.supported_copy(self.bytes)
            || bytes.len() as u64 != self.bytes
        {
            return None;
        }
        crate::image_preview::preview_linked_png(bytes).ok()
    }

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
            MediaKind::AudioOpus | MediaKind::VoiceOpus => opus_header(bytes),
            MediaKind::StickerWebp => sticker::static_webp(bytes),
            MediaKind::VideoMp4 => video::ordinary_mp4(bytes),
        };
        if !signature
            || !self.kind.supported_copy(self.bytes)
            || !root.binds(self.directory)
            || bytes.len() as u64 != self.bytes
        {
            return Err(PdfCopyUnavailable);
        }
        publish_linked_copy(root, self.message, self.kind, bytes, still_requested)
    }
}

// Container and Opus identification only. No duration is derived here,
// and no decoder, player, or external application runs.
fn opus_header(bytes: &[u8]) -> bool {
    let Some(page) = bytes.get(..27) else {
        return false;
    };
    if &page[..4] != b"OggS" || page[4] != 0 || page[5] & 0b11 != 0b10 || page[26] == 0 {
        return false;
    }
    let header = 27 + usize::from(page[26]);
    let Some(lacing) = bytes.get(27..header) else {
        return false;
    };
    let first_page_bytes: usize = lacing.iter().map(|n| usize::from(*n)).sum();
    if lacing[0] < 19 || bytes.get(header..header + first_page_bytes).is_none() {
        return false;
    }
    bytes.get(header..header + 8) == Some(b"OpusHead".as_slice())
}

pub(super) fn opaque_event(text: &str) -> Option<Scope> {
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

/// Keyed identity of one already-saved, ordinary received direct photo.
/// This associates app-state removal only; it is not a download grant.
pub(super) fn direct_photo_target(
    conn: &Connection,
    account: &Scope,
    peer: &Scope,
    chat: ConversationId,
    message: MessageId,
) -> Result<Option<Scope>> {
    let stream = format!("/whatsapp-in/v1/{}", lower_hex(peer));
    Ok(conn.query_row(
        "SELECT x.own_key
         FROM messages m
         JOIN whatsapp_text_routes r ON r.conversation_id=m.conversation_id
         JOIN inbound_events i ON i.message_id=m.id
         JOIN whatsapp_message_references x ON x.message_id=m.id AND x.conversation_id=m.conversation_id
         JOIN whatsapp_received_attachments a ON a.message_id=m.id AND a.conversation_id=m.conversation_id
         WHERE m.conversation_id=?1 AND m.id=?2
           AND r.account_scope=?3 AND r.peer=?4 AND r.kind=0 AND r.peer<>r.account_scope
           AND i.stream_key=?5 AND length(i.event_key)=64
           AND i.event_key NOT GLOB '*[^0-9a-f]*' AND i.event_key GLOB '*[1-9a-f]*'
           AND m.request_key='/inbound/' || i.stream_key || '/' || i.sequence || '/attachment'
           AND m.created_ms>0 AND m.reply_message_id IS NULL
           AND x.own_key<>zeroblob(32) AND x.forwarded=0
           AND x.quote_kind IS NULL AND x.quote_key IS NULL AND x.reply_capsule IS NULL
           AND a.content_kind IN (1,2) AND a.duration_seconds IS NULL
           AND ((a.has_caption=0 AND m.body=?6)
                OR (a.has_caption=1 AND length(CAST(m.body AS BLOB)) BETWEEN 1 AND 16384))
           AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_polls p WHERE p.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM whatsapp_received_locations g WHERE g.message_id=m.id)",
        params![chat, message, account, peer, stream, NO_CAPTION_MARKER],
        |row| row.get(0),
    ).optional()?)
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
        let tx = self.conn.unchecked_transaction()?;
        let (media, peer, group, stream, event, group_voice_author) = tx.query_row(
            "SELECT a.content_kind,a.declared_size,a.has_caption,a.duration_seconds,r.peer,r.kind,e.stream_key,e.event_key,
                    CASE WHEN r.kind=1 AND a.content_kind=5 THEN
                      (SELECT ga.actor FROM whatsapp_group_authors ga
                       WHERE ga.message_id=m.id AND ga.conversation_id=m.conversation_id)
                    ELSE NULL END
             FROM whatsapp_received_attachments a
             JOIN whatsapp_text_routes r ON r.conversation_id=a.conversation_id
             JOIN messages m ON m.id=a.message_id AND m.conversation_id=a.conversation_id
             JOIN inbound_events e ON e.message_id=m.id
             LEFT JOIN conversation_preferences p ON p.conversation_id=m.conversation_id
             WHERE a.message_id=?1 AND a.conversation_id=?2 AND r.account_scope=?3
               AND COALESCE(p.archived,0)=0 AND a.declared_size BETWEEN 1 AND ?4
               AND (a.content_kind NOT IN (6,7) OR m.request_key='/inbound/' || e.stream_key || '/' || e.sequence || '/attachment')
               AND NOT EXISTS(SELECT 1 FROM whatsapp_message_lifecycle l
                    WHERE l.message_id=m.id AND l.conversation_id=m.conversation_id AND l.kind=2)
               AND NOT EXISTS(SELECT 1 FROM whatsapp_removed_for_me h
                    WHERE h.message_id=m.id AND h.conversation_id=m.conversation_id)
               AND NOT EXISTS(SELECT 1 FROM outbox o WHERE o.message_id=m.id)",
            params![message, chat, account, MAX_LINKED_COPY],
            |r| Ok((decode(r)?, r.get::<_, Scope>(4)?, r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?, r.get::<_, String>(7)?, r.get::<_, Option<Scope>>(8)?)),
        ).optional()?.ok_or(Error::MissingReference)?;
        let prefix = match group {
            0 => "/whatsapp-in/v1",
            1 => "/whatsapp-group-in/v1",
            _ => return Err(Error::InboundLedger),
        };
        if peer == [0; 32] || stream != format!("{prefix}/{}", lower_hex(&peer)) {
            return Err(Error::InboundLedger);
        }
        let direct_photo_target = if group == 0
            && matches!(
                media.declared.kind,
                MediaKind::ImageJpeg | MediaKind::ImagePng
            ) {
            direct_photo_target(&tx, &account, &peer, chat, message)?
        } else {
            None
        };
        tx.commit()?;
        Ok(LinkedMediaReference {
            peer,
            event: opaque_event(&event).ok_or(Error::InboundLedger)?,
            kind: media.declared.kind,
            bytes: media
                .declared
                .byte_size
                .filter(|n| media.declared.kind.supported_copy(*n))
                .ok_or(Error::InboundLedger)?,
            message,
            directory,
            group_voice_author: group_voice_author.filter(|author| *author != [0; 32]),
            direct_photo_target,
        })
    }
}
