-- Preserve the exact existing linked attachment metadata. Ordinary MP4
-- adds only a distinct type and an optional bounded sender-reported duration.
CREATE TABLE whatsapp_received_attachments_v40 (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    content_kind INTEGER NOT NULL CHECK(content_kind IN (1,2,3,4,5,6,7)),
    declared_size INTEGER CHECK(declared_size BETWEEN 1 AND 2147483648),
    has_caption INTEGER NOT NULL CHECK(has_caption IN (0,1)),
    duration_seconds INTEGER CHECK(duration_seconds IS NULL OR
        (content_kind IN (4,5) AND duration_seconds BETWEEN 1 AND 86400)
        OR (content_kind=7 AND duration_seconds BETWEEN 1 AND 7200)),
    CHECK(content_kind NOT IN (4,5,6) OR has_caption=0),
    CHECK(content_kind<>6 OR declared_size IS NULL OR declared_size<=524288),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT;
INSERT INTO whatsapp_received_attachments_v40
    (message_id,conversation_id,content_kind,declared_size,has_caption,duration_seconds)
    SELECT message_id,conversation_id,content_kind,declared_size,has_caption,duration_seconds
    FROM whatsapp_received_attachments;
DROP TABLE whatsapp_received_attachments;
ALTER TABLE whatsapp_received_attachments_v40 RENAME TO whatsapp_received_attachments;
