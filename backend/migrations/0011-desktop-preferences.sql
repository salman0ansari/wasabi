CREATE TABLE desktop_preferences (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1) REFERENCES profile(singleton),
    revision INTEGER NOT NULL CHECK (revision > 0),
    theme INTEGER NOT NULL CHECK (theme BETWEEN 0 AND 2),
    sidebar_width INTEGER NOT NULL CHECK (sidebar_width BETWEEN 270 AND 460)
) STRICT;
