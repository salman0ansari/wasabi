-- Seek a saved UTC day within one chat. Previous row identities, bodies,
-- draft/receipt data and timelines remain unchanged.
CREATE INDEX messages_conversation_created ON messages(conversation_id, created_ms, id);
