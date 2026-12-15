-- These are locally enrolled fixture recipients, not account identities.
CREATE TABLE fixture_receipt_rosters (
    message_id INTEGER PRIMARY KEY REFERENCES outbox(message_id),
    conversation_id INTEGER NOT NULL,
    FOREIGN KEY (conversation_id, message_id) REFERENCES messages(conversation_id, id)
) STRICT;

CREATE TRIGGER fixture_receipts_require_confirmed BEFORE INSERT ON fixture_receipt_rosters
WHEN NOT EXISTS (SELECT 1 FROM outbox WHERE message_id=NEW.message_id AND phase=4)
BEGIN SELECT RAISE(ABORT, 'outgoing message is not accepted'); END;

CREATE TABLE fixture_receipt_members (
    message_id INTEGER NOT NULL REFERENCES fixture_receipt_rosters(message_id),
    recipient INTEGER NOT NULL CHECK (recipient BETWEEN 1 AND 4294967295),
    progress INTEGER NOT NULL DEFAULT 0 CHECK (progress BETWEEN 0 AND 2),
    PRIMARY KEY (message_id, recipient)
) STRICT, WITHOUT ROWID;
