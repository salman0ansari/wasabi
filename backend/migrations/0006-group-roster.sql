-- Group identity is an existing conversation key inserted by group creation.
-- Migration never interprets any existing conversation as a group.
CREATE TABLE fixture_groups (
    conversation_id INTEGER PRIMARY KEY REFERENCES conversations(id),
    revision INTEGER NOT NULL CHECK (revision > 0)
) STRICT;

CREATE TABLE fixture_group_members (
    conversation_id INTEGER NOT NULL REFERENCES fixture_groups(conversation_id),
    actor INTEGER NOT NULL CHECK (actor BETWEEN 1 AND 4294967295),
    role INTEGER NOT NULL CHECK (role BETWEEN 0 AND 2),
    PRIMARY KEY (conversation_id, actor)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER fixture_group_require_owner_on_remove BEFORE DELETE ON fixture_group_members
WHEN OLD.role=2 AND NOT EXISTS (
    SELECT 1 FROM fixture_group_members
    WHERE conversation_id=OLD.conversation_id AND actor<>OLD.actor AND role=2
)
BEGIN SELECT RAISE(ABORT, 'fixture group requires an owner'); END;

CREATE TRIGGER fixture_group_require_owner_on_role_change BEFORE UPDATE OF role ON fixture_group_members
WHEN OLD.role=2 AND NEW.role<>2 AND NOT EXISTS (
    SELECT 1 FROM fixture_group_members
    WHERE conversation_id=OLD.conversation_id AND actor<>OLD.actor AND role=2
)
BEGIN SELECT RAISE(ABORT, 'fixture group requires an owner'); END;
