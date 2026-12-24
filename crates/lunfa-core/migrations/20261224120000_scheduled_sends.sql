-- Schema 6 (#39): messages scheduled for later. Signal's servers can't hold them, so
-- Lunfa sends them itself while it runs; they wait here, encrypted like the rest of the
-- database, across restarts. `state` is waiting, missed or failed; `error` says why a
-- failed one failed (never its text). `sending` is written just before a send and the
-- row goes once it went: one still there at startup was cut off mid-send, so it reads
-- as failed and is never sent again by itself (it may have gone out).
CREATE TABLE scheduled_sends (
    id         TEXT PRIMARY KEY NOT NULL,
    chat       TEXT NOT NULL,
    body       TEXT NOT NULL,
    quote      TEXT,
    send_at_ms INTEGER NOT NULL CHECK (send_at_ms >= 0),
    state      TEXT NOT NULL CHECK (state IN ('waiting', 'missed', 'failed', 'sending')),
    error      TEXT
) STRICT;
