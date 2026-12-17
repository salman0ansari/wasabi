-- Exclusive, per-account SQLCipher database for the greenfield application.
CREATE TABLE profile (
    slot INTEGER PRIMARY KEY CHECK (slot = 1),
    account BLOB NOT NULL CHECK (length(account) = 16 AND account <> zeroblob(16)),
    generation INTEGER NOT NULL CHECK (generation > 0)
) STRICT;

CREATE TABLE drafts (
    generation INTEGER NOT NULL CHECK (generation > 0),
    chat BLOB NOT NULL CHECK (length(chat) = 16 AND chat <> zeroblob(16)),
    revision INTEGER NOT NULL CHECK (revision > 0),
    body TEXT CHECK (body IS NULL OR length(CAST(body AS BLOB)) BETWEEN 1 AND 65536),
    PRIMARY KEY (generation, chat)
) STRICT, WITHOUT ROWID;

CREATE TABLE bubbles (
    seq INTEGER PRIMARY KEY,
    generation INTEGER NOT NULL CHECK (generation > 0),
    chat BLOB NOT NULL CHECK (length(chat) = 16 AND chat <> zeroblob(16)),
    operation BLOB NOT NULL UNIQUE CHECK (length(operation) = 16 AND operation <> zeroblob(16)),
    body TEXT NOT NULL CHECK (length(CAST(body AS BLOB)) BETWEEN 1 AND 65536),
    draft_revision INTEGER CHECK (draft_revision > 0),
    UNIQUE (generation, chat, operation, seq),
    UNIQUE (generation, chat, seq)
) STRICT;

CREATE TABLE outbox (
    operation BLOB PRIMARY KEY NOT NULL,
    generation INTEGER NOT NULL,
    chat BLOB NOT NULL,
    bubble_seq INTEGER NOT NULL,
    state INTEGER NOT NULL CHECK (state BETWEEN 0 AND 6),
    content BLOB UNIQUE CHECK (content IS NULL OR (length(content) = 16 AND content <> zeroblob(16))),
    refusal INTEGER CHECK (refusal BETWEEN 1 AND 3),
    CHECK ((state IN (0, 6)) = (content IS NULL)),
    CHECK ((state = 4) = (refusal IS NOT NULL)),
    FOREIGN KEY (generation, chat, operation, bubble_seq)
        REFERENCES bubbles(generation, chat, operation, seq)
) STRICT, WITHOUT ROWID;

-- A database backstop in addition to the transaction's exact eligibility check.
CREATE UNIQUE INDEX one_inflight_per_chat
ON outbox(generation, chat) WHERE state IN (1, 2);

CREATE INDEX next_queued_in_order ON outbox(generation, chat, bubble_seq) WHERE state = 0;

CREATE INDEX startup_interrupted_claims ON outbox(state) WHERE state IN (1, 2);

CREATE TABLE chat_summary (
    generation INTEGER NOT NULL,
    chat BLOB NOT NULL,
    last_bubble INTEGER NOT NULL,
    PRIMARY KEY (generation, chat),
    FOREIGN KEY (generation, chat, last_bubble) REFERENCES bubbles(generation, chat, seq)
) STRICT, WITHOUT ROWID;
