//! One local conversation identity allocator across direct chat and group creation.
use rusqlite::Transaction;

use crate::ConversationId;

// Small fixed IDs are reserved for deliberately imported / bootstrap fixtures.
pub(crate) const FIRST_ALLOCATED_CONVERSATION: ConversationId = 1024;

/// Call only inside a serialized write transaction, with insertion in that
/// same transaction. Never fill an old gap or fall back to a random rowid.
pub(crate) fn next_allocated_conversation(
    tx: &Transaction<'_>,
) -> rusqlite::Result<Option<ConversationId>> {
    let high: ConversationId =
        tx.query_row("SELECT COALESCE(MAX(id),0) FROM conversations", [], |row| {
            row.get(0)
        })?;
    Ok(high.max(FIRST_ALLOCATED_CONVERSATION - 1).checked_add(1))
}
