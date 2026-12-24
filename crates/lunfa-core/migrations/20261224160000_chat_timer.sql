-- Schema 10 (#38): each chat's disappearing-message timer, and the timeline notices that
-- change it. A notice is saved as a 'group_update' row (a centred line that never
-- counts as unread, takes no receipt and has no timer of its own, as group changes)
-- with `timer_notice_s` set: the new timer in seconds, 0 when turned off. Readers show
-- such rows as MessageKind::TimerChange. This avoids rebuilding `messages` to widen
-- its `kind` check.
ALTER TABLE chats ADD COLUMN expire_timer_s INTEGER CHECK (expire_timer_s > 0);
ALTER TABLE messages ADD COLUMN timer_notice_s INTEGER CHECK (timer_notice_s >= 0);
