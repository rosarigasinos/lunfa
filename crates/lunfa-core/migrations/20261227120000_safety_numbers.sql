-- Safety numbers: each contact's identity key as we last saw it, keyed by their direct
-- chat's id, to tell when it changes (src/safety.rs has the rules, Signal Desktop's).
-- `verified` is the phone's word ('verified'), or 'unverified' once a verified key
-- changed; `changed_at_ms` is NULL while the key is the first one seen; `approved` is
-- 0 from a change until someone accepts it.
CREATE TABLE identities (
    recipient     TEXT PRIMARY KEY NOT NULL,
    identity_key  BLOB NOT NULL,
    verified      TEXT NOT NULL DEFAULT 'default'
        CHECK (verified IN ('default', 'verified', 'unverified')),
    changed_at_ms INTEGER CHECK (changed_at_ms >= 0),
    approved      INTEGER NOT NULL DEFAULT 1 CHECK (approved IN (0, 1))
) STRICT;
-- A timeline notice that someone's safety number changed is a 'group_update' row (a
-- centred line, never unread, as group changes and timer notices) with
-- `safety_notice` = 1. Readers show it as MessageKind::SafetyNumberChange.
ALTER TABLE messages ADD COLUMN safety_notice INTEGER CHECK (safety_notice = 1);
