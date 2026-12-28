//! A message that arrived but couldn't be read: its envelope didn't decrypt (presage
//! skips it). Signal's own apps then ask the sender to send it again; presage can't yet
//! (docs/forks.md), so the least Lunfa does is say so in the sender's chat, so the
//! message doesn't go missing without a word.

use lunfa_core::{
    AccountId, Message, MessageExtras, MessageKind, Update, chat::delivery_issue_text,
};
use presage::libsignal_service::protocol::ServiceId;

use crate::convert::{self, Chat};
use crate::live::Handle;

/// Puts "A message from Ana couldn't be read" in `sender`'s chat, now, and pushes it. Only
/// with the app database attached, and only in a chat it already has.
pub(crate) async fn note(live: &Handle, account: &AccountId, sender: ServiceId) {
    // Our own devices' messages aren't anyone's chat.
    if sender == ServiceId::from(live.me) {
        return;
    }
    let Some(db) = live.app_db.borrow().clone() else {
        return;
    };
    let Ok(at_ms) = crate::now_ms() else {
        return;
    };
    let (Some(chat), Some(id)) = (
        Chat::Direct(sender).id(),
        convert::message_id(at_ms, &sender),
    ) else {
        return;
    };
    // Only in a chat we have: a stranger's unreadable message doesn't start one.
    match db.chat(&chat).await {
        Ok(Some(_)) => {}
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%account, %error, "could not read the chat for a delivery issue");
            return;
        }
    }
    // One notice for a run of them: a broken session fails every message.
    if already_noted(&db, &chat).await {
        return;
    }
    let name = crate::history::person_name(live.store(), &sender)
        .await
        .unwrap_or_else(|| "Unknown".to_owned());
    let message = notice(id, chat, &name, at_ms);
    match crate::mirror::message(&db, live.store(), live.me, &message).await {
        Ok(true) => {
            let _ = live
                .updates
                .send(Update::MessageAdded {
                    account: account.clone(),
                    message,
                })
                .await;
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(%account, %error, "could not save a delivery issue notice");
        }
    }
}

/// Whether `chat`'s newest message is already a delivery-issue notice: then another
/// adds nothing (Signal Android shows one for a run of failures, too).
pub(crate) async fn already_noted(db: &lunfa_core::db::AppDb, chat: &lunfa_core::ChatId) -> bool {
    db.messages(chat, None, 1).await.is_ok_and(|page| {
        page.messages
            .last()
            .is_some_and(|m| m.extras.kind == MessageKind::DeliveryIssue)
    })
}

/// The notice row.
pub(crate) fn notice(
    id: lunfa_core::MessageId,
    chat: lunfa_core::ChatId,
    name: &str,
    at_ms: u64,
) -> Message {
    Message {
        id,
        chat,
        from_me: false,
        sender_name: Some(name.to_owned()),
        text: delivery_issue_text(name),
        sent_at_ms: at_ms,
        status: None,
        attachments: Vec::new(),
        extras: MessageExtras {
            kind: MessageKind::DeliveryIssue,
            ..MessageExtras::default()
        },
    }
}
