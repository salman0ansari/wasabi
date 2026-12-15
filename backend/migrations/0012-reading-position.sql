-- Per-conversation checkpoint; anchor metadata must never prevent message deletion.
CREATE TABLE conversation_reading_positions (
    conversation_id INTEGER PRIMARY KEY REFERENCES conversations(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK (revision > 0),
    anchor_message_id INTEGER,
    offset_points INTEGER,
    CHECK (
        (anchor_message_id IS NULL AND offset_points IS NULL)
        OR (
            anchor_message_id IS NOT NULL AND anchor_message_id > 0
            AND offset_points IS NOT NULL AND offset_points BETWEEN -4096 AND 256
        )
    )
) STRICT;
