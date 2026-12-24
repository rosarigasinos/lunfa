-- Schema 9 (#208): message requests. For each person (a direct chat's id), whether we
-- accepted their chat and whether they are blocked, as our phone or this device said
-- last. Kept apart from `chats` because a block list can name people with no chat here.
-- A direct chat with no row, and nothing sent by us, is a message request.
CREATE TABLE chat_consent (
    chat     TEXT PRIMARY KEY NOT NULL,
    accepted INTEGER NOT NULL CHECK (accepted IN (0, 1)),
    blocked  INTEGER NOT NULL CHECK (blocked IN (0, 1))
) STRICT;
