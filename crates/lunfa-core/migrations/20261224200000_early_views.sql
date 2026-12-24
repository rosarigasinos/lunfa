-- View-once media another of our devices opened before the message reached us (#38):
-- the "opened" sync came first. Kept until the message comes, which then arrives
-- opened, or dropped with pending_changes after PENDING_CHANGE_MAX_AGE_MS.
CREATE TABLE early_views (
    target         TEXT PRIMARY KEY NOT NULL,
    received_at_ms INTEGER NOT NULL CHECK (received_at_ms >= 0)
) STRICT;
