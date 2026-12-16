-- Old references didn't record forwarding provenance. NULL means unknown,
-- never an authorization to edit a historically saved message.
ALTER TABLE whatsapp_message_references
    ADD COLUMN forwarded INTEGER CHECK(forwarded IN (0,1));

-- The original messages and inbound receipts stay unchanged for idempotent
-- replay. Only this overlay may affect their published body and FTS terms.
CREATE TABLE whatsapp_message_lifecycle (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    target BLOB NOT NULL CHECK(length(target)=32),
    server_ms INTEGER NOT NULL CHECK(server_ms>0),
    authored_ms INTEGER NOT NULL CHECK(authored_ms>0),
    kind INTEGER NOT NULL CHECK(kind IN (1,2)),
    body TEXT,
    CHECK((kind=1 AND body IS NOT NULL AND length(CAST(body AS BLOB)) BETWEEN 1 AND 16384)
        OR (kind=2 AND body IS NULL)),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT;
CREATE INDEX whatsapp_lifecycle_tombstones
    ON whatsapp_message_lifecycle(conversation_id,target) WHERE kind=2;
CREATE TRIGGER whatsapp_lifecycle_terminal
    BEFORE UPDATE ON whatsapp_message_lifecycle WHEN OLD.kind=2
    BEGIN SELECT RAISE(ABORT,'linked message revoked'); END;

-- Scoped idempotence and a bounded orphan revoke lookup. This ledger never
-- retains edited text or targets that could be used as provider handles.
CREATE TABLE whatsapp_lifecycle_events (
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32),
    peer BLOB NOT NULL CHECK(length(peer)=32),
    event BLOB NOT NULL CHECK(length(event)=32),
    target BLOB NOT NULL CHECK(length(target)=32),
    group_chat INTEGER NOT NULL CHECK(group_chat IN (0,1)),
    server_ms INTEGER NOT NULL CHECK(server_ms>0),
    authored_ms INTEGER NOT NULL CHECK(authored_ms>0),
    kind INTEGER NOT NULL CHECK(kind IN (1,2)),
    pending INTEGER NOT NULL CHECK(pending IN (0,1) AND (kind=2 OR pending=0)),
    PRIMARY KEY(account_scope,peer,event)
) STRICT, WITHOUT ROWID;
CREATE INDEX whatsapp_pending_revokes
    ON whatsapp_lifecycle_events(account_scope,peer,target,group_chat,server_ms)
    WHERE pending=1;
