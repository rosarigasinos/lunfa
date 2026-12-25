-- Schema 10 (#38): each chat's disappearing-message timer, and the timeline notices that
-- change it. `expire_timer_version` is Signal's version of that timer: a change with a
-- lower version is stale and is ignored, so a timer imported from Link & Sync is not
-- undone by an older one. A notice is saved as a 'group_update' row (a centred line that
-- never counts as unread, takes no receipt and has no timer of its own, as group
-- changes) with `timer_notice_s` set: the new timer in seconds, 0 when turned off.
-- Readers show such rows as MessageKind::TimerChange. This avoids rebuilding `messages`
-- to widen its `kind` check.
ALTER TABLE chats ADD COLUMN expire_timer_s INTEGER CHECK (expire_timer_s > 0);
ALTER TABLE chats ADD COLUMN expire_timer_version INTEGER NOT NULL DEFAULT 0
    CHECK (expire_timer_version >= 0);
ALTER TABLE messages ADD COLUMN timer_notice_s INTEGER CHECK (timer_notice_s >= 0);
