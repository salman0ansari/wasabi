//! Local-only captioned PNG messages. Binding a previously staged object,
//! search indexing, the timeline row and its outbox row commit together.
//! A queued image is intentionally ineligible for fixture text delivery.
//! No worker uploads anything here. Keep bytes off the UI thread and keep
//! retained cache objects until a later coordinated lifetime policy exists.

use std::io::Read;

use rusqlite::{OptionalExtension, Row, Transaction, params};

use super::{ConversationId, Error, MessageId, Result, SendText, Store};
use crate::attachments::{self, AttachmentCache, AttachmentId, Kind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageReference {
    pub id: AttachmentId,
    pub kind: Kind,
    pub byte_size: u64,
}

#[derive(Clone, Copy)]
pub struct SendImage<'a> {
    pub conversation: ConversationId,
    pub request_key: &'a str,
    pub caption: &'a str,
    pub reply_to: Option<MessageId>,
    pub now_ms: i64,
    pub image: AttachmentId,
}

impl<'a> SendImage<'a> {
    fn as_text(self) -> SendText<'a> {
        SendText {
            conversation: self.conversation,
            request_key: self.request_key,
            text: self.caption,
            reply_to: self.reply_to,
            now_ms: self.now_ms,
        }
    }
}

impl Store {
    fn image_cache(&self, create: bool) -> Result<AttachmentCache> {
        let profile = self
            .attachment_profile
            .as_ref()
            .ok_or(Error::ImageCacheUnavailable)?;
        Ok(profile.open_cache(create)?)
    }

    /// Stage only in the opened store's private profile. This does not
    /// create a queued message or change the timeline.
    pub fn stage_image(&self, reader: impl Read, limit: u64) -> Result<ImageReference> {
        if !(1..=attachments::MAX_ATTACHMENT_BYTES).contains(&limit) {
            return Err(attachments::Error::InvalidLimit.into());
        }
        let image = self.image_cache(true)?.stage(reader, Kind::Png, limit)?;
        Ok(ImageReference {
            id: image.id,
            kind: image.kind,
            byte_size: image.size,
        })
    }

    /// Queue a PNG attachment and nonempty caption without sending it.
    /// Exact retries return the original message ID, even if the staged file
    /// has since become unavailable; a later read still re-checks integrity.
    pub fn enqueue_image(&mut self, command: SendImage<'_>) -> Result<MessageId> {
        let text = command.as_text();
        text.validate()?;
        if let Some(id) =
            super::existing_request(&self.conn, text, Some(&command.image.to_string()))?
        {
            return Ok(id);
        }

        // Hash and type-check bytes outside the SQLite writer lock. The
        // cache never overwrites or collects objects. The transaction checks
        // request identity again to arbitrate concurrent text/image callers.
        let size = self
            .image_cache(false)?
            .read(command.image, Kind::Png)?
            .len() as u64;
        self.enqueue_outgoing(
            text,
            Some(ImageReference {
                id: command.image,
                kind: Kind::Png,
                byte_size: size,
            }),
        )
    }

    /// Load metadata without touching disk content. Cross-conversation and
    /// unknown IDs have the same response as ordinary text: no image.
    pub fn image_reference(
        &self,
        conversation: ConversationId,
        message: MessageId,
    ) -> Result<Option<ImageReference>> {
        if conversation <= 0 || message <= 0 {
            return Err(Error::Invalid("image message scope"));
        }
        self.conn
            .query_row(
                "SELECT a.digest, a.kind, a.byte_size
                 FROM messages m JOIN message_images a ON m.id=a.message_id
                 WHERE m.conversation_id=?1 AND m.id=?2",
                params![conversation, message],
                |row| decode_image(row, 0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(Error::from)
    }

    /// Read only a bound, verified object from this store and conversation.
    /// A missing or corrupted file does not delete the durable reference.
    pub fn read_image(
        &self,
        conversation: ConversationId,
        message: MessageId,
    ) -> Result<Option<Vec<u8>>> {
        let Some(image) = self.image_reference(conversation, message)? else {
            return Ok(None);
        };
        let bytes = self.image_cache(false)?.read(image.id, image.kind)?;
        if bytes.len() as u64 != image.byte_size {
            return Err(attachments::Error::Corrupt.into());
        }
        Ok(Some(bytes))
    }
}

pub(crate) fn bind_image(
    tx: &Transaction<'_>,
    message: MessageId,
    image: ImageReference,
) -> Result<()> {
    let size = i64::try_from(image.byte_size).map_err(|_| Error::Invalid("image size"))?;
    tx.execute(
        "INSERT INTO message_images(message_id, digest, kind, byte_size) VALUES (?1,?2,?3,?4)",
        params![message, image.id.to_string(), image.kind.mime(), size],
    )?;
    Ok(())
}

pub(crate) fn decode_image(row: &Row<'_>, at: usize) -> rusqlite::Result<Option<ImageReference>> {
    let digest: Option<String> = row.get(at)?;
    let kind: Option<String> = row.get(at + 1)?;
    let byte_size: Option<i64> = row.get(at + 2)?;
    match (digest, kind.as_deref(), byte_size) {
        (None, None, None) => Ok(None),
        (Some(digest), Some("image/png"), Some(byte_size))
            if (1..=attachments::MAX_ATTACHMENT_BYTES as i64).contains(&byte_size) =>
        {
            let id = digest.parse().map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    at,
                    rusqlite::types::Type::Text,
                    Box::new(err),
                )
            })?;
            Ok(Some(ImageReference {
                id,
                kind: Kind::Png,
                byte_size: byte_size as u64,
            }))
        }
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

#[cfg(test)]
#[path = "image_message_tests.rs"]
mod tests;
