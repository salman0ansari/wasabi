CREATE TABLE profile (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    token_scope BLOB NOT NULL CHECK (length(token_scope) = 16)
) STRICT;
INSERT INTO profile VALUES (1, randomblob(16));

CREATE TABLE conversations (
    id INTEGER PRIMARY KEY CHECK (id > 0),
    label TEXT NOT NULL CHECK (length(label) BETWEEN 1 AND 160)
) STRICT;

CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation_id INTEGER NOT NULL REFERENCES conversations(id),
    request_key TEXT NOT NULL UNIQUE,
    body TEXT NOT NULL CHECK (length(body) BETWEEN 1 AND 16384),
    reply_message_id INTEGER,
    created_ms INTEGER NOT NULL CHECK (created_ms >= 0),
    UNIQUE (conversation_id, id),
    FOREIGN KEY (conversation_id, reply_message_id) REFERENCES messages(conversation_id, id)
) STRICT;

CREATE TABLE outbox (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id),
    phase INTEGER NOT NULL CHECK (phase BETWEEN 0 AND 5),
    attempt INTEGER NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    ready_ms INTEGER NOT NULL CHECK (ready_ms >= 0),
    leased_ms INTEGER,
    deadline_ms INTEGER,
    CHECK ((phase = 1 AND leased_ms >= 0 AND deadline_ms > leased_ms
                AND leased_ms IS NOT NULL AND deadline_ms IS NOT NULL)
        OR (phase <> 1 AND leased_ms IS NULL AND deadline_ms IS NULL))
) STRICT;

CREATE INDEX outbox_ready ON outbox (phase, ready_ms, message_id);
