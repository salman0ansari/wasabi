-- Immutable received WhatsApp poll display metadata. Neither local fixture
-- ballots nor provider vote secrets are represented in this table.
CREATE TABLE whatsapp_received_polls (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    definition BLOB NOT NULL CHECK(length(definition) BETWEEN 11 AND 2332),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT;
