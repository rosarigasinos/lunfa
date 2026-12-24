-- Schema 6 (#38): disappearing messages. `expire_timer_s` is the timer the sender set,
-- in seconds; `expires_at_ms` is when the message goes: set when we send it, or when we
-- read one from someone else (Signal starts their timer on read). The core deletes a
-- message once that time passes, whether Lunfa was running or not.
ALTER TABLE messages ADD COLUMN expire_timer_s INTEGER CHECK (expire_timer_s > 0);
ALTER TABLE messages ADD COLUMN expires_at_ms INTEGER CHECK (expires_at_ms >= 0);
CREATE INDEX messages_by_expiry ON messages (expires_at_ms) WHERE expires_at_ms IS NOT NULL;
