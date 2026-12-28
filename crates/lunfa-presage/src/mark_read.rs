//! Marking chats read: the read marks, and telling our other devices and the senders.

use lunfa_core::db::AppDb;
use lunfa_core::{AccountId, BackendError, ChatId, ChatSummary, MessageId, Update};
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::proto::{ReceiptMessage, SyncMessage, receipt_message, sync_message};

use crate::convert;
use crate::live::Handle;
use crate::marks::Marks;
use crate::timeline::read_failed;
use crate::{PresageBackend, history, now_ms};

/// At most this many messages are reported read by one `mark_read`, newest first; a
/// longer backlog is still marked read here, but older messages get no receipt.
const READ_REPORT_CAP: usize = 1000;
/// Timestamps per receipt or read sync, like Signal Desktop's batches.
const READ_BATCH: usize = 100;

impl PresageBackend {
    /// Marks a chat read up to a message ([`lunfa_core::Backend::mark_read`]).
    pub(crate) async fn mark_chat_read(
        &self,
        account: &AccountId,
        chat: &ChatId,
        up_to: &MessageId,
    ) -> Result<(), BackendError> {
        let live = self.linked(account).await?;
        // Once the app database holds everything, the chat and its messages come from it,
        // imported ones included: a group only the import knows has no thread in
        // presage's store, and its messages aren't there either.
        let (read, row) = match self.readable_db(account) {
            Some(db) => mark_read_in_db(&db, &live.marks, chat, up_to).await?,
            None => {
                let (target, thread) = live.resolve(chat).await?;
                let time = live.check_message(&thread, chat, up_to).await?;
                let before = live.marks.raise(chat, time).await?;
                let read = if time > before {
                    history::incoming_between(
                        live.store(),
                        &thread,
                        live.me,
                        before,
                        time,
                        READ_REPORT_CAP,
                    )
                    .await?
                    .into_iter()
                    .map(|text| (text.author, text.sent_at_ms))
                    .collect()
                } else {
                    Vec::new()
                };
                (read, live.row(&target).await?)
            }
        };
        // The new unread count shows first: the report below waits on the network.
        if let Some(row) = row
            && self
                .updates_tx
                .try_send(Update::ChatUpdated {
                    account: account.clone(),
                    chat: row,
                })
                .is_err()
        {
            tracing::warn!(%account, "dropped a chat update: the update queue is full");
        }
        if !read.is_empty() {
            let receipts = self.accepted(account, chat).await;
            // Marked read here already; a failed report is logged, not an error.
            if let Err(err) = live.report_read(&read, receipts).await {
                tracing::warn!(%account, error = %err, "could not report messages as read");
            }
        }
        Ok(())
    }
}

impl PresageBackend {
    /// Whether `chat` is accepted, so its people may get read receipts and typing: we
    /// accepted it or sent something there, and its person isn't blocked (#208).
    /// `false` when Lunfa can't tell, such as before the app database is readable.
    pub(crate) async fn accepted(&self, account: &AccountId, chat: &ChatId) -> bool {
        if chat.as_str() == convert::NOTE_TO_SELF {
            return true;
        }
        let Some(db) = self.readable_db(account) else {
            return false;
        };
        match db.is_accepted(chat).await {
            Ok(sent) => sent,
            Err(err) => {
                tracing::warn!(error = %err, "could not tell whether a chat is accepted");
                false
            }
        }
    }
}

impl Handle {
    /// Tells our other devices these texts were read and, if `accepted` (see
    /// [`PresageBackend::accepted`]), tells the senders who take read receipts: everyone
    /// when the account's Signal setting is on, those on its list (#85) when it is off.
    ///
    /// presage has no public call for this (its `mark_story_viewed` does the same for
    /// stories with private helpers), so it goes through `send_message`. Sent to our own
    /// ACI, libsignal-service delivers a sync message to our devices twice; receivers
    /// treat repeated read syncs as one. A presage patch could avoid it (SPEC.md, D2).
    pub(crate) async fn report_read(
        &self,
        read: &[(ServiceId, u64)],
        accepted: bool,
    ) -> Result<(), BackendError> {
        let failed = |err| BackendError::new(format!("sending failed: {err}"));
        let mut by_sender: std::collections::BTreeMap<Aci, Vec<u64>> = Default::default();
        for (author, sent_at_ms) in read {
            if let ServiceId::Aci(sender) = author {
                by_sender.entry(*sender).or_default().push(*sent_at_ms);
            }
        }
        let mut manager = self.manager.clone();

        let entries: Vec<sync_message::Read> = by_sender
            .iter()
            .flat_map(|(sender, times)| {
                times.iter().map(|time| sync_message::Read {
                    sender_aci: Some(sender.service_id_string()),
                    sender_aci_binary: Some(sender.service_id_binary()),
                    timestamp: Some(*time),
                })
            })
            .collect();
        for batch in entries.chunks(READ_BATCH) {
            let sync = SyncMessage {
                read: batch.to_vec(),
                ..SyncMessage::with_padding(&mut rand::rng())
            };
            let _turn = self.encrypt_turn().await;
            Box::pin(manager.send_message(self.me, sync, now_ms()?))
                .await
                .map_err(failed)?;
        }

        let senders: Vec<Aci> = by_sender.keys().copied().collect();
        let takers = if accepted {
            crate::receipts::receipt_takers(self, &senders).await
        } else {
            Vec::new()
        };
        for (sender, times) in by_sender.iter().filter(|(s, _)| takers.contains(s)) {
            for batch in times.chunks(READ_BATCH) {
                let receipt = ReceiptMessage {
                    r#type: Some(receipt_message::Type::Read.into()),
                    timestamp: batch.to_vec(),
                };
                let _turn = self.encrypt_turn().await;
                Box::pin(manager.send_message(*sender, receipt, now_ms()?))
                    .await
                    .map_err(failed)?;
            }
        }
        tracing::info!(
            messages = read.len(),
            senders = by_sender.len(),
            receipts = takers.len(),
            "reported messages as read"
        );
        Ok(())
    }
}

/// Marks `chat` read up to message `up_to` as the app database sees it: raises the read
/// mark (the backend's and the database's) and returns the messages from others that
/// this reads, as (author, sent time) for read reports, and the chat's row as it is now.
///
/// # Errors
///
/// `not_found` unless `up_to` is a message in `chat`; [`BackendError`] if the database or
/// the marks cannot be read or written.
pub(crate) async fn mark_read_in_db(
    db: &AppDb,
    marks: &Marks,
    chat: &ChatId,
    up_to: &MessageId,
) -> Result<(Vec<(ServiceId, u64)>, Option<ChatSummary>), BackendError> {
    // Not found unless the message is in this chat. Its time is the saved one: an
    // imported message's id (#81) doesn't hold it.
    let time = db
        .message(up_to)
        .await
        .map_err(read_failed)?
        .filter(|m| m.chat == *chat)
        .map(|m| m.sent_at_ms)
        .ok_or_else(|| BackendError::not_found(format!("no message {up_to}")))?;
    let before = marks.raise(chat, time).await?;
    db.mark_read(chat, time)
        .await
        .map_err(|err| BackendError::new(format!("could not save the read mark: {err}")))?;
    let read = if time > before {
        let cap = u32::try_from(READ_REPORT_CAP).unwrap_or(u32::MAX);
        db.incoming_between(chat, before, time, cap)
            .await
            .map_err(read_failed)?
            .iter()
            .filter_map(|id| Some((convert::message_author(id)?, convert::message_time(id)?)))
            .collect()
    } else {
        Vec::new()
    };
    let row = db.chat(chat).await.map_err(read_failed)?;
    Ok((read, row))
}
