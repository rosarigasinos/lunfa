-- Group calls (#32): everyone who joins a group call sends the group an update naming
-- the call's era, so a call reaches us many times. The first update seen for an era
-- makes the call's row; this table remembers which, so the others make none.
CREATE TABLE group_calls (
    chat    TEXT NOT NULL REFERENCES chats (id) ON DELETE CASCADE,
    era     TEXT NOT NULL,
    message TEXT NOT NULL,
    PRIMARY KEY (chat, era)
) STRICT;
