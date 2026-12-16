-- Observed authenticated WhatsApp app-state only. Independent of local stars
-- and of message delivery. No raw contact identifiers, message IDs from the
-- service, message bodies, or history replay.
CREATE TABLE whatsapp_star_observations (
    account_scope BLOB NOT NULL CHECK(length(account_scope)=32),
    peer BLOB NOT NULL CHECK(length(peer)=32),
    target_kind INTEGER NOT NULL CHECK(target_kind IN (1,2)),
    target BLOB NOT NULL CHECK(length(target)=32),
    version_ms INTEGER NOT NULL CHECK(version_ms>0),
    starred INTEGER NOT NULL CHECK(starred IN (0,1)),
    PRIMARY KEY(account_scope,peer,target_kind,target)
) STRICT, WITHOUT ROWID;
CREATE INDEX whatsapp_observed_star_page
    ON whatsapp_star_observations(account_scope,peer,version_ms DESC,target_kind DESC,target DESC)
    WHERE starred=1;

CREATE TABLE whatsapp_observed_star_gap (
    account_scope BLOB PRIMARY KEY CHECK(length(account_scope)=32)
) STRICT, WITHOUT ROWID;
