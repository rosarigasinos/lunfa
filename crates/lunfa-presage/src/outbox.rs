//! Our texts, saved before they go to Signal (28/12 live run: a quit or crash right after a
//! send left the recipient with the message and our own history without it).
//!
//! - [`save`]: the text goes into the app database as `sending` before it's encrypted.
//! - [`went_out`]: a send that returns marks its text `sent` at once.
//! - [`failed`]: a send that fails is kept, `failed`, so it can be sent again
//!   ([`lunfa_core::Backend::retry_send`], at the same time, which the recipient's apps
//!   read as the same message, never twice).
//! - [`settle`]: at the next start, a text still `sending` (cut off before its send
//!   returned) is `sent` if presage's store has it (presage saves a message there once
//!   Signal took it, and a receipt saved before it can't replace it), `failed` otherwise.
//! - [`sent_error`]: what a failed send says: failed, or may have gone out.

use std::time::Duration;

use lunfa_core::db::AppDb;
use lunfa_core::{AccountId, BackendError, MessageId, MessageStatus, Update};
use presage::libsignal_service::prelude::MessageSenderError;
use presage::store::ContentsStore as _;
use presage_store_sqlite::SqliteStore;

use crate::convert::{self, Target, Text};
use crate::live::Handle;

/// A text kept as it was asked for, waiting its turn ([`lunfa_core::Backend::hold_text`]):
/// its send takes `at`, the time it was saved with.
#[derive(Debug)]
pub(crate) struct Held {
    pub(crate) account: AccountId,
    pub(crate) chat: lunfa_core::ChatId,
    pub(crate) text: String,
    pub(crate) quote: Option<MessageId>,
    /// Files with `text` as their caption, not a text.
    pub(crate) files: bool,
    pub(crate) at: u64,
}

/// How long a send waits to save its text first. The app database has one connection, and
/// a long write (the first copy of a big store) could hold it: the send goes on unsaved
/// rather than wait, as before this.
const SAVE_WAIT: Duration = Duration::from_secs(3);

/// Saves `text`, ours, as `sending`, before it goes out. Only with the app database.
pub(crate) async fn save(live: &Handle, account: &AccountId, text: &Text) {
    let Some(db) = live.app_db.borrow().clone() else {
        return;
    };
    match tokio::time::timeout(
        SAVE_WAIT,
        crate::mirror::sending_files(&db, live.store(), text),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%account, %error, "could not save a text before sending"),
        Err(_) => tracing::warn!(%account, "the app database was busy: sending a text unsaved"),
    }
}

/// Marks our text `id` sent as soon as its send returns, before Lunfa says so. Not left to
/// the mirror's queue, or a kill between the two would leave it to [`settle`] and presage's
/// store, where a receipt at the same millisecond can take its place (QA on #339, 28/12):
/// shown "Not sent" though it arrived. A receipt applied first is kept (statuses only move
/// forward).
pub(crate) async fn went_out(live: &Handle, account: &AccountId, id: &MessageId) {
    let Some(db) = live.app_db.borrow().clone() else {
        return;
    };
    match tokio::time::timeout(SAVE_WAIT, db.set_status(id, MessageStatus::Sent)).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => tracing::warn!(%account, %error, "could not mark a text sent"),
        Err(_) => {
            tracing::warn!(%account, "the app database was busy: a sent text waits for the mirror")
        }
    }
}

/// Marks our text `id` failed after its send failed, and pushes it, so the timeline (and
/// anything else watching) learns its id; the command's answer is the error. Only with
/// the app database, and only if [`save`] saved it.
pub(crate) async fn failed(live: &Handle, account: &AccountId, id: &MessageId) {
    let Some(db) = live.app_db.borrow().clone() else {
        return;
    };
    match db.set_status(id, MessageStatus::Failed).await {
        Ok(true) => {}
        // Not saved, or failed already: nothing new to show.
        Ok(false) => return,
        Err(error) => {
            tracing::warn!(%account, %error, "could not mark a failed text");
            return;
        }
    }
    match db.message(id).await {
        Ok(Some(message)) => {
            let _ = live
                .updates
                .send(Update::MessageUpdated {
                    account: account.clone(),
                    message,
                })
                .await;
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(%account, %error, "could not read a failed text"),
    }
}

/// Settles our texts still `sending` from before this run (see the module docs).
pub(crate) async fn settle(
    db: &AppDb,
    store: &SqliteStore,
    me: presage::libsignal_service::protocol::Aci,
) {
    let unfinished = match db.unfinished_texts(crate::started_ms()).await {
        Ok(unfinished) => unfinished,
        Err(error) => {
            tracing::warn!(%error, "could not read the texts cut off last time");
            return;
        }
    };
    let mut sent = 0_u32;
    for (id, chat, sent_at_ms) in unfinished {
        let Some(thread) = thread_of(&chat, store).await.map(|c| c.thread(me)) else {
            continue;
        };
        if matches!(store.message(&thread, sent_at_ms).await, Ok(Some(found)) if is_our_text(&found, me))
            && db.set_status(&id, MessageStatus::Sent).await.is_ok()
        {
            sent += 1;
        }
    }
    if sent > 0 {
        tracing::info!(sent, "texts cut off last time had gone out");
    }
}

/// Whether `found`, kept in presage's store at one of our texts' times, is that text as
/// Signal took it. presage keeps other things in a chat by their time too: their receipts
/// and typing, which can share the millisecond (the mock server tests, 28/12: a receipt
/// marked a text that never went out as sent, with no Retry).
fn is_our_text(
    found: &presage::libsignal_service::content::Content,
    me: presage::libsignal_service::protocol::Aci,
) -> bool {
    use presage::libsignal_service::content::ContentBody;
    use presage::libsignal_service::proto::{SyncMessage, sync_message};
    found.metadata.sender == presage::libsignal_service::protocol::ServiceId::from(me)
        && matches!(
            found.body,
            ContentBody::DataMessage(_)
                | ContentBody::SynchronizeMessage(SyncMessage {
                    content: Some(sync_message::Content::Sent(_)),
                    ..
                })
        )
}

/// The presage chat of one of our app database chats.
async fn thread_of(chat: &lunfa_core::ChatId, store: &SqliteStore) -> Option<convert::Chat> {
    match convert::parse_chat(chat)? {
        Target::NoteToSelf => Some(convert::Chat::NoteToSelf),
        Target::Direct(person) => Some(convert::Chat::Direct(person)),
        Target::Group(id) => crate::send::group_key(store, id)
            .await
            .map(convert::Chat::Group),
    }
}

/// What a failed send of ours says. After encrypting, a network or server failure may
/// come after the recipient got it (presage then sends our other devices their copy and
/// saves it, and either can fail), so those are [`BackendError::maybe_sent`]. Never the
/// library's own text where it names someone: its errors print service ids.
pub(crate) fn sent_error<E: std::error::Error>(err: &presage::Error<E>) -> BackendError {
    use presage::Error;
    match err {
        Error::MessageSenderError(sending) => sender_error(sending),
        Error::ServiceError(_)
        | Error::Store(_)
        | Error::IoError(_)
        | Error::MessagePipeInterruptedError => maybe_sent(),
        Error::ProtocolError(_) => BackendError::new("sending failed: it couldn't be encrypted"),
        other => BackendError::new(format!("sending failed: {other}")),
    }
}

/// [`sent_error`] for libsignal-service's own send errors (one group member's, too).
pub(crate) fn sender_error(sending: &MessageSenderError) -> BackendError {
    match sending {
        MessageSenderError::UntrustedIdentity { .. } => {
            BackendError::new("sending failed: a safety number changed")
        }
        MessageSenderError::NotFound { .. } => {
            BackendError::not_found("sending failed: they're no longer on Signal")
        }
        MessageSenderError::ProofRequired { .. } => {
            BackendError::new("sending failed: Signal wants a challenge first (rate limit)")
        }
        MessageSenderError::ServiceError(_) | MessageSenderError::MaximumRetriesLimitExceeded => {
            maybe_sent()
        }
        // Protocol errors name the address (a service id): never their text.
        MessageSenderError::ProtocolError(_)
        | MessageSenderError::InvalidPrivateKey(_)
        | MessageSenderError::InvalidDeviceId(_)
        | MessageSenderError::NoMessagesToSend => {
            BackendError::new("sending failed: it couldn't be encrypted")
        }
        MessageSenderError::AttachmentUploadError(_) => {
            BackendError::new("sending failed: an attachment didn't upload")
        }
        MessageSenderError::SendSyncMessageError(_) => maybe_sent(),
    }
}

fn maybe_sent() -> BackendError {
    BackendError::maybe_sent(
        "the connection dropped while sending: it may have arrived. Send it again: \
         it won't arrive twice.",
    )
}

#[cfg(test)]
mod tests {
    use lunfa_core::BackendErrorKind;
    use presage::libsignal_service::prelude::{MessageSenderError, ServiceError};
    use presage::libsignal_service::protocol::{Aci, ServiceId};

    use super::sent_error;

    type Error = presage::Error<std::io::Error>;

    /// A dropped connection after encrypting may have delivered it; a refusal didn't. No
    /// answer names anyone's service id.
    #[test]
    fn a_send_that_may_have_gone_out_says_so_and_names_nobody() {
        let ana = ServiceId::from(Aci::from_uuid_bytes([7; 16]));
        let uuid = ana.service_id_string();
        let sender = |e| Error::MessageSenderError(Box::new(e));
        let cases = [
            (
                sender(MessageSenderError::ServiceError(ServiceError::WsClosing {
                    reason: "gone",
                })),
                BackendErrorKind::MaybeSent,
            ),
            (
                Error::MessagePipeInterruptedError,
                BackendErrorKind::MaybeSent,
            ),
            (
                sender(MessageSenderError::NotFound { service_id: ana }),
                BackendErrorKind::NotFound,
            ),
            (
                sender(MessageSenderError::UntrustedIdentity { address: ana }),
                BackendErrorKind::Failed,
            ),
        ];
        for (err, kind) in cases {
            let said = sent_error(&err);
            assert_eq!(said.kind, kind, "{err}");
            assert!(!said.message.contains(&uuid), "{}", said.message);
            assert!(!said.message.contains("7070707"), "{}", said.message);
        }
    }
}
