//! Our texts whose send failed. The core keeps such a text, `failed`, under its own id,
//! and pushes it (`message_updated`) next to the send's error. The row the UI showed at
//! once (the local echo) gives way to it, so Retry can send it again. A retry goes whole,
//! at the text's own time, which the recipient's apps read as the same message, never
//! twice, even when the first try may have arrived (`maybe_sent`).
//!
//! Pairing goes by the send: the push waits until the error names its request, and so
//! its echo. Only when the push comes after the error does it look for an echo whose send
//! already failed (or is held for a changed safety number), never one still on its way.

use std::collections::VecDeque;

use super::*;

/// The most of each kind kept waiting: a push or a failed echo that never finds its pair
/// (no app database, a closed chat) ages out.
const WAITING_MAX: usize = 8;

#[derive(Default)]
pub(super) struct Kept {
    /// Pushed kept texts whose send hasn't answered yet, oldest first.
    pushed: VecDeque<Message>,
    /// Echoes whose send failed or is held before its kept text was pushed, oldest first.
    unpaired: VecDeque<MessageId>,
}

fn push_capped<T>(queue: &mut VecDeque<T>, item: T) {
    if queue.len() >= WAITING_MAX {
        queue.pop_front();
    }
    queue.push_back(item);
}

impl UiHub {
    /// A pushed `message_updated` for the open account. Returns the message to show as
    /// an update, or `None` when it is our kept failed text, new to the window: it waits
    /// for its send's error, or takes the place of an echo whose send already failed.
    pub(super) fn adopt_failed(&mut self, message: Message) -> Option<Message> {
        if !message.from_me
            || message.status != Some(MessageStatus::Failed)
            || self.timeline.chat() != Some(&message.chat)
            || self.timeline.position(&message.id).is_some()
        {
            return Some(message);
        }
        let echo = self.kept.unpaired.iter().position(|local| {
            self.timeline
                .find(local)
                .is_some_and(|m| m.chat == message.chat && m.text == message.text)
        });
        match echo.and_then(|i| self.kept.unpaired.remove(i)) {
            Some(local) => {
                let held = self.learn_stored(&local, &message.id);
                self.take_place(&local, message, held);
            }
            None => push_capped(&mut self.kept.pushed, message),
        }
        None
    }

    /// The send of echo `local` failed: its kept text takes its place if it came, else
    /// the echo shows failed until it does.
    pub(super) fn send_failed(&mut self, local: &MessageId) {
        match self.take_pushed(local) {
            Some(kept) => self.take_place(local, kept, false),
            None => {
                let ops = self.timeline.fail(&*self.clock, local);
                self.sink.messages(ops);
                push_capped(&mut self.kept.unpaired, local.clone());
            }
        }
    }

    /// The send of echo `local` is held for a changed safety number: its kept text, if it
    /// came, takes its place, still shown on its way, and "Send anyway" sends that one
    /// again. Returns its id.
    pub(super) fn send_held_kept(&mut self, local: &MessageId) -> Option<MessageId> {
        let Some(kept) = self.take_pushed(local) else {
            push_capped(&mut self.kept.unpaired, local.clone());
            return None;
        };
        let id = kept.id.clone();
        self.take_place(local, kept, true);
        Some(id)
    }

    /// The oldest pushed kept text that is echo `local`'s: same chat, same text.
    fn take_pushed(&mut self, local: &MessageId) -> Option<Message> {
        let echo = self.timeline.find(local)?;
        let i = self
            .kept
            .pushed
            .iter()
            .position(|m| m.chat == echo.chat && m.text == echo.text)?;
        self.kept.pushed.remove(i)
    }

    /// A held send of echo `local` learns its kept id. Returns whether it is held.
    fn learn_stored(&mut self, local: &MessageId, id: &MessageId) -> bool {
        let mut held = false;
        for (_, pending) in self.safety.held.iter_mut().flat_map(|h| h.sends.iter_mut()) {
            if let Pending::Send { local: l, stored } = pending
                && l == local
            {
                *stored = Some(id.clone());
                held = true;
            }
        }
        held
    }

    fn take_place(&mut self, local: &MessageId, mut kept: Message, on_its_way: bool) {
        if on_its_way {
            kept.status = Some(MessageStatus::Sending);
        }
        let ops = self.timeline.replace(&*self.clock, local, kept);
        self.sink.messages(ops);
    }

    /// Sends our failed text `id` again. Its row shows it on its way until the core
    /// answers: `send_retried` with it sent, or an error that marks it failed again.
    pub(super) fn resend(&mut self, id: MessageId) {
        let (Some(account), Some(chat)) = (self.account.clone(), self.timeline.chat().cloned())
        else {
            return;
        };
        self.resend_in(account, chat, id);
    }

    /// [`UiHub::resend`] in `chat`, open or not.
    pub(super) fn resend_in(&mut self, account: AccountId, chat: ChatId, id: MessageId) {
        if self
            .pending
            .values()
            .any(|p| matches!(p, Pending::Resend(m) if *m == id))
        {
            return;
        }
        if let Some(mut shown) = self.timeline.find(&id).cloned() {
            shown.status = Some(MessageStatus::Sending);
            let ops = self.timeline.update(&*self.clock, shown);
            self.sink.messages(ops);
        }
        let request_id = self.request_id();
        self.pending.insert(request_id, Pending::Resend(id.clone()));
        self.submit(Command::RetrySend {
            request_id,
            account,
            chat,
            message: id,
        });
    }
}
