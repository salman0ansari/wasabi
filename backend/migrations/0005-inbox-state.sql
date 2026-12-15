CREATE TABLE conversation_preferences (
    conversation_id INTEGER PRIMARY KEY REFERENCES conversations(id),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    pinned INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0,1)),
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1)),
    muted INTEGER NOT NULL DEFAULT 0 CHECK (muted IN (0,1)),
    mark_unread INTEGER NOT NULL DEFAULT 0 CHECK (mark_unread IN (0,1)),
    read_through INTEGER NOT NULL DEFAULT 0 CHECK (read_through >= 0)
) STRICT;
