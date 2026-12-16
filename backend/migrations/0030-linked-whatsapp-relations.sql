-- Account/chat/author/message identities are keyed by the companion. No raw
-- stanza IDs, JIDs, embedded quote bodies or raw SDK events enter these tables.
CREATE TABLE whatsapp_message_references (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    own_key BLOB NOT NULL CHECK(length(own_key)=32),
    quote_kind INTEGER CHECK(quote_kind IN (1,2)),
    quote_key BLOB CHECK(length(quote_key)=32),
    reply_capsule BLOB CHECK(length(reply_capsule) BETWEEN 29 AND 156),
    CHECK((quote_kind IS NULL) = (quote_key IS NULL)),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT;

-- Multiple device envelopes could project the same canonical address/id.
-- Reads deliberately fail closed if such an identity matches more than one row.
CREATE INDEX whatsapp_message_reference_lookup
    ON whatsapp_message_references(conversation_id,own_key,message_id);

CREATE TABLE whatsapp_reaction_events (
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    event BLOB NOT NULL CHECK(length(event)=32),
    message_id INTEGER NOT NULL,
    actor BLOB NOT NULL CHECK(length(actor)=32),
    server_ms INTEGER NOT NULL CHECK(server_ms>0),
    authored_ms INTEGER NOT NULL CHECK(authored_ms>0),
    glyph INTEGER NOT NULL CHECK(glyph BETWEEN 0 AND 8),
    PRIMARY KEY(conversation_id,event),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT, WITHOUT ROWID;

-- Retain a clear tombstone so older events cannot recreate a removed reaction.
CREATE TABLE whatsapp_active_reactions (
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    message_id INTEGER NOT NULL,
    actor BLOB NOT NULL CHECK(length(actor)=32),
    server_ms INTEGER NOT NULL CHECK(server_ms>0),
    authored_ms INTEGER NOT NULL CHECK(authored_ms>0),
    glyph INTEGER NOT NULL CHECK(glyph BETWEEN 0 AND 8),
    PRIMARY KEY(conversation_id,message_id,actor),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT, WITHOUT ROWID;
