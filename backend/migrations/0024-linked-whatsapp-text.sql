-- Not a contacts import. Each row is created on first authenticated live
-- direct text in this workspace. Routing capabilities are sealed by the
-- session worker; the Workspace never stores a plaintext recipient address.
CREATE TABLE whatsapp_text_routes (
    peer BLOB PRIMARY KEY CHECK(length(peer)=32),
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32),
    conversation_id INTEGER NOT NULL UNIQUE REFERENCES conversations(id),
    route BLOB NOT NULL CHECK(length(route) BETWEEN 29 AND 96)
) STRICT, WITHOUT ROWID;
