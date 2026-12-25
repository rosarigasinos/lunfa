//! Sending texts and replies, and the shared steps every send takes: who to send to,
//! waiting for the queue to drain, and the send itself.

use std::time::Duration;

use lunfa_core::{
    AccountId, BackendError, ChatId, ChatSummary, Message, MessageExtras, MessageId, MessageKind,
    MessageStatus, Quote, Update,
};
use presage::libsignal_service::content::ContentBody;
use presage::libsignal_service::protocol::ServiceId;
use presage::proto::{DataMessage, data_message};
use presage::store::ContentsStore as _;

use crate::convert::{self, Chat, RawQuote, Target, Text};
use crate::live::Handle;
use crate::{PresageBackend, history, mirror, now_ms};

/// How long a send waits for the receive loop to catch up with queued messages.
const SEND_CATCH_UP: Duration = Duration::from_secs(20);

/// The longest quoted text a reply carries, in characters. Signal's apps quote a short
/// preview, not the whole message.
const QUOTE_MAX_CHARS: usize = 400;

/// Where a send goes: the person (or us, for Note to Self) and the chat it belongs to.
pub(crate) struct Recipient {
    pub(crate) to: ServiceId,
    pub(crate) chat: Chat,
}

impl Handle {
    /// The chat's disappearing timer, if on. presage gives every message we send the
    /// same one, so our own copy disappears with it (#38).
    pub(crate) async fn chat_timer(&self, recipient: &Recipient) -> Option<u32> {
        self.store()
            .expire_timer(&recipient.chat.thread(self.me))
            .await
            .ok()
            .flatten()
            .map(|(timer, _)| timer)
            .filter(|t| *t > 0)
    }

    /// Who `chat` sends to. Groups are refused: sending to groups is not built yet.
    pub(crate) fn recipient(&self, chat: &ChatId) -> Result<Recipient, BackendError> {
        match convert::parse_chat(chat) {
            Some(Target::NoteToSelf) => Ok(Recipient {
                to: self.me.into(),
                chat: Chat::NoteToSelf,
            }),
            Some(Target::Direct(person)) if person == ServiceId::from(self.me) => Ok(Recipient {
                to: person,
                chat: Chat::NoteToSelf,
            }),
            Some(Target::Direct(person)) => Ok(Recipient {
                to: person,
                chat: Chat::Direct(person),
            }),
            Some(Target::Group(_)) => Err(BackendError::unsupported(
                "sending to groups on presage is not built yet",
            )),
            None => Err(BackendError::not_found(format!("no chat {chat}"))),
        }
    }

    /// Sends `body` to `to` at `sent_at_ms`, once the queued messages are in. presage
    /// sends the copy our other devices see (the sent sync) itself.
    pub(crate) async fn deliver(
        &self,
        account: &AccountId,
        to: ServiceId,
        body: impl Into<ContentBody>,
        sent_at_ms: u64,
    ) -> Result<(), BackendError> {
        // presage advises sending only after the queued messages are in, so sessions and
        // keys are current. Do not wait forever: the send itself reports a dead network.
        let mut drained = self.drained.clone();
        if tokio::time::timeout(SEND_CATCH_UP, drained.wait_for(|caught_up| *caught_up))
            .await
            .is_err()
        {
            tracing::warn!(%account, "sending before catching up with queued messages");
        }
        // The chat's timer, at its version, as Link & Sync brought it (#38).
        let db = self.app_db.borrow().clone();
        if to != ServiceId::from(self.me)
            && let Some(db) = db
        {
            crate::timers::reconcile(self.store(), &db, to).await;
        }
        let mut sender = self.manager.clone();
        Box::pin(sender.send_message(to, body, sent_at_ms))
            .await
            .map_err(|err| BackendError::new(format!("sending failed: {err}")))?;
        Ok(())
    }
}

impl PresageBackend {
    /// Sends a text ([`lunfa_core::Backend::send_text`]).
    pub(crate) async fn send(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
    ) -> Result<Message, BackendError> {
        let live = self.linked(account).await?;
        let recipient = live.recipient(chat)?;
        let sent_at_ms = now_ms()?;
        let message = DataMessage {
            body: Some(text.to_owned()),
            timestamp: Some(sent_at_ms),
            ..Default::default()
        };
        live.deliver(account, recipient.to, message, sent_at_ms)
            .await?;
        tracing::info!(%account, %chat, "sent a message");
        self.typing_ended(account, chat);
        let timer = live.chat_timer(&recipient).await;
        let message = sent_message(&live, chat, text, sent_at_ms, None, timer)?;
        self.push_chat_row(
            account,
            &live,
            &recipient.chat,
            chat,
            convert::preview(text),
            sent_at_ms,
        )
        .await;
        self.queue_mirror(account, mirror::Job::Sent(message.clone()));
        Ok(message)
    }

    /// Sends a text that replies to `quote` ([`lunfa_core::Backend::send_reply`]). The
    /// quoted message comes from the app database, so replies need it.
    pub(crate) async fn send_reply(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: &MessageId,
    ) -> Result<Message, BackendError> {
        let live = self.linked(account).await?;
        let recipient = live.recipient(chat)?;
        let (raw, quoted) = self.quoted(account, &live, chat, quote).await?;

        let sent_at_ms = now_ms()?;
        let message = DataMessage {
            body: Some(text.to_owned()),
            timestamp: Some(sent_at_ms),
            quote: Some(quote_proto(&raw, &quoted)),
            ..Default::default()
        };
        live.deliver(account, recipient.to, message, sent_at_ms)
            .await?;
        tracing::info!(%account, %chat, "sent a reply");
        self.typing_ended(account, chat);

        let shown = shown_quote(&raw, &quoted);
        let timer = live.chat_timer(&recipient).await;
        let message = sent_message(&live, chat, text, sent_at_ms, Some(shown), timer)?;
        self.push_chat_row(
            account,
            &live,
            &recipient.chat,
            chat,
            convert::preview(text),
            sent_at_ms,
        )
        .await;
        // The mirror saves it with its quote by person, as a reply synced from our phone.
        let saved = Text {
            chat: recipient.chat,
            author: live.me.into(),
            from_me: true,
            body: text.to_owned(),
            sent_at_ms,
            kind: MessageKind::Text,
            quote: Some(raw),
            mentions: Vec::new(),
            attachments: Vec::new(),
            expire_timer_s: timer,
            group_call: None,
            view_once: false,
        };
        // Waits for room: a full queue (during the startup backfill) must not lose it.
        if live.side.send(mirror::Side::Text(saved)).await.is_err() {
            tracing::warn!(%account, "could not hand a sent reply to the app database");
        }
        Ok(message)
    }

    /// The message a reply quotes, from the app database (so replies need it), and how
    /// the reply names it.
    pub(crate) async fn quoted(
        &self,
        account: &AccountId,
        live: &Handle,
        chat: &ChatId,
        quote: &MessageId,
    ) -> Result<(RawQuote, Message), BackendError> {
        let db = self.readable_db(account).ok_or_else(|| {
            BackendError::unsupported("replies need the app database, which is still filling")
        })?;
        let quoted = db
            .message(quote)
            .await
            .map_err(crate::timeline::read_failed)?
            .filter(|m| &m.chat == chat)
            .ok_or_else(|| BackendError::not_found(format!("no message {quote} in {chat}")))?;
        let raw = raw_quote(live, &quoted)?;
        Ok((raw, quoted))
    }

    /// Pushes `chat`'s row after a send: the chat list follows. Never waits here, the
    /// core is the one reading.
    pub(crate) async fn push_chat_row(
        &self,
        account: &AccountId,
        live: &Handle,
        target: &Chat,
        chat: &ChatId,
        preview: String,
        sent_at_ms: u64,
    ) {
        let mut row = ChatSummary {
            id: chat.clone(),
            kind: target.kind(),
            title: history::chat_title(live.manager.store(), target).await,
            last_message_preview: Some(preview),
            last_activity_ms: sent_at_ms,
            unread_count: live.unread(target).await.unwrap_or(0),
            muted_until_ms: None,
            draft: None,
            scroll_anchor: None,
            request: false,
            blocked: false,
            expire_timer_s: None,
            local_only: false,
        };
        live.fill_local(&mut row).await;
        // We just wrote there: not a request, even before the mirror saves our message
        // (#208).
        row.request = false;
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
    }
}

/// A reply's quote as the UI shows it.
pub(crate) fn shown_quote(raw: &RawQuote, quoted: &Message) -> Quote {
    Quote {
        message: Some(quoted.id.clone()),
        from_me: quoted.from_me,
        sender_name: quoted.sender_name.clone(),
        text: raw.text.clone(),
        has_attachments: raw.has_attachments,
    }
}

/// The message we just sent, as the answer carries it.
pub(crate) fn sent_message(
    live: &Handle,
    chat: &ChatId,
    text: &str,
    sent_at_ms: u64,
    quote: Option<Quote>,
    expire_timer_s: Option<u32>,
) -> Result<Message, BackendError> {
    let id = convert::message_id(sent_at_ms, &live.me.into())
        .ok_or_else(|| BackendError::new("could not build the message id (a bug)"))?;
    Ok(Message {
        id,
        chat: chat.clone(),
        from_me: true,
        sender_name: None,
        text: text.to_owned(),
        sent_at_ms,
        status: Some(MessageStatus::Sent),
        attachments: Vec::new(),
        extras: MessageExtras {
            quote,
            expire_timer_s,
            // Ours count from when we sent them.
            expires_at_ms: expire_timer_s.map(|t| sent_at_ms.saturating_add(u64::from(t) * 1000)),
            ..MessageExtras::default()
        },
    })
}

/// How a reply names `quoted`: by its author and sent time, with a short preview of its
/// text. Only messages with an author in their id can be quoted.
fn raw_quote(live: &Handle, quoted: &Message) -> Result<RawQuote, BackendError> {
    let not_quotable = || BackendError::not_allowed("this message can't be replied to");
    if quoted.extras.deleted
        || matches!(
            quoted.extras.kind,
            MessageKind::GroupUpdate | MessageKind::Call
        )
    {
        return Err(not_quotable());
    }
    let author = if quoted.from_me {
        live.me
    } else {
        match convert::message_author(&quoted.id) {
            Some(ServiceId::Aci(aci)) => aci,
            _ => return Err(not_quotable()),
        }
    };
    let sent_at_ms = convert::message_time(&quoted.id).ok_or_else(not_quotable)?;
    Ok(RawQuote {
        sent_at_ms,
        author: Some(author),
        from_me: quoted.from_me,
        text: quoted.text.chars().take(QUOTE_MAX_CHARS).collect(),
        has_attachments: !quoted.attachments.is_empty(),
    })
}

/// The quote as Signal sends it. Attachments are named by type only, with no thumbnail:
/// receivers show "Photo" and fetch nothing.
pub(crate) fn quote_proto(raw: &RawQuote, quoted: &Message) -> data_message::Quote {
    data_message::Quote {
        id: Some(raw.sent_at_ms),
        author_aci: raw.author.map(|aci| aci.service_id_string()),
        text: Some(raw.text.clone()).filter(|t| !t.is_empty()),
        attachments: quoted
            .attachments
            .iter()
            .map(|a| data_message::quote::QuotedAttachment {
                content_type: Some(a.content_type.clone()),
                file_name: a.file_name.clone(),
                thumbnail: None,
            })
            .collect(),
        r#type: Some(data_message::quote::Type::Normal.into()),
        ..Default::default()
    }
}
