//! Setting a chat's disappearing-message timer (#38), as Signal does: a data message
//! with the `EXPIRATION_TIMER_UPDATE` flag and the new timer (0 for off). presage gives
//! it the next timer version and keeps the chat's timer in its store, which every later
//! send reads. Our other devices get it as a sent sync. The timeline gets a
//! [`MessageKind::TimerChange`] notice, and the app database the chat's new timer.
//!
//! A group's timer is a group change instead ([`PresageBackend::send_group_timer`]): the
//! group server signs it, and the members get it with the message.
//!
//! presage gives each message we send the chat's timer from its store, at the version
//! it keeps there. Its store learns timers only from live messages, while Link & Sync
//! brings each chat's timer and version into the app database. [`reconcile`] carries
//! the newer of the two each way, before every send and whenever the mirror saves a
//! chat, so our first sends after linking keep the chat's timer at its version: a lower
//! version would be ignored by the other side, and the message would never disappear
//! there. It never makes up a new version: that would tell the other person we changed
//! the timer.

use lunfa_core::db::AppDb;
use lunfa_core::{
    AccountId, BackendError, ChatId, Message, MessageExtras, MessageKind, MessageStatus,
};
use presage::libsignal_service::protocol::ServiceId;
use presage::proto::DataMessage;
use presage::store::{ContentsStore as _, Thread};
use presage_store_sqlite::SqliteStore;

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
        if let Some(convert::Target::Group(id)) = convert::parse_chat(chat) {
            return self
                .send_group_timer(account, &live, chat, id, seconds)
                .await;
        }
        let recipient = live.recipient(chat)?;
        if !matches!(recipient.chat, Chat::Direct(_)) {
            return Err(BackendError::unsupported("Note to Self takes no timer"));
        }
        let sent_at_ms = now_ms()?;
        let message = timer_message(seconds, sent_at_ms);
        live.deliver(account, recipient.to, message, sent_at_ms)
            .await?;
        tracing::info!(%account, on = seconds.is_some(), "set a chat's timer");
        let notice = notice(&live, chat, seconds, sent_at_ms)?;
        if let Some(db) = live.app_db.borrow().clone()
            && let Chat::Direct(person) = recipient.chat
        {
            // presage moved the timer to its next version as it sent: take both.
            reconcile(live.store(), &db, person).await;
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

impl PresageBackend {
    /// A group's timer: a group change, which the group server refuses unless the
    /// account may make it (an admin, or any member when the group lets members change
    /// its settings). presage saves the group's new state, so every later send in the
    /// group carries the new timer.
    async fn send_group_timer(
        &self,
        account: &AccountId,
        live: &crate::Handle,
        chat: &ChatId,
        id: [u8; 32],
        seconds: Option<u32>,
    ) -> Result<(), BackendError> {
        let key = crate::send::group_key(live.store(), id)
            .await
            .ok_or_else(|| BackendError::not_found(format!("no group {chat}")))?;
        if matches!(
            live.group_blocked(key).await,
            Some(lunfa_core::SendBlocked::NotMember)
        ) {
            return Err(BackendError::not_allowed(
                "you're not a member of this group",
            ));
        }
        live.catch_up(account).await;
        let sent_at_ms = now_ms()?;
        let mut manager = live.manager.clone();
        Box::pin(manager.set_group_disappearing_timer(&key, seconds.unwrap_or(0), sent_at_ms))
            .await
            .map_err(group_change_failed)?;
        tracing::info!(%account, on = seconds.is_some(), "set a group's timer");
        let notice = notice(live, chat, seconds, sent_at_ms)?;
        if let Some(db) = live.app_db.borrow().clone() {
            // Versions only order a 1:1 chat's timers; a group's follow its revisions,
            // which presage's store keeps. One more, so the row reads as changed.
            let version = match db.chat_timer(chat).await {
                Ok(Some((_, version))) => version.saturating_add(1),
                _ => 1,
            };
            if let Err(err) = db.set_chat_timer(chat, seconds, version).await {
                tracing::warn!(error = %err, "could not save a group's timer");
            }
        }
        self.push(lunfa_core::Update::MessageAdded {
            account: account.clone(),
            message: notice.clone(),
        });
        self.push_chat_row(
            account,
            live,
            &Chat::Group(key),
            chat,
            lunfa_core::chat::timer_summary(seconds),
            sent_at_ms,
        )
        .await;
        self.queue_mirror(account, mirror::Job::Sent(notice));
        Ok(())
    }
}

/// What a refused group change tells the user.
fn group_change_failed(
    err: presage::Error<presage_store_sqlite::SqliteStoreError>,
) -> BackendError {
    use presage::libsignal_service::prelude::ServiceError;
    match err {
        // The group server answers 401 or 403 for a change the account may not make.
        presage::Error::ServiceError(ServiceError::Unauthorized) => BackendError::not_allowed(
            "only the group's admins can change its disappearing-message timer",
        ),
        other => BackendError::new(format!("changing the group's timer failed: {other}")),
    }
}

/// Carries the 1:1 chat's timer with `person` between presage's store and the app
/// database, whichever has the newer version, and returns it (`None` when off).
///
/// On a tie the app database's wins when presage's says off: presage gives the
/// contacts it makes from the Storage Service version 2 with no timer, a version it
/// made up, while ours came from the phone. Failures are logged: the timer stays as each
/// side had it.
pub(crate) async fn reconcile(store: &SqliteStore, db: &AppDb, person: ServiceId) -> Option<u32> {
    let thread = Thread::Contact(person);
    let ours = store.expire_timer(&thread).await.ok().flatten();
    let (store_timer, store_version) = ours.unwrap_or((0, 0));
    let store_timer = (store_timer > 0).then_some(store_timer);
    let Some(chat) = Chat::Direct(person).id() else {
        return store_timer;
    };
    let kept = db.chat_timer(&chat).await.unwrap_or_else(|err| {
        tracing::warn!(error = %err, "could not read a chat's timer");
        None
    });
    let Some((timer, version)) = kept else {
        return store_timer;
    };
    let newer = version > store_version
        || (version == store_version && store_timer.is_none() && timer.is_some());
    if !newer {
        if let Err(err) = db.set_chat_timer(&chat, store_timer, store_version).await {
            tracing::warn!(error = %err, "could not save a chat's timer");
        }
        return store_timer;
    }
    if timer != store_timer || version != store_version {
        give_store(store, person, timer, version).await;
    }
    timer
}

/// Sets the contact's timer in presage's store. presage's own `update_expire_timer`
/// skips a tie, which [`reconcile`] needs. presage keeps a timer only for a contact it
/// has saved; without one the next reconcile tries again.
async fn give_store(store: &SqliteStore, person: ServiceId, timer: Option<u32>, version: u32) {
    let mut store = store.clone();
    let contact = match store.contact_by_id(&person).await {
        Ok(Some(contact)) => contact,
        Ok(None) => return,
        Err(err) => {
            tracing::warn!(error = %err, "could not read a contact for its timer");
            return;
        }
    };
    let contact = presage::model::contacts::Contact {
        expire_timer: timer.unwrap_or(0),
        expire_timer_version: version,
        ..contact
    };
    if let Err(err) = store.save_contact(&contact).await {
        tracing::warn!(error = %err, "could not give presage a chat's timer");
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
