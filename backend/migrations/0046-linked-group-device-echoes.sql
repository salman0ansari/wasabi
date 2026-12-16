-- Authenticated own-device group text only. No participant names, address,
-- original provider ID, outbound capsule, receipt evidence or unread state.
CREATE TABLE whatsapp_group_device_echoes (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32 AND account_scope<>zeroblob(32)),
    peer BLOB NOT NULL CHECK(length(peer)=32 AND peer<>zeroblob(32) AND peer<>account_scope),
    message_key BLOB NOT NULL CHECK(length(message_key)=32 AND message_key<>zeroblob(32)),
    authored_key BLOB NOT NULL CHECK(length(authored_key)=32 AND authored_key<>zeroblob(32)
                                     AND authored_key<>message_key),
    UNIQUE(account_scope,peer,message_key),
    UNIQUE(account_scope,peer,authored_key),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT;
