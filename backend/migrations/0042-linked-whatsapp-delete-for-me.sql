-- Authenticated user-specific removal of saved linked direct text only.
-- Original intake, bodies, timestamps and replies stay immutable. This
-- independent terminal overlay is not a revoke-for-everyone receipt.
CREATE TABLE whatsapp_removed_for_me (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    target BLOB NOT NULL CHECK(length(target)=32 AND target<>zeroblob(32)),
    observed_ms INTEGER NOT NULL CHECK(observed_ms>0),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT;
CREATE INDEX whatsapp_removed_for_me_target
    ON whatsapp_removed_for_me(conversation_id,target);
CREATE TRIGGER whatsapp_removed_for_me_terminal
    BEFORE UPDATE ON whatsapp_removed_for_me
    BEGIN SELECT RAISE(ABORT,'linked removal is terminal'); END;
