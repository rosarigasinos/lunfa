-- Schema (#87): each chat a saved Telegram import brought, and where its messages are
-- now, so it can be matched to another chat later.
CREATE TABLE telegram_saved_chats (
    batch       TEXT NOT NULL REFERENCES telegram_committed (batch) ON DELETE CASCADE,
    -- The Telegram chat's id, as text: the staged chat's key, and the third part of its
    -- messages' ids (tg:<owner>:<chat>:<message>).
    key         TEXT NOT NULL,
    -- How Telegram knows it (TelegramChatKind, snake_case), and its name there.
    kind        TEXT NOT NULL,
    name        TEXT NOT NULL,
    -- The chat its messages are in now.
    chat        TEXT NOT NULL,
    PRIMARY KEY (batch, key)
) STRICT;
