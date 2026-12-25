-- Files for scheduled sends (#39). They are read when the send is scheduled
-- and kept here, encrypted like the rest of the database, until it goes out or is
-- cancelled: never as plain files on disk, and a moved or changed original changes
-- nothing. A row goes with its scheduled send (ON DELETE CASCADE).
CREATE TABLE scheduled_files (
    schedule     TEXT NOT NULL REFERENCES scheduled_sends (id) ON DELETE CASCADE,
    position     INTEGER NOT NULL CHECK (position >= 0),
    name         TEXT NOT NULL,
    content_type TEXT NOT NULL,
    data         BLOB NOT NULL,
    PRIMARY KEY (schedule, position)
) STRICT;
