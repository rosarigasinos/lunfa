-- Schema (#81): a Telegram import being staged. Nothing here shows in any chat: the
-- user confirms where each Telegram chat goes first. One staged import per account
-- (this database); staging again replaces it. `data` is the chat's messages as JSON,
-- kept for the commit; like everything here it is encrypted with the database.
CREATE TABLE telegram_imports (
    batch          TEXT PRIMARY KEY NOT NULL,
    path           TEXT NOT NULL,
    staged_at_ms   INTEGER NOT NULL CHECK (staged_at_ms >= 0),
    skipped_messages INTEGER NOT NULL DEFAULT 0 CHECK (skipped_messages >= 0),
    skipped_chats  INTEGER NOT NULL DEFAULT 0 CHECK (skipped_chats >= 0)
) STRICT;

CREATE TABLE telegram_staged_chats (
    batch    TEXT NOT NULL REFERENCES telegram_imports (batch) ON DELETE CASCADE,
    key      TEXT NOT NULL,
    position INTEGER NOT NULL,
    -- The row the import screen shows (StagedChat), as JSON.
    row      TEXT NOT NULL,
    data     BLOB NOT NULL,
    PRIMARY KEY (batch, key)
) STRICT;
