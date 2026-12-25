-- Schema (#81): a Telegram import saved into the history.
--
-- A chat that only an import knows (a Telegram group, or a person with no Signal chat)
-- is Lunfa-only: shown in the chat list, read-only, never sent to.
ALTER TABLE chats ADD COLUMN local_only INTEGER NOT NULL DEFAULT 0
    CHECK (local_only IN (0, 1));

-- Which import brought a message, so the whole import can be removed again. NULL for
-- everything else.
ALTER TABLE messages ADD COLUMN import_batch TEXT;
CREATE INDEX messages_by_import ON messages (import_batch) WHERE import_batch IS NOT NULL;

-- The bytes of an imported photo or file. They come from a folder on this computer, not
-- from Signal's servers, so there is nothing to download them from later: they are kept
-- here, encrypted with the database, and never written anywhere else.
CREATE TABLE attachment_data (
    message  INTEGER NOT NULL,
    position INTEGER NOT NULL,
    data     BLOB NOT NULL,
    PRIMARY KEY (message, position),
    FOREIGN KEY (message, position) REFERENCES attachments (message, position)
        ON DELETE CASCADE
) STRICT;

-- Imports saved into the history, for the list to remove one from.
CREATE TABLE telegram_committed (
    batch          TEXT PRIMARY KEY NOT NULL,
    imported_at_ms INTEGER NOT NULL CHECK (imported_at_ms >= 0),
    chats          INTEGER NOT NULL CHECK (chats >= 0),
    messages       INTEGER NOT NULL CHECK (messages >= 0)
) STRICT;
