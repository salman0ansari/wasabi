-- Private Workspace pin metadata; does not alter the saved message.
-- Exact explicit local chat only; keep the cleared marker's revision.
-- Intentionally no message FK: deletion leaves a non-revealable pin
-- until the same owner clears or replaces it. Never lose CAS history.
CREATE TABLE workspace_message_pins (
    conversation_id INTEGER PRIMARY KEY REFERENCES local_chat_creations(conversation_id)
        ON DELETE CASCADE,
    message_id INTEGER CHECK (message_id IS NULL OR message_id > 0),
    revision INTEGER NOT NULL CHECK (revision > 0)
) STRICT;
