-- Who our group messages sent from this device reached (#255): one row per member it
-- was for. A retry updates the rows of the members it went to.
CREATE TABLE group_delivery (
    message   INTEGER NOT NULL REFERENCES messages (seq) ON DELETE CASCADE,
    recipient TEXT NOT NULL,
    delivered INTEGER NOT NULL CHECK (delivered IN (0, 1)),
    PRIMARY KEY (message, recipient)
) STRICT, WITHOUT ROWID;
