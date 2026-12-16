-- The exact private digest of the SDK-generated wire id and selected direct
-- recipient is durable before the worker may send. Do not backfill earlier
-- sends from timing, body equality or local handoff state.
CREATE TABLE whatsapp_receipt_bindings (
    attempt BLOB PRIMARY KEY REFERENCES whatsapp_text_attempts(attempt),
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32),
    peer BLOB NOT NULL CHECK(length(peer)=32),
    message_key BLOB NOT NULL CHECK(length(message_key)=32),
    evidence INTEGER NOT NULL DEFAULT 0 CHECK(evidence BETWEEN 0 AND 3),
    UNIQUE(account_scope,peer,message_key)
) STRICT, WITHOUT ROWID;
