-- Backfill only explicitly created local
-- conversations. The predecessor never supported renaming these labels.
CREATE TABLE local_chat_names (
    conversation_id INTEGER PRIMARY KEY REFERENCES local_chat_creations(conversation_id),
    creation_label TEXT NOT NULL CHECK (
        length(CAST(creation_label AS BLOB)) BETWEEN 1 AND 160 AND instr(creation_label,char(0))=0
    ),
    name_revision INTEGER NOT NULL DEFAULT 0 CHECK (name_revision >= 0)
) STRICT;

-- Typed preflight must validate exact canonical labels, ordinary local
-- identity and joins before this statement in the same migration transaction.
INSERT INTO local_chat_names(conversation_id,creation_label)
    SELECT l.conversation_id,c.label
    FROM local_chat_creations l LEFT JOIN conversations c ON c.id=l.conversation_id;

CREATE TRIGGER local_chat_name_origin_no_replace
BEFORE INSERT ON local_chat_names
WHEN EXISTS (SELECT 1 FROM local_chat_names n WHERE n.conversation_id=NEW.conversation_id)
BEGIN SELECT RAISE(ABORT,'local chat creation name already exists'); END;

CREATE TRIGGER local_chat_name_origin_no_delete
BEFORE DELETE ON local_chat_names
BEGIN SELECT RAISE(ABORT,'local chat creation name is retained'); END;

CREATE TRIGGER local_chat_name_revision_guard
BEFORE UPDATE ON local_chat_names
WHEN NEW.conversation_id != OLD.conversation_id OR NEW.creation_label != OLD.creation_label
  OR NEW.name_revision != OLD.name_revision + 1
BEGIN SELECT RAISE(ABORT,'local chat creation name and revision are protected'); END;
