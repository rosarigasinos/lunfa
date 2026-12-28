//! Sending texts and replies, and the shared steps every send takes: who to send to,
//! waiting for the queue to drain, and the send itself.

use std::time::Duration;

use lunfa_core::db::RecipientId;
use lunfa_core::{
    AccountId, BackendError, ChatId, ChatSummary, DeliveryMiss, GroupDelivery, Mention, Message,
    MessageExtras, MessageId, MessageKind, MessageStatus, OutgoingMention, Quote, SendBlocked,
    Update,
};
use presage::libsignal_service::content::ContentBody;
use presage::libsignal_service::groups_v2::Role;
use presage::libsignal_service::prelude::MessageSenderError;
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::libsignal_service::zkgroup::GroupMasterKeyBytes;
use presage::proto::BodyRange;
use presage::proto::body_range::AssociatedValue;
use presage::proto::{DataMessage, data_message};
use presage::store::ContentsStore as _;
use presage_store_sqlite::SqliteStore;

use crate::convert::{self, Chat, RawMention, RawQuote, Target, Text};
use crate::live::Handle;
use crate::{PresageBackend, history, mirror, now_ms};

/// How long a send waits for the receive loop to catch up with queued messages.
const SEND_CATCH_UP: Duration = Duration::from_secs(20);

/// The longest quoted text a reply carries, in characters. Signal's apps quote a short
/// preview, not the whole message.
const QUOTE_MAX_CHARS: usize = 400;

/// The members a group send was for, and whether each got it (#255).
pub(crate) type Reached = Vec<(Aci, bool)>;

/// How far a group message got, as the UI shows it, with the members' names from the
/// store.
pub(crate) async fn delivery(store: &SqliteStore, reached: &Reached) -> GroupDelivery {
    let mut delivery = GroupDelivery {
        sent: 0,
        total: u32::try_from(reached.len()).unwrap_or(u32::MAX),
        failed: Vec::new(),
    };
    for (aci, got) in reached {
        if *got {
            delivery.sent = delivery.sent.saturating_add(1);
            continue;
        }
        let person = ServiceId::from(*aci);
        let Some(recipient) = Chat::Direct(person).id() else {
            continue;
        };
        let name = history::person_name(store, &person)
            .await
            .unwrap_or_else(|| "Unknown".to_owned());
        delivery.failed.push(DeliveryMiss { recipient, name });
    }
    delivery
}

/// The app database's rows for `reached` (#255).
pub(crate) fn delivery_rows(reached: &Reached) -> Vec<(RecipientId, bool)> {
    reached
        .iter()
        .filter_map(|(aci, got)| Some((mirror::recipient_id((*aci).into())?, *got)))
        .collect()
}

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
        match self.group_blocked(key).await {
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
    /// to every member of the group. presage sends the copy our other devices see. For
    /// a group, which members it reached ([`Handle::to_members`]).
    pub(crate) async fn deliver_in(
        &self,
        account: &AccountId,
        chat: &Chat,
        body: impl Into<ContentBody>,
        sent_at_ms: u64,
    ) -> Result<Option<Reached>, BackendError> {
        let key = match chat {
            Chat::NoteToSelf => {
                Box::pin(self.deliver(account, self.me.into(), body, sent_at_ms)).await?;
                return Ok(None);
            }
            Chat::Direct(person) => {
                Box::pin(self.deliver(account, *person, body, sent_at_ms)).await?;
                return Ok(None);
            }
            Chat::Group(key) => *key,
        };
        Box::pin(self.to_members(account, key, body, sent_at_ms, None))
            .await
            .map(Some)
    }

    /// Sends `body` to the group `key`'s members, or only to `only` (a retry, #255),
    /// and says which it reached. Fails only when it reached nobody it was for.
    pub(crate) async fn to_members(
        &self,
        account: &AccountId,
        key: GroupMasterKeyBytes,
        body: impl Into<ContentBody>,
        sent_at_ms: u64,
        only: Option<&[Aci]>,
    ) -> Result<Reached, BackendError> {
        self.catch_up(account).await;
        // Who it goes to, for the safety number check: the members, or the retry's few.
        let people: Vec<Aci> = match only {
            Some(only) => only.to_vec(),
            None => match self.store().group(key).await {
                Ok(Some(group)) => group.members.iter().map(|m| m.aci).collect(),
                Ok(None) => Vec::new(),
                Err(error) => {
                    tracing::warn!(%account, %error, "could not read a group's members");
                    Vec::new()
                }
            },
        };
        Box::pin(self.check_trust(account, people.iter().copied())).await?;
        let mut sender = self.manager.clone();
        let turn = self.encrypt_turn().await;
        let report =
            Box::pin(sender.send_message_to_group_members(&key, body, sent_at_ms, only)).await;
        drop(turn);
        let report = report.map_err(|err| crate::outbox::sent_error(&err))?;
        Box::pin(self.recheck_trust(account, people.iter().copied())).await;
        let mut reached = Vec::with_capacity(report.results.len());
        let mut first_error = None;
        for (aci, result) in report.results {
            match result {
                Ok(()) => reached.push((aci, true)),
                // Their account is gone: nobody to reach (as presage and Signal do).
                Err(MessageSenderError::NotFound { .. }) => {}
                Err(error) => {
                    // Never the library's text: it names the member's service id.
                    let why = crate::outbox::sender_error(&error);
                    tracing::warn!(%account, error = %why, "a group member didn't get our message");
                    first_error.get_or_insert(error);
                    reached.push((aci, false));
                }
            }
        }
        if let Some(error) = first_error
            && !reached.iter().any(|(_, got)| *got)
        {
            // As in deliver: a changed safety number is the reason to give.
            Box::pin(self.check_trust(account, people.iter().copied())).await?;
            return Err(crate::outbox::sender_error(&error));
        }
        Ok(reached)
    }

    /// Why the group `key` takes no messages from us, if so ([`send_blocked`]), with
    /// `announcements_only` as the app database last kept it.
    pub(crate) async fn group_blocked(&self, key: GroupMasterKeyBytes) -> Option<SendBlocked> {
        let db = self.app_db.borrow().clone();
        let announcements_only = match (db, Chat::Group(key).id()) {
            (Some(db), Some(chat)) => db.announcements_only(&chat).await.unwrap_or_else(|err| {
                tracing::warn!(error = %err, "could not read whether only admins send");
                None
            }),
            _ => None,
        };
        send_blocked(
            self.store(),
            self.me,
            key,
            announcements_only.unwrap_or(false),
        )
        .await
    }

    /// Waits a while for the receive loop to bring in queued messages.
    pub(crate) async fn catch_up(&self, account: &AccountId) {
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

    /// Who `chat` sends to, for what goes to one person or ourselves: typing, timers,
    /// requests. Groups are refused here; messages and their changes go through
    /// [`Handle::text_chat`].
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
            Some(Target::Group(_)) => {
                Err(BackendError::unsupported("this can't go to a group yet"))
            }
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
        // Held while the safety number with them changed (crate::identity). Our own
        // devices are ours: never held.
        let person = match to {
            ServiceId::Aci(person) if person != self.me => Some(person),
            _ => None,
        };
        Box::pin(self.check_trust(account, person)).await?;
        let mut sender = self.manager.clone();
        let turn = self.encrypt_turn().await;
        let sent = Box::pin(sender.send_message(to, body, sent_at_ms)).await;
        drop(turn);
        let sent = sent.map_err(|err| crate::outbox::sent_error(&err));
        Box::pin(self.recheck_trust(account, person)).await;
        if sent.is_err() {
            // A key that changed during the send stopped it before it was encrypted
            // (crate::identity): say whose safety number changed, not just "failed".
            Box::pin(self.check_trust(account, person)).await?;
        }
        sent.map(|_| ())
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

/// Why the group `key` takes no messages from `me` (#255), from presage's store: we left
/// it, were removed, or are only invited; or only admins may send
/// (`announcements_only`, which the app database keeps: [`crate::groups`]) and we aren't
/// one. `None` for a group not in the store: the send fetches it, and the server refuses
/// it if we aren't a member.
pub(crate) async fn send_blocked(
    store: &SqliteStore,
    me: Aci,
    key: GroupMasterKeyBytes,
    announcements_only: bool,
) -> Option<SendBlocked> {
    if store.is_group_left(key).await.unwrap_or(false) {
        return Some(SendBlocked::NotMember);
    }
    match store.group(key).await {
        Ok(Some(group)) => {
            let us = group.members.iter().find(|m| m.aci == me);
            match us {
                None => Some(SendBlocked::NotMember),
                Some(us) if announcements_only && us.role != Role::Administrator => {
                    Some(SendBlocked::AdminsOnly)
                }
                Some(_) => None,
            }
        }
        Ok(None) => None,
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
        mentions: &[OutgoingMention],
    ) -> Result<Message, BackendError> {
        let at = self.stamp_for(account, chat, text, None)?;
        Box::pin(self.send_at(account, chat, text, None, mentions, at)).await
    }

    /// Keeps a text as it's asked for ([`lunfa_core::Backend::hold_text`]): saved
    /// `sending` (crate::outbox), at the time its send then takes. Nothing is kept if it
    /// can't be read now; its send says why.
    pub(crate) async fn hold(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
        mentions: &[OutgoingMention],
    ) {
        let Ok(live) = self.linked(account).await else {
            return;
        };
        let Ok(to) = live.text_chat(chat).await else {
            return;
        };
        let Ok(tagged) = tagged(&live, &to, mentions).await else {
            return;
        };
        let raw = match quote {
            Some(quote) => match self.quoted(account, &live, chat, quote).await {
                Ok((raw, _)) => Some(raw),
                Err(_) => return,
            },
            None => None,
        };
        let Ok(at) = self.stamp() else {
            return;
        };
        let text_row = Text {
            chat: to,
            author: live.me.into(),
            from_me: true,
            body: text.to_owned(),
            sent_at_ms: at,
            kind: MessageKind::Text,
            quote: raw,
            mentions: tagged.raw,
            attachments: Vec::new(),
            expire_timer_s: live.chat_timer(&to).await,
            view_once: false,
            group_call: None,
        };
        crate::outbox::save(&live, account, &text_row).await;
        self.held.borrow_mut().push(crate::outbox::Held {
            account: account.clone(),
            chat: chat.clone(),
            text: text.to_owned(),
            quote: quote.cloned(),
            files: false,
            at,
        });
    }

    /// The time a send of this text goes at: the one it was kept with ([`Self::hold`]),
    /// the oldest first for the same words, or a new one.
    pub(crate) fn stamp_for(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
    ) -> Result<u64, BackendError> {
        match self.take_held(account, chat, text, quote, false) {
            Some(at) => Ok(at),
            None => self.stamp(),
        }
    }

    /// The time a kept send ([`Self::hold`], [`Self::hold_files`]) was kept with, the
    /// oldest first for the same words; it is kept no more.
    pub(crate) fn take_held(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
        files: bool,
    ) -> Option<u64> {
        let mut held = self.held.borrow_mut();
        let at = held.iter().position(|h| {
            &h.account == account
                && &h.chat == chat
                && h.text == text
                && h.quote.as_ref() == quote
                && h.files == files
        })?;
        Some(held.remove(at).at)
    }

    /// Keeps files as they're asked for ([`lunfa_core::Backend::hold_files`]): saved
    /// `sending` with their caption and what is known of them, at the time their send
    /// then takes.
    pub(crate) async fn hold_files(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        files: &[lunfa_core::HeldFile],
        quote: Option<&MessageId>,
    ) {
        let Ok(live) = self.linked(account).await else {
            return;
        };
        let Ok(to) = live.text_chat(chat).await else {
            return;
        };
        let raw = match quote {
            Some(quote) => match self.quoted(account, &live, chat, quote).await {
                Ok((raw, _)) => Some(raw),
                Err(_) => return,
            },
            None => None,
        };
        let Ok(at) = self.stamp() else {
            return;
        };
        let attachments = files
            .iter()
            .map(|file| {
                // As Signal: pictures, videos and voice notes carry no file name (#61).
                let is_media = ["image/", "video/", "audio/"]
                    .iter()
                    .any(|p| file.content_type.starts_with(p));
                crate::convert::RawAttachment {
                    content_type: file.content_type.clone(),
                    size_bytes: file.size_bytes,
                    width: None,
                    height: None,
                    blurhash: None,
                    file_name: (!is_media).then(|| file.file_name.clone()),
                    voice_note: file.voice_note,
                    gif: false,
                    pointer: Vec::new(),
                }
            })
            .collect();
        let row = Text {
            chat: to,
            author: live.me.into(),
            from_me: true,
            body: text.to_owned(),
            sent_at_ms: at,
            kind: MessageKind::Text,
            quote: raw,
            mentions: Vec::new(),
            attachments,
            expire_timer_s: live.chat_timer(&to).await,
            view_once: false,
            group_call: None,
        };
        crate::outbox::save(&live, account, &row).await;
        self.held.borrow_mut().push(crate::outbox::Held {
            account: account.clone(),
            chat: chat.clone(),
            text: text.to_owned(),
            quote: quote.cloned(),
            files: true,
            at,
        });
    }

    /// Kept files whose send was refused before it began
    /// ([`lunfa_core::Backend::unhold_files`]): they failed.
    pub(crate) async fn unhold_files(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
    ) {
        let Some(at) = self.take_held(account, chat, text, quote, true) else {
            return;
        };
        let Ok(live) = self.linked(account).await else {
            return;
        };
        if let Some(id) = convert::message_id(at, &live.me.into()) {
            crate::outbox::failed(&live, account, &id).await;
        }
    }

    /// Now, or just after the last time a text of ours took: never the same twice.
    pub(crate) fn stamp(&self) -> Result<u64, BackendError> {
        let at = now_ms()?.max(self.last_stamp.get().saturating_add(1));
        self.last_stamp.set(at);
        Ok(at)
    }

    /// Sends a text, maybe a reply to `quote`, at `sent_at_ms`: now, or a failed text's own
    /// time when it's sent again, so the recipient's apps read it as the same message.
    /// It's saved `sending` first (crate::outbox), and `failed` if the send fails.
    pub(crate) async fn send_at(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
        mentions: &[OutgoingMention],
        sent_at_ms: u64,
    ) -> Result<Message, BackendError> {
        let live = self.linked(account).await?;
        let to = live.text_chat(chat).await?;
        let tagged = tagged(&live, &to, mentions).await?;
        let quoted = match quote {
            Some(quote) => Some(self.quoted(account, &live, chat, quote).await?),
            None => None,
        };
        let saved = |expire_timer_s| Text {
            chat: to,
            author: live.me.into(),
            from_me: true,
            body: text.to_owned(),
            sent_at_ms,
            kind: MessageKind::Text,
            quote: quoted.as_ref().map(|(raw, _)| raw.clone()),
            mentions: tagged.raw.clone(),
            attachments: Vec::new(),
            expire_timer_s,
            view_once: false,
            group_call: None,
        };
        crate::outbox::save(&live, account, &saved(live.chat_timer(&to).await)).await;
        let message = DataMessage {
            body: Some(text.to_owned()),
            timestamp: Some(sent_at_ms),
            quote: quoted
                .as_ref()
                .map(|(raw, quoted)| quote_proto(raw, quoted)),
            body_ranges: tagged.ranges.clone(),
            ..Default::default()
        };
        let reached = match Box::pin(live.deliver_in(account, &to, message, sent_at_ms)).await {
            Ok(reached) => reached,
            Err(error) => {
                if let Some(id) = convert::message_id(sent_at_ms, &live.me.into()) {
                    crate::outbox::failed(&live, account, &id).await;
                }
                return Err(error);
            }
        };
        if let Some(id) = convert::message_id(sent_at_ms, &live.me.into()) {
            crate::outbox::went_out(&live, account, &id).await;
        }
        tracing::info!(%account, %chat, reply = quoted.is_some(), "sent a message");
        self.typing_ended(account, chat);
        let timer = live.chat_timer(&to).await;
        let shown = quoted
            .as_ref()
            .map(|(raw, quoted)| shown_quote(raw, quoted));
        let mut message = sent_message(&live, chat, text, sent_at_ms, shown, timer)?;
        message.extras.mentions.clone_from(&tagged.shown);
        if let Some(reached) = &reached {
            message.extras.group_delivery = Some(delivery(live.store(), reached).await);
        }
        self.push_chat_row(
            account,
            &live,
            &to,
            chat,
            convert::preview(&lunfa_core::chat::with_mention_names(text, &tagged.shown)),
            sent_at_ms,
        )
        .await;
        match reached {
            // Through the side queue, so its delivery rows follow it (#255).
            Some(reached) => hand_over(&live, account, saved(timer), &message.id, &reached).await,
            // A reply: the mirror saves it with its quote by person, as a reply synced from
            // our phone. Waits for room: a full queue (during the startup backfill) must
            // not lose it.
            None if quoted.is_some() => {
                if live
                    .side
                    .send(mirror::Side::Text(saved(timer)))
                    .await
                    .is_err()
                {
                    tracing::warn!(%account, "could not hand a sent reply to the app database");
                }
            }
            None => self.queue_mirror(account, mirror::Job::Sent(message.clone())),
        }
        Ok(message)
    }

    /// Sends our message `id` again ([`lunfa_core::Backend::retry_send`]): a text whose
    /// send failed, whole and at its own time (crate::outbox), or a group message to the
    /// members it missed.
    pub(crate) async fn retry(
        &self,
        account: &AccountId,
        chat: &ChatId,
        id: &MessageId,
    ) -> Result<Message, BackendError> {
        let stored = match self.readable_db(account) {
            Some(db) => db
                .message(id)
                .await
                .map_err(crate::timeline::read_failed)?
                .filter(|m| &m.chat == chat),
            None => None,
        };
        match stored {
            Some(stored) if stored.from_me && stored.status == Some(MessageStatus::Failed) => {
                Box::pin(self.resend(account, chat, &stored)).await
            }
            _ => Box::pin(self.retry_group_send(account, chat, id)).await,
        }
    }

    /// Sends our failed text `stored` again, at its own time.
    async fn resend(
        &self,
        account: &AccountId,
        chat: &ChatId,
        stored: &Message,
    ) -> Result<Message, BackendError> {
        if !stored.attachments.is_empty() {
            return Err(BackendError::not_allowed(
                "files can't be sent again yet: send them anew",
            ));
        }
        if stored.extras.deleted || stored.extras.view_once {
            return Err(BackendError::not_allowed(
                "this message can't be sent again",
            ));
        }
        let mentions = stored
            .extras
            .mentions
            .iter()
            .map(|m| {
                Some(OutgoingMention {
                    start: m.start,
                    length: m.length,
                    recipient: m.recipient.clone()?,
                })
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| BackendError::not_allowed("someone it mentions is unknown now"))?;
        let quote = stored
            .extras
            .quote
            .as_ref()
            .and_then(|q| q.message.as_ref());
        let message = Box::pin(self.send_at(
            account,
            chat,
            &stored.text,
            quote,
            &mentions,
            stored.sent_at_ms,
        ))
        .await?;
        tracing::info!(%account, %chat, "sent a failed message again");
        Ok(message)
    }

    /// Sends our group message again to the members it missed
    /// ([`lunfa_core::Backend::retry_send`], #255): the same message from presage's store,
    /// at the same time, to them alone.
    pub(crate) async fn retry_group_send(
        &self,
        account: &AccountId,
        chat: &ChatId,
        id: &MessageId,
    ) -> Result<Message, BackendError> {
        let live = self.linked(account).await?;
        let db = live
            .app_db
            .borrow()
            .clone()
            .ok_or_else(|| BackendError::unsupported("retrying needs the app database"))?;
        let Chat::Group(key) = live.text_chat(chat).await? else {
            return Err(BackendError::not_allowed(
                "only group messages miss members",
            ));
        };
        let stored = db
            .message(id)
            .await
            .map_err(crate::timeline::read_failed)?
            .filter(|m| &m.chat == chat)
            .ok_or_else(|| BackendError::not_found(format!("no message {id} in {chat}")))?;
        let missed: Vec<Aci> = stored
            .extras
            .group_delivery
            .iter()
            .flat_map(|d| &d.failed)
            .filter_map(|miss| match convert::parse_chat(&miss.recipient) {
                Some(Target::Direct(ServiceId::Aci(aci))) => Some(aci),
                _ => None,
            })
            .collect();
        if !stored.from_me || missed.is_empty() {
            return Err(BackendError::not_allowed("this message didn't miss anyone"));
        }
        // presage's store keeps a message deleted for everyone: never send it again.
        if stored.extras.deleted {
            return Err(BackendError::not_allowed(
                "a deleted message can't be sent again",
            ));
        }
        // presage's store keeps the text as first sent, not the edit: a retry would send
        // the words the edit replaced.
        if stored.extras.edited_at_ms.is_some() {
            return Err(BackendError::not_allowed(
                "an edited message can't be sent again",
            ));
        }
        // We keep no copy of view-once media once it's sent (#38).
        if stored.extras.view_once {
            return Err(BackendError::not_allowed(
                "view-once media can't be sent again",
            ));
        }
        let sent = live
            .store()
            .message(&Chat::Group(key).thread(live.me), stored.sent_at_ms)
            .await
            .map_err(|err| BackendError::new(format!("could not read presage's store: {err}")))?
            .ok_or_else(|| BackendError::not_found("presage's store no longer has this message"))?;
        let reached =
            Box::pin(live.to_members(account, key, sent.body, stored.sent_at_ms, Some(&missed)))
                .await?;
        tracing::info!(%account, %chat, "sent a group message again to members it missed");
        db.set_group_delivery(id, &delivery_rows(&reached))
            .await
            .map_err(crate::mirror::db_failed)?;
        let message = db
            .message(id)
            .await
            .map_err(crate::timeline::read_failed)?
            .ok_or_else(|| BackendError::not_found(format!("no message {id}")))?;
        if self
            .updates_tx
            .try_send(Update::MessageUpdated {
                account: account.clone(),
                message: message.clone(),
            })
            .is_err()
        {
            tracing::warn!(%account, "dropped a message update: the update queue is full");
        }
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
        mentions: &[OutgoingMention],
    ) -> Result<Message, BackendError> {
        let at = self.stamp_for(account, chat, text, Some(quote))?;
        Box::pin(self.send_at(account, chat, text, Some(quote), mentions, at)).await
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

/// Hands our group message and who it reached to the mirror, in that order (#255).
async fn hand_over(
    live: &Handle,
    account: &AccountId,
    text: Text,
    id: &MessageId,
    reached: &Reached,
) {
    // Waits for room: a full queue (during the startup backfill) must not lose them.
    if live.side.send(mirror::Side::Text(text)).await.is_err()
        || live
            .side
            .send(mirror::Side::GroupDelivery(
                id.clone(),
                delivery_rows(reached),
            ))
            .await
            .is_err()
    {
        tracing::warn!(%account, "could not hand a group message to the app database");
    }
}

/// A text's @mentions three ways (#255): for the wire, for the app database (by
/// person), and for the answer (by name).
pub(crate) struct Tagged {
    pub(crate) ranges: Vec<BodyRange>,
    pub(crate) raw: Vec<RawMention>,
    pub(crate) shown: Vec<Mention>,
}

/// Reads `mentions` for a text in `chat`. Only groups take them, as in Signal.
pub(crate) async fn tagged(
    live: &Handle,
    chat: &Chat,
    mentions: &[OutgoingMention],
) -> Result<Tagged, BackendError> {
    let mut tagged = Tagged {
        ranges: Vec::with_capacity(mentions.len()),
        raw: Vec::with_capacity(mentions.len()),
        shown: Vec::with_capacity(mentions.len()),
    };
    if mentions.is_empty() {
        return Ok(tagged);
    }
    let Chat::Group(key) = chat else {
        return Err(BackendError::not_allowed("mentions only work in groups"));
    };
    // A mention names the person to everyone in the group: only members can be named.
    let members: Vec<Aci> = live
        .store()
        .group(*key)
        .await
        .map_err(|err| BackendError::new(format!("could not read presage's store: {err}")))?
        .map(|group| group.members.iter().map(|m| m.aci).collect())
        .unwrap_or_default();
    for mention in mentions {
        let Some(Target::Direct(ServiceId::Aci(who))) = convert::parse_chat(&mention.recipient)
        else {
            return Err(BackendError::not_found(format!(
                "no person {} to mention",
                mention.recipient
            )));
        };
        if !members.contains(&who) {
            return Err(BackendError::not_allowed(format!(
                "{} isn't in this group",
                mention.recipient
            )));
        }
        let is_me = who == live.me;
        tagged.ranges.push(BodyRange {
            start: Some(mention.start),
            length: Some(mention.length),
            associated_value: Some(AssociatedValue::MentionAci(who.service_id_string())),
        });
        tagged.raw.push(RawMention {
            start: mention.start,
            length: mention.length,
            who,
            is_me,
        });
        let name = if is_me {
            "You".to_owned()
        } else {
            history::person_name(live.store(), &who.into())
                .await
                .unwrap_or_else(|| "Unknown".to_owned())
        };
        tagged.shown.push(Mention {
            start: mention.start,
            length: mention.length,
            name,
            is_me,
            recipient: Some(mention.recipient.clone()),
        });
    }
    Ok(tagged)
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

        assert_eq!(send_blocked(&store, aci(ME), ours, false).await, None);
        assert_eq!(
            send_blocked(&store, aci(ME), theirs, false).await,
            Some(SendBlocked::NotMember),
            "removed, or only invited"
        );
        assert_eq!(
            send_blocked(&store, aci(ME), left, false).await,
            Some(SendBlocked::NotMember)
        );
        assert_eq!(
            send_blocked(&store, aci(ME), unknown, false).await,
            None,
            "the send fetches a group it doesn't know"
        );

        // Only admins may send: we're a plain member.
        assert_eq!(
            send_blocked(&store, aci(ME), ours, true).await,
            Some(SendBlocked::AdminsOnly)
        );
        let mut admin = group(&[ME, THEM]);
        if let Some(us) = admin.members.first_mut() {
            us.role = Role::Administrator;
        }
        store.save_group(ours, admin).await.unwrap();
        assert_eq!(send_blocked(&store, aci(ME), ours, true).await, None);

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
