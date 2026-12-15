-- Only actual saved fixture groups get metadata. Existing titles stay in
-- conversations; no change to roster revisions or independent poll state.
CREATE TABLE fixture_group_info (
    conversation_id INTEGER PRIMARY KEY REFERENCES fixture_groups(conversation_id) ON DELETE CASCADE,
    incarnation BLOB NOT NULL UNIQUE CHECK (
        length(incarnation)=16 AND incarnation<>X'00000000000000000000000000000000'
    ),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision>=0),
    description TEXT CHECK (
        description IS NULL OR (
            revision>0 AND length(CAST(description AS BLOB)) BETWEEN 1 AND 512
            AND instr(description,char(0))=0
        )
    )
) STRICT;

INSERT INTO fixture_group_info(conversation_id,incarnation)
    SELECT conversation_id,randomblob(16) FROM fixture_groups;

CREATE TRIGGER fixture_group_info_after_insert AFTER INSERT ON fixture_groups BEGIN
    INSERT INTO fixture_group_info(conversation_id,incarnation)
        VALUES(NEW.conversation_id,randomblob(16));
END;

-- Protect an enrolled group's origin from REPLACE and standalone deletion.
-- A real owner-row deletion may cascade; a new group then gets a new nonce.
CREATE TRIGGER fixture_group_info_no_replace BEFORE INSERT ON fixture_group_info
WHEN EXISTS (
    SELECT 1 FROM fixture_group_info
    WHERE conversation_id=NEW.conversation_id OR incarnation=NEW.incarnation
)
BEGIN SELECT RAISE(ABORT, 'fixture group info origin already exists'); END;

CREATE TRIGGER fixture_group_info_no_detach BEFORE DELETE ON fixture_group_info
WHEN EXISTS (SELECT 1 FROM fixture_groups WHERE conversation_id=OLD.conversation_id)
BEGIN SELECT RAISE(ABORT, 'fixture group info still belongs to an existing group'); END;

CREATE TRIGGER fixture_group_info_revision_guard BEFORE UPDATE ON fixture_group_info
WHEN NEW.conversation_id<>OLD.conversation_id OR NEW.incarnation<>OLD.incarnation
    OR NEW.revision<>OLD.revision+1
BEGIN SELECT RAISE(ABORT, 'fixture group info origin or revision'); END;
