-- UI-only state for exactly known linked routes. This is not the local
-- outbox draft table, an attempt queue, or a history/credential store.
CREATE TABLE whatsapp_recent_chat (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id) ON DELETE CASCADE,
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32),
    peer BLOB NOT NULL CHECK(length(peer)=32),
    kind INTEGER NOT NULL CHECK(kind IN (0,1))
) STRICT;

CREATE TABLE whatsapp_compose_drafts (
    conversation_id INTEGER PRIMARY KEY REFERENCES whatsapp_text_routes(conversation_id) ON DELETE CASCADE,
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32),
    peer BLOB NOT NULL CHECK(length(peer)=32),
    kind INTEGER NOT NULL CHECK(kind IN (0,1)),
    revision INTEGER NOT NULL CHECK(revision>0),
    body TEXT NOT NULL CHECK(length(CAST(body AS BLOB))<=16384),
    quote_message_id INTEGER CHECK(quote_message_id>0)
) STRICT;
