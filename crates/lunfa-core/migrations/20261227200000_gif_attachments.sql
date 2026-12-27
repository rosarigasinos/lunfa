-- GIFs (live test, 27/12/2026): Signal sends a GIF as a short silent MP4 with the
-- GIF flag; the UI plays it muted and looped in the bubble.
ALTER TABLE attachments ADD COLUMN gif INTEGER NOT NULL DEFAULT 0 CHECK (gif IN (0, 1));
