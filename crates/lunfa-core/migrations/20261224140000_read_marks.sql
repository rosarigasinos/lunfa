-- Schema 8 (#28): read marks, moved here from the unencrypted `read-marks.sqlite`
-- beside presage's store, which listed every chat id (who you talk to). For each chat,
-- the sent time of the newest message read in it. Kept apart from `chats.read_up_to_ms`
-- because a mark can come before its chat's row does (presage's store is read first).
CREATE TABLE read_marks (
    chat          TEXT PRIMARY KEY NOT NULL,
    read_up_to_ms INTEGER NOT NULL CHECK (read_up_to_ms >= 0)
) STRICT;
