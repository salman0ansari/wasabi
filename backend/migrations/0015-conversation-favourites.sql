-- This is conversation membership in a private local profile, not a message
-- star or pin. Default false covers pre-existing rows without inferring it.
ALTER TABLE conversation_preferences ADD COLUMN favourite INTEGER NOT NULL DEFAULT 0
    CHECK (favourite IN (0, 1));
