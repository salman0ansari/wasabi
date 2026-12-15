-- The optional marker belongs to the destination, not the source. Never
-- bind the original message/conversation, author, image, or quote by FK.
CREATE TABLE forward_text_enqueues (
    message_id INTEGER PRIMARY KEY CHECK (message_id > 0),
    conversation_id INTEGER NOT NULL CHECK (conversation_id > 0),
    intent BLOB NOT NULL CHECK (length(intent) = 32),
    FOREIGN KEY (conversation_id, message_id)
        REFERENCES messages(conversation_id, id) ON DELETE CASCADE
) STRICT;
