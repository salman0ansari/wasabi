CREATE TABLE inbound_streams (
    stream_key TEXT PRIMARY KEY CHECK (length(stream_key) BETWEEN 1 AND 96),
    last_sequence INTEGER NOT NULL CHECK (last_sequence >= 0)
) STRICT, WITHOUT ROWID;

CREATE TABLE inbound_events (
    stream_key TEXT NOT NULL REFERENCES inbound_streams(stream_key),
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    event_key TEXT NOT NULL CHECK (length(event_key) BETWEEN 1 AND 96),
    message_id INTEGER NOT NULL UNIQUE REFERENCES messages(id),
    PRIMARY KEY (stream_key, sequence),
    UNIQUE (stream_key, event_key)
) STRICT, WITHOUT ROWID;

-- Each stored message belongs to exactly one direction projection. A missing
-- direction is not silently treated as incoming by timeline reads.
CREATE TRIGGER inbound_event_excludes_outbox BEFORE INSERT ON inbound_events
WHEN EXISTS(SELECT 1 FROM outbox WHERE message_id=NEW.message_id)
BEGIN SELECT RAISE(ABORT, 'message belongs to outbox'); END;

CREATE TRIGGER outbox_excludes_inbound_event BEFORE INSERT ON outbox
WHEN EXISTS(SELECT 1 FROM inbound_events WHERE message_id=NEW.message_id)
BEGIN SELECT RAISE(ABORT, 'message belongs to inbound stream'); END;

CREATE INDEX messages_conversation_timeline ON messages(conversation_id, id DESC);
