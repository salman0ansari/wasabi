-- Empty tombstones keep their monotonically advancing revision.
CREATE TABLE conversation_drafts (
    conversation_id INTEGER PRIMARY KEY REFERENCES conversations(id),
    revision INTEGER NOT NULL CHECK (revision > 0),
    body TEXT NOT NULL CHECK (length(CAST(body AS BLOB)) <= 16384 AND instr(body, char(0)) = 0),
    reply_message_id INTEGER,
    FOREIGN KEY (conversation_id, reply_message_id) REFERENCES messages(conversation_id, id)
) STRICT;

-- Distinguish draft-originated requests even after their draft was consumed.
CREATE TABLE draft_enqueues (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL,
    draft_revision INTEGER NOT NULL CHECK (draft_revision > 0),
    UNIQUE (conversation_id, draft_revision),
    FOREIGN KEY (conversation_id, message_id) REFERENCES messages(conversation_id, id)
) STRICT;
