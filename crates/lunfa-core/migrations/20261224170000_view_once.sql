-- Schema 11 (#38): view-once media. `view_once` marks a message whose one photo or
-- video opens once; `viewed` that it was opened (here or on another of our devices) or
-- is ours, and so has no attachments left: they are deleted, pointer and all, and a
-- message seen again never takes them back.
ALTER TABLE messages ADD COLUMN view_once INTEGER NOT NULL DEFAULT 0 CHECK (view_once IN (0, 1));
ALTER TABLE messages ADD COLUMN viewed INTEGER NOT NULL DEFAULT 0 CHECK (viewed IN (0, 1));
