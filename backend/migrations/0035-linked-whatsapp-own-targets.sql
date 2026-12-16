-- Stored only for future exact, user-confirmed actions on app-authored DMs.
-- The SDK worker seals the original ID for this account+route+receipt key.
-- Historical receipts have no operation authority and aren't backfilled.
CREATE TABLE whatsapp_own_targets (
    attempt BLOB PRIMARY KEY REFERENCES whatsapp_receipt_bindings(attempt),
    capsule BLOB NOT NULL CHECK(length(capsule) BETWEEN 29 AND 156),
    held_server_ms INTEGER NOT NULL DEFAULT -1 CHECK(held_server_ms >= -1),
    held_authored_ms INTEGER NOT NULL DEFAULT -1 CHECK(held_authored_ms >= -1),
    CHECK((held_server_ms = -1 AND held_authored_ms = -1)
        OR (held_server_ms = 0 AND held_authored_ms = 0)
        OR (held_server_ms > 0 AND held_authored_ms > 0))
) STRICT, WITHOUT ROWID;
