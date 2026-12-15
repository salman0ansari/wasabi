-- Backfill not required: a missing overlay is the immutable original body
-- and semantic revision zero. Do not change the original enqueue payload.
CREATE TABLE message_text_edits (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    body TEXT NOT NULL CHECK (
        length(CAST(body AS BLOB)) BETWEEN 1 AND 16384
        AND instr(body,char(0)) = 0
    ),
    edited_ms INTEGER NOT NULL CHECK (edited_ms >= 0),
    FOREIGN KEY (conversation_id,message_id)
        REFERENCES messages(conversation_id,id) ON DELETE CASCADE
) STRICT;
