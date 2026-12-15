-- One image reference per queued message. Multiple messages may reference
-- the same immutable object. The cache is not reclaimed by this migration.
CREATE TABLE message_images (
    message_id INTEGER PRIMARY KEY REFERENCES outbox(message_id),
    digest TEXT NOT NULL CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    kind TEXT NOT NULL CHECK (kind = 'image/png'),
    byte_size INTEGER NOT NULL CHECK (byte_size BETWEEN 1 AND 16777216)
) STRICT;

CREATE TRIGGER image_message_reference_is_immutable
BEFORE UPDATE ON message_images
BEGIN SELECT RAISE(ABORT, 'image reference is immutable'); END;
