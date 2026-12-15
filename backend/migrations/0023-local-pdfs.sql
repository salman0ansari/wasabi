-- Workspace Direct documents are not chat messages. The origin/receipt and
-- its exact byte payload commit together, without any outbox or FTS entry.
CREATE TABLE local_pdf_receipts (
    id INTEGER PRIMARY KEY AUTOINCREMENT CHECK (id>0),
    conversation_id INTEGER NOT NULL REFERENCES local_chat_creations(conversation_id),
    direct_origin BLOB NOT NULL CHECK (length(direct_origin)=16 AND direct_origin<>zeroblob(16)),
    request_key BLOB NOT NULL UNIQUE CHECK (length(request_key)=16 AND request_key<>zeroblob(16)),
    intent BLOB NOT NULL CHECK (length(intent)=32),
    digest BLOB NOT NULL CHECK (length(digest)=32),
    byte_size INTEGER NOT NULL CHECK (byte_size BETWEEN 1 AND 8388608),
    saved_ms INTEGER NOT NULL CHECK (saved_ms>=0),
    UNIQUE(id,byte_size)
) STRICT;

CREATE INDEX local_pdf_receipts_conversation_desc ON local_pdf_receipts(conversation_id,id DESC);

CREATE TABLE local_pdf_bytes (
    document_id INTEGER PRIMARY KEY,
    byte_size INTEGER NOT NULL CHECK (byte_size BETWEEN 1 AND 8388608),
    data BLOB NOT NULL CHECK (length(data)=byte_size),
    FOREIGN KEY (document_id,byte_size) REFERENCES local_pdf_receipts(id,byte_size)
) STRICT;

CREATE TRIGGER local_pdf_receipts_no_replace BEFORE INSERT ON local_pdf_receipts
WHEN EXISTS (SELECT 1 FROM local_pdf_receipts WHERE id=NEW.id OR request_key=NEW.request_key)
BEGIN SELECT RAISE(ABORT,'local PDF receipt already exists'); END;

CREATE TRIGGER local_pdf_receipts_no_update BEFORE UPDATE ON local_pdf_receipts
BEGIN SELECT RAISE(ABORT,'local PDF receipt is immutable'); END;

CREATE TRIGGER local_pdf_bytes_no_replace BEFORE INSERT ON local_pdf_bytes
WHEN EXISTS (SELECT 1 FROM local_pdf_bytes WHERE document_id=NEW.document_id)
BEGIN SELECT RAISE(ABORT,'local PDF bytes already exist'); END;

CREATE TRIGGER local_pdf_bytes_no_update BEFORE UPDATE ON local_pdf_bytes
BEGIN SELECT RAISE(ABORT,'local PDF bytes are immutable'); END;
