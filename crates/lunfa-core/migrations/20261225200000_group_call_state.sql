-- Whether a group call is still running (#32), as Signal's calling server last said, and
-- when we saw it end. `state` is 'unknown' (not asked yet), 'active' or 'ended'. Calls
-- from before this migration count as ended, with no end time: nobody asks about them.
ALTER TABLE group_calls ADD COLUMN state TEXT NOT NULL DEFAULT 'ended'
    CHECK (state IN ('unknown', 'active', 'ended'));
ALTER TABLE group_calls ADD COLUMN ended_at_ms INTEGER;
