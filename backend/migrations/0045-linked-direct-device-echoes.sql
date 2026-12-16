-- Exact authenticated own-device DM stanza identity. Only opaque scope
-- and alias proofs; no recipient/name, receipt, outbound authority or body.
CREATE TABLE whatsapp_direct_device_echoes (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32 AND account_scope<>zeroblob(32)),
    pn_peer BLOB NOT NULL CHECK(length(pn_peer)=32 AND pn_peer<>zeroblob(32) AND pn_peer<>account_scope),
    pn_key BLOB NOT NULL CHECK(length(pn_key)=32 AND pn_key<>zeroblob(32)),
    lid_peer BLOB,
    lid_key BLOB,
    CHECK((lid_peer IS NULL AND lid_key IS NULL) OR
          (lid_peer IS NOT NULL AND lid_key IS NOT NULL AND length(lid_peer)=32 AND length(lid_key)=32
           AND lid_peer<>zeroblob(32) AND lid_key<>zeroblob(32) AND lid_peer<>pn_peer
           AND lid_peer<>account_scope AND lid_key<>pn_key)),
    UNIQUE(account_scope,pn_peer,pn_key),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT;
CREATE UNIQUE INDEX whatsapp_direct_device_echoes_lid
    ON whatsapp_direct_device_echoes(account_scope,lid_peer,lid_key) WHERE lid_peer IS NOT NULL;
