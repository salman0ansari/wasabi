//! Bounded metadata browsing for a single local conversation. Reading this
//! view never opens the attachment cache or promises that an object still
//! exists; request a scoped verified thumbnail separately.

use rusqlite::{Statement, params};

use crate::{ConversationId, Error, MessageId, Result, Store, image_message};

pub const MAX_IMAGE_PAGE: usize = 32;
const SCAN_WINDOW: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageCursor {
    chat: ConversationId,
    message: MessageId,
}

impl ImageCursor {
    /// Qualify an exclusive numeric bound with a conversation. This does
    /// not check that the anchor ID exists in SQLite.
    pub fn new(chat: ConversationId, message: MessageId) -> Result<Self> {
        if chat <= 0 || message <= 0 {
            return Err(Error::Invalid("image gallery cursor"));
        }
        Ok(Self { chat, message })
    }

    pub fn conversation(self) -> ConversationId {
        self.chat
    }

    pub fn message(self) -> MessageId {
        self.message
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageEntry {
    pub message: MessageId,
    pub image: image_message::ImageReference,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagePage {
    pub rows: Vec<ImageEntry>,
    /// Progress in the underlying chat timeline, not just over image hits.
    /// Some means older messages remain to scan, even if this page had no
    /// images or if the remaining messages later yield no more images.
    pub next_before: Option<ImageCursor>,
}

pub(crate) fn validate(
    chat: ConversationId,
    before: Option<ImageCursor>,
    limit: usize,
) -> Result<()> {
    if chat <= 0
        || before.is_some_and(|cursor| cursor.chat != chat || cursor.message <= 0)
        || !(1..=MAX_IMAGE_PAGE).contains(&limit)
    {
        return Err(Error::Invalid("image gallery scope or limit"));
    }
    Ok(())
}

// Drive from the covering timeline index. Do not filter JOIN misses in SQL:
// LIMIT must cap *timeline* rows scanned, not only the handful with media.
// Each candidate does one primary-key image lookup, with no sort, caption
// materialization or cache access. The CASE guards avoid copying malformed
// oversized metadata out of SQLite; a present malformed row fails decoding.
const QUERY: &str = "SELECT m.id, a.message_id,
    CASE WHEN length(CAST(a.digest AS BLOB))=64 THEN a.digest END,
    CASE WHEN length(CAST(a.kind AS BLOB))=9 THEN a.kind END,
    a.byte_size
    FROM messages AS m INDEXED BY messages_conversation_timeline
    LEFT JOIN message_images AS a ON a.message_id=m.id
    WHERE m.conversation_id=?1 AND m.id<=?2
    ORDER BY m.id DESC LIMIT ?3";

fn scan(
    stmt: &mut Statement<'_>,
    chat: ConversationId,
    before: Option<ImageCursor>,
    limit: usize,
) -> Result<ImagePage> {
    let through = before.map_or(i64::MAX, |cursor| cursor.message - 1);
    let mut rows = stmt.query(params![chat, through, (SCAN_WINDOW + 1) as i64])?;
    let mut output = ImagePage {
        rows: Vec::with_capacity(limit),
        next_before: None,
    };
    let mut scanned = None;
    let mut visited = 0;
    while let Some(row) = rows.next()? {
        if visited == SCAN_WINDOW || output.rows.len() == limit {
            // This row only establishes that older material remains.
            // Resume after the last visited ID, not after this lookahead.
            output.next_before = scanned;
            break;
        }
        let message = row.get(0)?;
        if row.get::<_, Option<MessageId>>(1)?.is_some() {
            let image =
                image_message::decode_image(row, 2)?.ok_or(rusqlite::Error::InvalidQuery)?;
            output.rows.push(ImageEntry { message, image });
        }
        scanned = Some(ImageCursor { chat, message });
        visited += 1;
    }
    Ok(output)
}

impl Store {
    /// Returns only bound image metadata, sorted newest-first by immutable
    /// message ID. Pass back the exclusive continuation verbatim. An empty
    /// page with a cursor is not an end-of-gallery signal.
    pub fn image_page(
        &self,
        chat: ConversationId,
        before: Option<ImageCursor>,
        limit: usize,
    ) -> Result<ImagePage> {
        validate(chat, before, limit)?;
        let mut stmt = self.conn.prepare_cached(QUERY)?;
        scan(&mut stmt, chat, before, limit)
    }
}

#[cfg(test)]
#[path = "image_gallery_tests.rs"]
mod tests;
