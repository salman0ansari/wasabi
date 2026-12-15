-- Snapshot backfill and schema marker are committed together. No triggers:
-- all appends are indexed explicitly inside the Store write transaction.
CREATE VIRTUAL TABLE message_fts USING fts5(
    body,
    chat_scope,
    content = '',
    tokenize = 'unicode61 remove_diacritics 2'
);

INSERT INTO message_fts (rowid, body, chat_scope)
    SELECT id, body, 'c' || conversation_id FROM messages;
