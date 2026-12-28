//! Our texts whose send failed. The core keeps such a text, `failed`, under its own id,
//! and pushes it (`message_updated`) just before the send's error: the row the UI showed
//! at once (the local echo) gives way to it, so Retry can send it again. A retry goes
//! whole, at the text's own time, which the recipient's apps read as the same message,
//! never twice, even when the first try may have arrived (`maybe_sent`).

use super::*;

impl UiHub {
    /// A pushed `message_updated` for the open account. Returns the message to show as
    /// an update, or `None` when it took a local echo's place: our failed text, new to
    /// the window, whose echo (same chat, same text, still on its way or failed) is here.
    /// The oldest such echo, as sends go in order.
    pub(super) fn adopt_failed(&mut self, message: Message) -> Option<Message> {
        if !message.from_me
            || message.status != Some(MessageStatus::Failed)
            || self.timeline.chat() != Some(&message.chat)
            || self.timeline.position(&message.id).is_some()
        {
            return Some(message);
        }
        let Some(local) = self
            .timeline
            .messages()
            .filter(|m| {
                m.from_me
                    && m.id.as_str().starts_with(LOCAL_ID_PREFIX)
                    && matches!(
                        m.status,
                        Some(MessageStatus::Sending | MessageStatus::Failed)
                    )
                    && m.text == message.text
            })
            .last()
            .map(|m| m.id.clone())
        else {
            return Some(message);
        };
        // The send still waiting for its answer learns the id: "Send anyway" after a
        // changed safety number then sends this one again (hub/safety.rs).
        for pending in self.pending.values_mut() {
            if let Pending::Send { local: l, stored } = pending
                && *l == local
            {
                *stored = Some(message.id.clone());
            }
        }
        let ops = self.timeline.replace(&*self.clock, &local, message);
        self.sink.messages(ops);
        None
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
