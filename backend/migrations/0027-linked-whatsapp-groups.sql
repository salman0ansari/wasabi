-- Existing direct capsules keep their kind. Linked groups are never fixture
-- groups, do not imply a local roster, and are not claimed from the outbox.
ALTER TABLE whatsapp_text_routes ADD COLUMN kind INTEGER NOT NULL DEFAULT 0 CHECK(kind IN (0,1));
CREATE TABLE whatsapp_group_authors (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    actor BLOB NOT NULL CHECK(length(actor)=32),
    display_name TEXT CHECK(display_name IS NULL OR length(display_name) BETWEEN 1 AND 120),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT;
CREATE TABLE whatsapp_group_observations (
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32),
    peer BLOB NOT NULL CHECK(length(peer)=32),
    subject TEXT CHECK(subject IS NULL OR length(subject) BETWEEN 1 AND 120),
    subject_ms INTEGER CHECK(subject_ms>0),
    posting INTEGER CHECK(posting IN (0,1)),
    posting_ms INTEGER CHECK(posting_ms>0),
    expiration INTEGER CHECK(expiration BETWEEN 0 AND 31536000),
    expiration_ms INTEGER CHECK(expiration_ms>0),
    PRIMARY KEY(account_scope,peer),
    CHECK((subject IS NULL)=(subject_ms IS NULL)),
    CHECK((posting IS NULL)=(posting_ms IS NULL)),
    CHECK((expiration IS NULL)=(expiration_ms IS NULL))
) STRICT, WITHOUT ROWID;
