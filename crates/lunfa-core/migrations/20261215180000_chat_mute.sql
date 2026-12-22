-- Schema 4 (#70): until when a chat is muted, as Signal keeps it (ms since the epoch;
-- 9223372036854775807, i64::MAX, for "always"). NULL or a time in the past: not muted.
ALTER TABLE chats ADD COLUMN muted_until_ms INTEGER CHECK (muted_until_ms >= 0);
