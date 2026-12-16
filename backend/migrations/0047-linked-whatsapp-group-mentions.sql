-- Presence is the sole fact: the original sender mentioned this linked
-- account. Do not retain the mention address, other recipients or raw IDs.
CREATE TABLE whatsapp_received_group_mentions (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id) ON DELETE CASCADE,
    FOREIGN KEY(message_id) REFERENCES whatsapp_group_authors(message_id),
    FOREIGN KEY(message_id) REFERENCES whatsapp_message_references(message_id)
) STRICT;
