-- Who our group messages sent from this device reached (#255): one row per member it
-- was for. A retry updates the rows of the members it went to.
CREATE TABLE group_delivery (
    message   INTEGER NOT NULL REFERENCES messages (seq) ON DELETE CASCADE,
    recipient TEXT NOT NULL,
    delivered INTEGER NOT NULL CHECK (delivered IN (0, 1)),
    PRIMARY KEY (message, recipient)
) STRICT, WITHOUT ROWID;

-- Whether only admins may send in a group, as the group server last said (#255): presage's
-- store doesn't keep it. NULL until first read; kept when the server can't be reached.
ALTER TABLE chats ADD COLUMN announcements_only INTEGER
    CHECK (announcements_only IS NULL OR announcements_only IN (0, 1));
