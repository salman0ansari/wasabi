//! Historical migration fixtures deliberately bypass Store::open before
//! upgrading. Their queries must not require the nonexistent v16 table.
use rusqlite::{TransactionBehavior, params};

use crate::{
    ConversationId, Message, MessageId, SearchPage, SearchText, SendText, Store,
    decode_message_with_image, insert_text_outbox,
};

pub(crate) fn seed_outgoing(store: &mut Store, cmd: SendText<'_>) -> MessageId {
    cmd.validate().unwrap();
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let id = insert_text_outbox(&tx, cmd).unwrap();
    tx.commit().unwrap();
    id
}

fn read_page(
    store: &Store,
    chat: ConversationId,
    term: Option<&str>,
    limit: usize,
) -> Vec<Message> {
    let mut stmt = store
        .conn
        .prepare(
            "SELECT m.id, m.conversation_id, m.body, m.reply_message_id, m.created_ms,
                    CASE WHEN i.message_id IS NOT NULL AND o.message_id IS NULL THEN 6
                         WHEN i.message_id IS NULL THEN o.phase ELSE NULL END,
                    a.digest, a.kind, a.byte_size, 0, 0
             FROM messages m LEFT JOIN outbox o ON m.id=o.message_id
             LEFT JOIN inbound_events i ON m.id=i.message_id
             LEFT JOIN message_images a ON a.message_id=m.id
             WHERE m.conversation_id=?1 AND (?2 IS NULL OR m.id IN (
                 SELECT rowid FROM message_fts WHERE message_fts MATCH ?2
             ))
             ORDER BY m.id DESC LIMIT ?3",
        )
        .unwrap();
    let rows = stmt
        .query_map(params![chat, term, limit as i64], decode_message_with_image)
        .unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

pub(crate) fn page(store: &Store, chat: ConversationId, limit: usize) -> Vec<Message> {
    read_page(store, chat, None, limit)
}

pub(crate) fn search(store: &Store, cmd: SearchText<'_>) -> SearchPage {
    cmd.validate().unwrap();
    assert!(cmd.before.is_none());
    assert!(cmd.query.bytes().all(|b| b.is_ascii_alphabetic()));
    let chat = cmd.conversation.expect("known fixture conversation");
    let term = format!("body : \"{}\"", cmd.query);
    let mut rows = read_page(store, chat, Some(&term), cmd.limit + 1);
    let next_before = if rows.len() > cmd.limit {
        rows.pop();
        rows.last().map(|row| row.id)
    } else {
        None
    };
    SearchPage { rows, next_before }
}
