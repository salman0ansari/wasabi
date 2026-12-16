-- Explicit one-shot local custody, never the lease/outbox or a retry source.
-- State 0 is conservative: no committed proof of local submission exists.
CREATE TABLE whatsapp_text_attempts (
    attempt BLOB PRIMARY KEY CHECK(length(attempt)=16),
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    message_id INTEGER NOT NULL UNIQUE,
    state INTEGER NOT NULL CHECK(state IN (0, 1, 2)),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT, WITHOUT ROWID;
