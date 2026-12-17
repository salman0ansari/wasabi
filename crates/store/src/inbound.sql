-- Normalized, positively proven ordinary direct input only. A binding is
-- supplied from the existing verified route, not discovered from an event.
CREATE TABLE incoming_direct_routes (
    generation INTEGER NOT NULL CHECK (generation > 0),
    chat BLOB NOT NULL CHECK (length(chat) = 16 AND chat <> zeroblob(16)),
    peer BLOB NOT NULL CHECK (length(peer) = 16 AND peer <> zeroblob(16)),
    local BLOB NOT NULL CHECK (length(local) = 16 AND local <> zeroblob(16)),
    CHECK (peer <> local),
    PRIMARY KEY (generation, chat),
    UNIQUE (generation, chat, peer, local)
) STRICT, WITHOUT ROWID;

CREATE TABLE incoming_direct (
    seq INTEGER PRIMARY KEY,
    generation INTEGER NOT NULL,
    chat BLOB NOT NULL,
    sender BLOB NOT NULL,
    recipient BLOB NOT NULL,
    remote_key BLOB NOT NULL CHECK (length(remote_key) = 16 AND remote_key <> zeroblob(16)),
    created_ms INTEGER NOT NULL CHECK (created_ms > 0),
    body TEXT NOT NULL CHECK (length(CAST(body AS BLOB)) BETWEEN 1 AND 65536),
    UNIQUE (generation, chat, sender, recipient, remote_key),
    UNIQUE (generation, chat, sender, recipient, seq, created_ms),
    FOREIGN KEY (generation, chat, sender, recipient)
        REFERENCES incoming_direct_routes(generation, chat, peer, local)
) STRICT;

CREATE INDEX incoming_window ON incoming_direct(
    generation, chat, sender, recipient, created_ms DESC, seq DESC
);
CREATE INDEX incoming_ceiling ON incoming_direct(generation, chat, sender, recipient, seq DESC);

-- Projection stores only the exact local reference, not a second body copy
-- or an invented unread or read observation.
CREATE TABLE incoming_recent (
    generation INTEGER NOT NULL,
    chat BLOB NOT NULL,
    sender BLOB NOT NULL,
    recipient BLOB NOT NULL,
    latest INTEGER NOT NULL,
    created_ms INTEGER NOT NULL,
    PRIMARY KEY (generation, chat),
    FOREIGN KEY (generation, chat, sender, recipient, latest, created_ms)
        REFERENCES incoming_direct(generation, chat, sender, recipient, seq, created_ms)
) STRICT, WITHOUT ROWID;
