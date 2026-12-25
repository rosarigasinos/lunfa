-- Schema 12 (#85): read receipts for a few people. Each row is a person (a direct
-- chat's id) who gets read receipts from Lunfa even when the account's Signal setting
-- turns read receipts off, and whose read ticks we see in return. Kept apart from
-- `chats`, as `chat_consent` is, because the list can name someone with no chat here.
CREATE TABLE receipt_people (
    chat TEXT PRIMARY KEY NOT NULL
) STRICT;
