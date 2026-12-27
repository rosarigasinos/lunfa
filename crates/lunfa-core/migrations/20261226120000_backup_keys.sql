-- The account's media root backup key (#45): 32 random bytes the phone made, which every
-- Signal backup of this account carries (BackupInfo.mediaRootBackupKey) and which encrypts
-- its media on Signal's backup servers. Linking doesn't hand it over; the phone sends it in
-- a Keys sync message, on request. One row, once known.
CREATE TABLE backup_keys (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    media_root_key BLOB NOT NULL CHECK (length(media_root_key) = 32)
) STRICT;
