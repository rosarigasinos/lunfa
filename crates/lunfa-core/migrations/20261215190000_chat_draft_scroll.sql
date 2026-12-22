-- Schema 5 (#41): what this device keeps per chat for the UI, never sent anywhere: the
-- unsent draft, and where the timeline was scrolled to (a message and an offset only the
-- UI interprets), so reopening a chat puts both back.
ALTER TABLE chats ADD COLUMN draft TEXT;
ALTER TABLE chats ADD COLUMN scroll_message TEXT;
ALTER TABLE chats ADD COLUMN scroll_offset_px INTEGER;
