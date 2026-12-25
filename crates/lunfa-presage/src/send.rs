//! Sending texts and replies, and the shared steps every send takes: who to send to,
//! waiting for the queue to drain, and the send itself.

use std::time::Duration;

use lunfa_core::{
    AccountId, BackendError, ChatId, ChatSummary, Message, MessageExtras, MessageId, MessageKind,
    MessageStatus, Quote, SendBlocked, Update,
};
use presage::libsignal_service::content::ContentBody;
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::libsignal_service::zkgroup::GroupMasterKeyBytes;
use presage::proto::{DataMessage, data_message};
use presage::store::ContentsStore as _;
use presage_store_sqlite::SqliteStore;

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
    pub(crate) async fn chat_timer(&self, chat: &Chat) -> Option<u32> {
        self.store()
            .expire_timer(&chat.thread(self.me))
            .await
            .ok()
            .flatten()
            .map(|(timer, _)| timer)
            .filter(|t| *t > 0)
    }

    /// The chat a text or a reply goes to: a person, Note to Self, or a group we may
    /// write in (#255). A group we aren't a member of is refused with `not_allowed`.
    pub(crate) async fn text_chat(&self, chat: &ChatId) -> Result<Chat, BackendError> {
        let Some(Target::Group(id)) = convert::parse_chat(chat) else {
            return Ok(self.recipient(chat)?.chat);
        };
        let key = group_key(self.store(), id)
            .await
            .ok_or_else(|| BackendError::not_found(format!("no group {chat}")))?;
        match send_blocked(self.store(), self.me, key).await {
            Some(SendBlocked::NotMember) => Err(BackendError::not_allowed(
                "you're not a member of this group",
            )),
            Some(SendBlocked::AdminsOnly) => Err(BackendError::not_allowed(
                "only admins can send messages to this group",
            )),
            None => Ok(Chat::Group(key)),
        }
    }

    /// Sends `body` in `chat` ([`Handle::text_chat`]) at `sent_at_ms`: to the person, or
    /// to every member of the group. presage sends the copy our other devices see.
    pub(crate) async fn deliver_in(
        &self,
        account: &AccountId,
        chat: &Chat,
        body: impl Into<ContentBody>,
        sent_at_ms: u64,
    ) -> Result<(), BackendError> {
        let key = match chat {
            Chat::NoteToSelf => {
                return self
                    .deliver(account, self.me.into(), body, sent_at_ms)
                    .await;
            }
            Chat::Direct(person) => {
                return Box::pin(self.deliver(account, *person, body, sent_at_ms)).await;
            }
            Chat::Group(key) => *key,
        };
        self.catch_up(account).await;
        let mut sender = self.manager.clone();
        // presage sends to every member and reports the first failure, except for
        // members whose account is gone (#255). Per-member results need a patch.
        Box::pin(sender.send_message_to_group(&key, body, sent_at_ms))
            .await
            .map_err(|err| BackendError::new(format!("sending failed: {err}")))?;
        Ok(())
    }

    /// Waits a while for the receive loop to bring in queued messages.
    async fn catch_up(&self, account: &AccountId) {
        // presage advises sending only after the queued messages are in, so sessions and
        // keys are current. Do not wait forever: the send itself reports a dead network.
        let mut drained = self.drained.clone();
        if tokio::time::timeout(SEND_CATCH_UP, drained.wait_for(|caught_up| *caught_up))
            .await
            .is_err()
        {
            tracing::warn!(%account, "sending before catching up with queued messages");
        }
    }

    /// Who `chat` sends to. Groups are refused here: only texts and replies go to groups
    /// yet ([`Handle::text_chat`]).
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
                "only texts and replies can go to groups yet",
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
        self.catch_up(account).await;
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

/// The master key of the stored group whose public identifier is `id`.
pub(crate) async fn group_key(store: &SqliteStore, id: [u8; 32]) -> Option<GroupMasterKeyBytes> {
    let groups = match store.groups().await {
        Ok(groups) => groups,
        Err(error) => {
            tracing::warn!(%error, "could not read the groups from the store");
            return None;
        }
    };
    groups
        .filter_map(Result::ok)
        .map(|(key, _)| key)
        .find(|key| convert::group_identifier(*key) == id)
}

/// Why the group `key` takes no messages from `me`, from presage's store (#255): we left
/// it, were removed, or are only invited. `None` for a group not in the store: the send
/// fetches it, and the server refuses it if we aren't a member.
///
/// Admins-only groups aren't found yet: presage doesn't keep `announcements_only`.
pub(crate) async fn send_blocked(
    store: &SqliteStore,
    me: Aci,
    key: GroupMasterKeyBytes,
) -> Option<SendBlocked> {
    if store.is_group_left(key).await.unwrap_or(false) {
        return Some(SendBlocked::NotMember);
    }
    match store.group(key).await {
        Ok(Some(group)) if !group.is_member(&me) => Some(SendBlocked::NotMember),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(%error, "could not read a group from the store");
            None
        }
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
        let to = live.text_chat(chat).await?;
        let sent_at_ms = now_ms()?;
        let message = DataMessage {
            body: Some(text.to_owned()),
            timestamp: Some(sent_at_ms),
            ..Default::default()
        };
        Box::pin(live.deliver_in(account, &to, message, sent_at_ms)).await?;
        tracing::info!(%account, %chat, "sent a message");
        self.typing_ended(account, chat);
        let timer = live.chat_timer(&to).await;
        let message = sent_message(&live, chat, text, sent_at_ms, None, timer)?;
        self.push_chat_row(
            account,
            &live,
            &to,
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
        let to = live.text_chat(chat).await?;
        let (raw, quoted) = self.quoted(account, &live, chat, quote).await?;

        let sent_at_ms = now_ms()?;
        let message = DataMessage {
            body: Some(text.to_owned()),
            timestamp: Some(sent_at_ms),
            quote: Some(quote_proto(&raw, &quoted)),
            ..Default::default()
        };
        Box::pin(live.deliver_in(account, &to, message, sent_at_ms)).await?;
        tracing::info!(%account, %chat, "sent a reply");
        self.typing_ended(account, chat);

        let shown = shown_quote(&raw, &quoted);
        let timer = live.chat_timer(&to).await;
        let message = sent_message(&live, chat, text, sent_at_ms, Some(shown), timer)?;
        self.push_chat_row(
            account,
            &live,
            &to,
            chat,
            convert::preview(text),
            sent_at_ms,
        )
        .await;
        // The mirror saves it with its quote by person, as a reply synced from our phone.
        let saved = Text {
            chat: to,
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
            send_blocked: None,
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

#[cfg(test)]
mod tests {
    use lunfa_core::SendBlocked;
    use presage::libsignal_service::groups_v2::Role;
    use presage::libsignal_service::prelude::ProfileKey;
    use presage::model::groups::{Group, Member};
    use presage::store::ContentsStore as _;

    use super::{group_key, send_blocked};
    use crate::PresageBackend;
    use crate::convert::tests::{ME, THEM, aci};
    use crate::convert::{self, Chat};

    fn group(members: &[&str]) -> Group {
        Group {
            title: "Asado".into(),
            avatar: String::new(),
            disappearing_messages_timer: None,
            access_control: None,
            revision: 1,
            members: members
                .iter()
                .map(|who| Member {
                    aci: aci(who),
                    role: Role::Default,
                    profile_key: ProfileKey::create([1; 32]),
                    joined_at_revision: 0,
                    label: None,
                    label_emoji: None,
                })
                .collect(),
            pending_members: vec![],
            requesting_members: vec![],
            invite_link_password: vec![],
            description: None,
        }
    }

    #[tokio::test]
    async fn we_may_write_only_in_groups_we_are_a_member_of() {
        let dir = tempfile::tempdir().unwrap();
        let store = PresageBackend::open_store(&dir.path().join("presage.sqlite"))
            .await
            .unwrap();
        let (ours, theirs, left, unknown) = ([1; 32], [2; 32], [3; 32], [4; 32]);
        store.save_group(ours, group(&[ME, THEM])).await.unwrap();
        store.save_group(theirs, group(&[THEM])).await.unwrap();
        store.mark_group_left(left).await.unwrap();

        assert_eq!(send_blocked(&store, aci(ME), ours).await, None);
        assert_eq!(
            send_blocked(&store, aci(ME), theirs).await,
            Some(SendBlocked::NotMember),
            "removed, or only invited"
        );
        assert_eq!(
            send_blocked(&store, aci(ME), left).await,
            Some(SendBlocked::NotMember)
        );
        assert_eq!(
            send_blocked(&store, aci(ME), unknown).await,
            None,
            "the send fetches a group it doesn't know"
        );

        // A chat id names a group by its public identifier: the key is found from it.
        let Some(convert::Target::Group(id)) = Chat::Group(ours)
            .id()
            .as_ref()
            .and_then(convert::parse_chat)
        else {
            panic!("a group chat id");
        };
        assert_eq!(group_key(&store, id).await, Some(ours));
        assert_eq!(group_key(&store, [9; 32]).await, None);
        presage::store::Store::close(&store).await.unwrap();
    }
}
