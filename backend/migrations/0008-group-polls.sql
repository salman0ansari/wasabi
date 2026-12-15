CREATE TABLE fixture_group_polls (
    id INTEGER PRIMARY KEY CHECK (id > 0),
    conversation_id INTEGER NOT NULL REFERENCES fixture_groups(conversation_id),
    question TEXT NOT NULL CHECK (length(question) BETWEEN 1 AND 240),
    mode INTEGER NOT NULL CHECK (mode IN (0,1)),
    created_ms INTEGER NOT NULL CHECK (created_ms >= 0),
    cutoff_ms INTEGER NOT NULL CHECK (cutoff_ms > created_ms),
    observed_ms INTEGER NOT NULL CHECK (observed_ms BETWEEN created_ms AND cutoff_ms),
    closed_ms INTEGER CHECK (closed_ms IS NULL OR
        (closed_ms=observed_ms AND closed_ms<cutoff_ms)),
    UNIQUE (id, conversation_id)
) STRICT;

CREATE TABLE fixture_poll_options (
    poll_id INTEGER NOT NULL REFERENCES fixture_group_polls(id),
    ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 1 AND 8),
    label TEXT NOT NULL CHECK (length(label) BETWEEN 1 AND 96),
    PRIMARY KEY (poll_id, ordinal),
    UNIQUE (poll_id, label)
) STRICT, WITHOUT ROWID;

CREATE TABLE fixture_poll_ballots (
    poll_id INTEGER NOT NULL,
    conversation_id INTEGER NOT NULL,
    voter INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    PRIMARY KEY (poll_id, voter),
    FOREIGN KEY (poll_id, conversation_id) REFERENCES fixture_group_polls(id, conversation_id),
    FOREIGN KEY (conversation_id, voter) REFERENCES fixture_group_members(conversation_id, actor)
        ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE fixture_poll_choices (
    poll_id INTEGER NOT NULL,
    voter INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    PRIMARY KEY (poll_id, voter, ordinal),
    FOREIGN KEY (poll_id, voter) REFERENCES fixture_poll_ballots(poll_id, voter)
        ON DELETE CASCADE,
    FOREIGN KEY (poll_id, ordinal) REFERENCES fixture_poll_options(poll_id, ordinal)
) STRICT, WITHOUT ROWID;

CREATE INDEX fixture_poll_group_voter ON fixture_poll_ballots(conversation_id, voter);
CREATE INDEX fixture_poll_option_votes ON fixture_poll_choices(poll_id, ordinal);
