-- Private message metadata only. No backfill, transport, sender or count payload.
-- A NULL glyph after removal retains revision to reject an old unset token.
CREATE TABLE message_local_reactions (
    message_id INTEGER PRIMARY KEY CHECK (message_id > 0),
    conversation_id INTEGER NOT NULL CHECK (conversation_id > 0),
    revision INTEGER NOT NULL CHECK (revision > 0),
    glyph INTEGER CHECK (glyph IS NULL OR glyph BETWEEN 1 AND 5),
    FOREIGN KEY (conversation_id, message_id)
        REFERENCES messages(conversation_id, id) ON DELETE CASCADE
) STRICT;
