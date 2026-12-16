-- Scoped observations of settings on a known linked chat. No change to
-- Studio's archive, pin, mute, read or other workspace preference records.
CREATE TABLE whatsapp_observed_inbox_settings (
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32),
    peer BLOB NOT NULL REFERENCES whatsapp_text_routes(peer) ON DELETE CASCADE,
    field INTEGER NOT NULL CHECK(field BETWEEN 1 AND 3),
    version_ms INTEGER NOT NULL CHECK(version_ms>0),
    value INTEGER NOT NULL CHECK(value BETWEEN -1 AND 1),
    mute_until_ms INTEGER CHECK(mute_until_ms=-1 OR mute_until_ms>0),
    PRIMARY KEY(account_scope,peer,field),
    CHECK(mute_until_ms IS NULL OR (field=3 AND value=1))
) STRICT, WITHOUT ROWID;
CREATE INDEX whatsapp_inbox_scope ON whatsapp_text_routes(account_scope,conversation_id);

CREATE TABLE whatsapp_inbox_observation_gap (
    account_scope BLOB PRIMARY KEY CHECK(length(account_scope)=32)
) STRICT, WITHOUT ROWID;
