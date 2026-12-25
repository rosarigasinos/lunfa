-- Why a group takes no messages from us (#255): 'not_member' or 'admins_only'; NULL
-- when we may send, and for every other chat.
ALTER TABLE chats ADD COLUMN send_blocked TEXT
    CHECK (send_blocked IS NULL OR send_blocked IN ('not_member', 'admins_only'));
