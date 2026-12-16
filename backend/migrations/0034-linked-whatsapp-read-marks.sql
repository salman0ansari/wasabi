-- Last observed *account chat mark*, not a per-message receipt/counter.
-- Kept apart from Studio's reading positions and local unread preferences.
CREATE TABLE whatsapp_observed_read_marks (
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32),
    peer BLOB NOT NULL REFERENCES whatsapp_text_routes(peer) ON DELETE CASCADE,
    version_ms INTEGER NOT NULL CHECK(version_ms>0),
    value INTEGER NOT NULL CHECK(value BETWEEN -1 AND 1),
    PRIMARY KEY(account_scope,peer)
) STRICT, WITHOUT ROWID;
