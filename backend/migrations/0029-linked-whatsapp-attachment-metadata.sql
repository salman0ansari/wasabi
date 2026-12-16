-- Metadata from supported authenticated envelopes only. No media bytes,
-- download credentials, file paths, checksums, filenames, or claims of
-- decoded/verified attachments.
CREATE TABLE whatsapp_received_attachments (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    content_kind INTEGER NOT NULL CHECK(content_kind IN (1,2,3)),
    declared_size INTEGER CHECK(declared_size BETWEEN 1 AND 2147483648),
    has_caption INTEGER NOT NULL CHECK(has_caption IN (0,1)),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT;
