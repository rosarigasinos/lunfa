-- Group calls (#32): everyone who joins a group call sends the group an update naming
-- the call's era, so a call reaches us many times. The first update seen for an era
-- makes the call's row; this table remembers which, so the others make none.
-- `call_id` is the id our phone's call events give the call (RingRTC derives it from
-- the era, as a u64 kept here bit for bit as an i64).
CREATE TABLE group_calls (
    chat    TEXT NOT NULL REFERENCES chats (id) ON DELETE CASCADE,
    era     TEXT NOT NULL,
    call_id INTEGER NOT NULL,
    message TEXT NOT NULL,
    PRIMARY KEY (chat, era)
) STRICT;
CREATE INDEX group_calls_by_call_id ON group_calls (chat, call_id);
