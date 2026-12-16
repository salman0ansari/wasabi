-- Locally observed, authenticated app-state contact actions, not an address
-- book import. Removing an entry does not remove or redirect an existing chat.
CREATE TABLE whatsapp_contact_directory (
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32),
    peer BLOB NOT NULL CHECK(length(peer)=32),
    version_ms INTEGER NOT NULL CHECK(version_ms>0),
    label TEXT,
    ending TEXT,
    route BLOB,
    PRIMARY KEY(account_scope,peer),
    CHECK ((label IS NULL AND ending IS NULL AND route IS NULL)
        OR (label IS NOT NULL AND length(label) BETWEEN 1 AND 120
            AND ending IS NOT NULL AND length(ending)=4 AND ending NOT GLOB '*[^0-9]*'
            AND route IS NOT NULL AND length(route) BETWEEN 29 AND 96))
) STRICT, WITHOUT ROWID;
CREATE TABLE whatsapp_contact_catalog_gaps (
    account_scope BLOB PRIMARY KEY CHECK(length(account_scope)=32)
) STRICT, WITHOUT ROWID;
