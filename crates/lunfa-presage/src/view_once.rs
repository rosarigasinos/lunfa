//! View-once media (#38): someone's photo or video that opens once, here or on any of our
//! devices, and is then gone everywhere.
//!
//! Opening fetches the bytes (never cached), marks the message viewed in the app
//! database, which deletes its attachment and pointer, deletes presage's copy, and tells
//! our other devices with a `ViewOnceOpen` sync. Their syncs do the same here. Our own
//! view-once media is never kept to open (see [`crate::send_files`]).

use lunfa_core::db::AppDb;
use lunfa_core::{AccountId, AttachmentBytes, BackendError, ChatId, MessageId, Update};
use presage::libsignal_service::content::{Content, ContentBody};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::proto::SyncMessage;
use presage::proto::sync_message::{self, ViewOnceOpen};
use tokio::sync::mpsc;

use crate::live::Handle;
use crate::timeline::read_failed;
use crate::{PresageBackend, convert, mirror, now_ms};

impl PresageBackend {
    /// [`lunfa_core::Backend::open_view_once`].
    pub(crate) async fn open_view_once(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
    ) -> Result<AttachmentBytes, BackendError> {
        let live = self.linked(account).await?;
        let Some(db) = live.app_db.borrow().clone() else {
            return Err(BackendError::unsupported(
                "view-once media opens once the account's database is open; try again in a moment",
            ));
        };
        let found = db
            .message(message)
            .await
            .map_err(read_failed)?
            .filter(|m| &m.chat == chat)
            .ok_or_else(|| BackendError::not_found(format!("no message {message} in {chat}")))?;
        if !found.extras.view_once {
            return Err(BackendError::not_allowed(format!(
                "{message} is not view-once media"
            )));
        }
        let attachment = match found.attachments.first() {
            Some(a) if !found.extras.viewed && !found.from_me => a.id.clone(),
            _ => {
                return Err(BackendError::not_found(format!(
                    "{message} was already viewed"
                )));
            }
        };
        // A failed fetch or too large leaves it unopened, to try again.
        let bytes = self
            .view_once_bytes(account, &db, chat, message, &attachment)
            .await?;
        if !db.mark_viewed(message).await.map_err(read_failed)? {
            // Opened meanwhile (a sync from another of our devices).
            return Err(BackendError::not_found(format!(
                "{message} was already viewed"
            )));
        }
        tracing::info!(%account, "opened view-once media");
        self.forget_expired(account, &[(chat.clone(), message.clone())])
            .await;
        if let Some(sync) = opened_sync(message) {
            let sent_at_ms = now_ms()?;
            // Opened here either way; our other devices just keep showing it.
            if let Err(err) = live
                .deliver(account, live.me.into(), sync, sent_at_ms)
                .await
            {
                tracing::warn!(%account, error = %err, "could not tell our other devices view-once media was opened");
            }
        }
        if let Err(err) = mirror::push_updated(&db, &self.updates_tx, account, message).await {
            tracing::warn!(%account, error = %err, "could not push opened view-once media");
        }
        Ok(bytes)
    }
}

/// The sync that tells our other devices `message` was opened.
fn opened_sync(message: &MessageId) -> Option<SyncMessage> {
    let author = convert::message_author(message)?;
    let ServiceId::Aci(aci) = author else {
        return None;
    };
    Some(SyncMessage {
        content: Some(sync_message::Content::ViewOnceOpen(ViewOnceOpen {
            sender_aci: Some(author.service_id_string()),
            sender_aci_binary: Some(aci.service_id_binary()),
            timestamp: Some(convert::message_time(message)?),
        })),
        ..SyncMessage::with_padding(&mut rand::rng())
    })
}

/// The message another of our devices opened, from its `ViewOnceOpen` sync.
pub(crate) fn opened_elsewhere(content: &Content, me: Aci) -> Option<MessageId> {
    let ContentBody::SynchronizeMessage(SyncMessage {
        content: Some(sync_message::Content::ViewOnceOpen(open)),
        ..
    }) = &content.body
    else {
        return None;
    };
    if content.metadata.sender != ServiceId::Aci(me) {
        return None;
    }
    let author = open
        .sender_aci_binary
        .as_deref()
        .and_then(ServiceId::parse_from_service_id_binary)
        .or_else(|| {
            open.sender_aci
                .as_deref()
                .and_then(ServiceId::parse_from_service_id_string)
        })?;
    convert::message_id(open.timestamp?, &author)
}

/// Marks view-once media another of our devices opened as viewed, deletes presage's
/// copy, and pushes it. One not saved here, or already viewed, is left.
pub(crate) async fn viewed_elsewhere(
    db: &AppDb,
    live: &Handle,
    updates: &mpsc::Sender<Update>,
    account: &AccountId,
    message: &MessageId,
) -> Result<(), BackendError> {
    let Some(found) = db.message(message).await.map_err(mirror::db_failed)? else {
        // The sync came first: the message arrives opened ([`opened_before_arrival`]).
        return db
            .note_early_view(message, crate::now_ms()?)
            .await
            .map_err(mirror::db_failed);
    };
    if !db.mark_viewed(message).await.map_err(mirror::db_failed)? {
        return Ok(());
    }
    if let (Ok((_, thread)), Some(time)) = (
        live.resolve(&found.chat).await,
        convert::message_time(message),
    ) {
        use presage::store::ContentsStore as _;
        let mut store = live.store().clone();
        if let Err(err) = store.delete_message(&thread, time).await {
            tracing::warn!(%account, error = %err, "could not delete opened view-once media from the store");
        }
    }
    mirror::push_updated(db, updates, account, message).await
}

/// View-once media that just arrived but was opened on another of our devices before
/// it came: it arrives opened, with no attachment, so nothing openable is ever pushed
/// to the UI or saved (QA on #229). Called before the text is handed to the mirror.
pub(crate) async fn opened_before_arrival(
    live: &Handle,
    account: &AccountId,
    mut text: convert::Text,
) -> convert::Text {
    if !text.view_once || text.from_me {
        return text;
    }
    let (Some(id), Some(db)) = (text.id(), live.app_db.borrow().clone()) else {
        return text;
    };
    match db.take_early_view(&id).await {
        Ok(true) => {}
        Ok(false) => return text,
        Err(err) => {
            tracing::warn!(%account, error = %err, "could not check for an early view-once open");
            return text;
        }
    }
    tracing::info!(%account, "view-once media arrived already opened elsewhere");
    // No attachment on view-once media means opened ([`convert::Text::attachments`]).
    text.attachments.clear();
    use presage::store::ContentsStore as _;
    let mut store = live.store().clone();
    let thread = text.chat.thread(live.me);
    if let Err(err) = store.delete_message(&thread, text.sent_at_ms).await {
        tracing::warn!(%account, error = %err, "could not delete opened view-once media from the store");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::tests::{ME, THEM, aci, content};

    #[test]
    fn our_opened_sync_reads_back_as_the_same_message() {
        let id = convert::message_id(1234, &aci(THEM).into()).unwrap();
        let sync = opened_sync(&id).unwrap();
        let ours = content(aci(ME), ContentBody::SynchronizeMessage(sync.clone()));
        assert_eq!(opened_elsewhere(&ours, aci(ME)), Some(id));
        // Only our own devices can say so.
        let theirs = content(aci(THEM), ContentBody::SynchronizeMessage(sync));
        assert_eq!(opened_elsewhere(&theirs, aci(ME)), None);
    }
}
