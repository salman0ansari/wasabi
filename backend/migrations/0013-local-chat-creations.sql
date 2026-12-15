-- Explicitly created local chats are distinct from bootstrap fixtures and
-- separately tracked conversations. Request identities are profile-local.
CREATE TABLE local_chat_creations (
    request_key BLOB PRIMARY KEY CHECK (
        length(request_key) = 16 AND
        request_key <> X'00000000000000000000000000000000'
    ),
    conversation_id INTEGER NOT NULL UNIQUE REFERENCES conversations(id)
) STRICT, WITHOUT ROWID;
