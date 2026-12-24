//! Setting a chat's disappearing-message timer (#38), as Signal does: a data message
//! with the `EXPIRATION_TIMER_UPDATE` flag and the new timer (0 for off). presage gives
//! it the next timer version and keeps the chat's timer in its store, which every later
//! send reads. Our other devices get it as a sent sync. The timeline gets a
//! [`MessageKind::TimerChange`] notice, and the app database the chat's new timer.
//!
//! Only one-to-one chats for now: a group's timer is a group change.

use lunfa_core::{
    AccountId, BackendError, ChatId, Message, MessageExtras, MessageKind, MessageStatus,
};
use presage::proto::DataMessage;

use crate::convert::{self, Chat, EXPIRATION_TIMER_UPDATE};
use crate::{PresageBackend, mirror, now_ms};

impl PresageBackend {
    /// [`lunfa_core::Backend::set_chat_timer`].
    pub(crate) async fn send_chat_timer(
        &self,
        account: &AccountId,
        chat: &ChatId,
        seconds: Option<u32>,
    ) -> Result<(), BackendError> {
        let live = self.linked(account).await?;
        let recipient = live.recipient(chat)?;
        if !matches!(recipient.chat, Chat::Direct(_)) {
            return Err(BackendError::unsupported(
                "only one-to-one chats take a timer for now",
            ));
        }
        let sent_at_ms = now_ms()?;
        let message = timer_message(seconds, sent_at_ms);
        live.deliver(account, recipient.to, message, sent_at_ms)
            .await?;
        tracing::info!(%account, on = seconds.is_some(), "set a chat's timer");
        let notice = notice(&live, chat, seconds, sent_at_ms)?;
        if let Some(db) = self.readable_db(account)
            && let Err(err) = db.set_chat_timer(chat, seconds).await
        {
            tracing::warn!(%account, error = %err, "could not save a chat's timer");
        }
        self.push(lunfa_core::Update::MessageAdded {
            account: account.clone(),
            message: notice.clone(),
        });
        self.push_chat_row(
            account,
            &live,
            &recipient.chat,
            chat,
            lunfa_core::chat::timer_summary(seconds),
            sent_at_ms,
        )
        .await;
        self.queue_mirror(account, mirror::Job::Sent(notice));
        Ok(())
    }
}

/// The data message that sets the timer to `seconds` (0 turns it off).
pub(crate) fn timer_message(seconds: Option<u32>, sent_at_ms: u64) -> DataMessage {
    DataMessage {
        flags: Some(EXPIRATION_TIMER_UPDATE),
        expire_timer: Some(seconds.unwrap_or(0)),
        timestamp: Some(sent_at_ms),
        ..Default::default()
    }
}

/// Our notice in the timeline, under the id the sent message reads back with.
fn notice(
    live: &crate::Handle,
    chat: &ChatId,
    seconds: Option<u32>,
    sent_at_ms: u64,
) -> Result<Message, BackendError> {
    let id = convert::message_id(sent_at_ms, &live.me.into())
        .ok_or_else(|| BackendError::new("could not build a message id (a bug)"))?;
    Ok(Message {
        id,
        chat: chat.clone(),
        from_me: true,
        sender_name: None,
        text: lunfa_core::chat::timer_change_text(None, seconds),
        sent_at_ms,
        status: Some(MessageStatus::Sent),
        attachments: Vec::new(),
        extras: MessageExtras {
            kind: MessageKind::TimerChange,
            expire_timer_s: seconds,
            ..MessageExtras::default()
        },
    })
}

#[cfg(test)]
mod tests {
    use presage::libsignal_service::content::ContentBody;

    use super::*;
    use crate::convert::tests::{ME, THEM, aci, content, content_to};

    #[test]
    fn a_timer_change_reads_back_as_a_notice_on_both_sides() {
        let week = 7 * 24 * 3600;
        let sent = ContentBody::DataMessage(timer_message(Some(week), 1000));
        // As they get it.
        let theirs = convert::text(&content_to(aci(ME), aci(THEM), sent.clone()), aci(THEM))
            .expect("a notice");
        assert_eq!(theirs.kind, MessageKind::TimerChange);
        assert_eq!(theirs.expire_timer_s, Some(week));
        assert_eq!(theirs.body, "Disappearing messages set to 1 week");
        assert!(theirs.attachments.is_empty() && theirs.quote.is_none());
        // Turned off, from them to us.
        let off = ContentBody::DataMessage(timer_message(None, 2000));
        let ours = convert::text(&content(aci(THEM), off), aci(ME)).expect("a notice");
        assert_eq!(ours.kind, MessageKind::TimerChange);
        assert_eq!(ours.expire_timer_s, None);
        assert!(!ours.from_me);
    }
}
