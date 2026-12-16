-- Ordinary authenticated received link preview text only. The original
-- message body and inbound receipt are untouched; this sidecar has no URL,
-- scheme, path, thumbnail material, or search projection.
CREATE TABLE whatsapp_received_link_previews (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    original_key BLOB NOT NULL CHECK(length(original_key)=32 AND original_key<>zeroblob(32)),
    group_author BLOB CHECK(length(group_author)=32 AND group_author<>zeroblob(32)),
    host TEXT NOT NULL CHECK(length(CAST(host AS BLOB)) BETWEEN 3 AND 253 AND host NOT GLOB '*[^a-z0-9.-]*'),
    title TEXT NOT NULL CHECK(length(CAST(title AS BLOB)) BETWEEN 1 AND 160),
    summary TEXT CHECK(length(CAST(summary AS BLOB)) BETWEEN 1 AND 320),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id) ON DELETE CASCADE
) STRICT;
