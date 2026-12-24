//! Sending texts.

use std::time::Duration;

use lunfa_core::{AccountId, BackendError, ChatId, ChatSummary, Message, MessageStatus, Update};
use presage::libsignal_service::protocol::ServiceId;
use presage::proto::DataMessage;
use presage::store::ContentsStore as _;

use crate::convert::{self, Chat, Target};
use crate::{PresageBackend, history, mirror, now_ms};

/// How long a send waits for the receive loop to catch up with queued messages.
const SEND_CATCH_UP: Duration = Duration::from_secs(20);

impl PresageBackend {
    /// Sends a text ([`lunfa_core::Backend::send_text`]).
    pub(crate) async fn send(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
    ) -> Result<Message, BackendError> {
        let live = self.linked(account).await?;
        let (manager, me, mut drained) = (live.manager.clone(), live.me, live.drained.clone());
        let recipient: ServiceId = match convert::parse_chat(chat) {
            Some(Target::NoteToSelf) => me.into(),
            Some(Target::Direct(person)) => person,
            Some(Target::Group(_)) => {
                return Err(BackendError::unsupported(
                    "sending to groups on presage is not built yet",
                ));
            }
            None => return Err(BackendError::not_found(format!("no chat {chat}"))),
        };
        // presage advises sending only after the queued messages are in, so sessions and
        // keys are current. Do not wait forever: the send itself reports a dead network.
        if tokio::time::timeout(SEND_CATCH_UP, drained.wait_for(|caught_up| *caught_up))
            .await
            .is_err()
        {
            tracing::warn!(%account, "sending before catching up with queued messages");
        }

        let sent_at_ms = now_ms()?;
        let message = DataMessage {
            body: Some(text.to_owned()),
            timestamp: Some(sent_at_ms),
            ..Default::default()
        };
        let mut sender = manager.clone();
        Box::pin(sender.send_message(recipient, message, sent_at_ms))
            .await
            .map_err(|err| BackendError::new(format!("sending failed: {err}")))?;
        tracing::info!(%account, %chat, "sent a message");

        let target = if recipient == ServiceId::from(me) {
            Chat::NoteToSelf
        } else {
            Chat::Direct(recipient)
        };
        // presage gave the message the chat's disappearing timer: the same one here, so
        // our copy disappears too (#38).
        let expire_timer_s = manager
            .store()
            .expire_timer(&target.thread(me))
            .await
            .ok()
            .flatten()
            .map(|(timer, _)| timer)
            .filter(|t| *t > 0);
        let id = convert::message_id(sent_at_ms, &me.into())
            .ok_or_else(|| BackendError::new("could not build the message id (a bug)"))?;
        let message = Message {
            id,
            chat: chat.clone(),
            from_me: true,
            sender_name: None,
            text: text.to_owned(),
            sent_at_ms,
            status: Some(MessageStatus::Sent),
            attachments: Vec::new(),
            extras: lunfa_core::MessageExtras {
                expire_timer_s,
                expires_at_ms: expire_timer_s
                    .map(|t| sent_at_ms.saturating_add(u64::from(t) * 1000)),
                ..lunfa_core::MessageExtras::default()
            },
        };
        let mut row = ChatSummary {
            id: chat.clone(),
            kind: target.kind(),
            title: history::chat_title(manager.store(), &target).await,
            last_message_preview: Some(convert::preview(text)),
            last_activity_ms: sent_at_ms,
            unread_count: live.unread(&target).await.unwrap_or(0),
            muted_until_ms: None,
            draft: None,
            scroll_anchor: None,
        };
        live.fill_local(&mut row).await;
        // The chat list follows; never wait here, the core is the one reading.
        if self
            .updates_tx
            .try_send(Update::ChatUpdated {
                account: account.clone(),
                chat: row,
            })
            .is_err()
        {
            tracing::warn!(%account, "dropped a chat update: the update queue is full");
        }
        self.queue_mirror(account, mirror::Job::Sent(message.clone()));
        Ok(message)
    }
}
