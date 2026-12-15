-- Profile-local metadata only. A retained false row preserves CAS history;
-- it never prevents legitimate removal of the underlying message.
CREATE TABLE message_star_state (
    message_id INTEGER PRIMARY KEY CHECK (message_id > 0),
    conversation_id INTEGER NOT NULL CHECK (conversation_id > 0),
    revision INTEGER NOT NULL CHECK (revision > 0),
    starred INTEGER NOT NULL CHECK (starred IN (0, 1)),
    FOREIGN KEY (conversation_id, message_id)
        REFERENCES messages(conversation_id, id) ON DELETE CASCADE
) STRICT;

-- Index only true rows, including exact return metadata. No scan over the
-- larger message log, tombstones, or unrelated conversations for a chat page.
CREATE INDEX message_star_active_global
    ON message_star_state(message_id DESC, conversation_id, revision)
    WHERE starred = 1;
CREATE INDEX message_star_active_conversation
    ON message_star_state(conversation_id, message_id DESC, revision)
    WHERE starred = 1;
