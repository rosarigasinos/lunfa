//! Message requests (#208): a one-to-one chat from someone we never wrote to stays a
//! request until we accept it, and blocked people get nothing from us. What is kept is
//! in the app database ([`AppDb::consent`]); this file keeps it in step with our other
//! devices, as Signal does:
//!
//! - **Our answers go out** as a `MessageRequestResponse` sync: accept (also sent for
//!   unblock, which accepts), block, and delete for a request. Deleting an accepted
//!   chat goes out as a whole-chat `DeleteForMe` instead, as Signal Desktop sends it.
//! - **Our phone's answers come in** the same way, and its block list comes as a
//!   `Blocked` sync that names everyone blocked.
//! - **Link & Sync** keeps who the phone had accepted (`profileSharing`) or blocked.
//! - **The Storage Service** says the same (`whitelisted`, `blocked`), but only ever
//!   adds: a chat accepted or unblocked here stays so until our phone's own answer or
//!   block list says otherwise, so a read that comes before the phone has caught up
//!   can't undo it.
//!
//! Messages from blocked people are dropped on arrival (see `receive.rs`), as Signal
//! does. Groups take no requests here yet. Logs carry counts, never who.

use lunfa_core::db::{AppDb, Consent};
use lunfa_core::{AccountId, BackendError, ChatId, ChatKind, ChatResponse, Update};
use presage::libsignal_service::content::{Content, ContentBody};
use presage::libsignal_service::prelude::Uuid;
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::proto::sync_message::{
    self, DeleteForMe, MessageRequestResponse, delete_for_me, message_request_response,
};
use presage::proto::{
    AddressableMessage, ConversationIdentifier, SyncMessage, addressable_message,
    conversation_identifier,
};
use presage::store::ContentsStore as _;
use tokio::sync::mpsc;

use crate::convert::{self, Chat};
use crate::live::Handle;
use crate::mirror::db_failed;
use crate::timeline::read_failed;
use crate::{PresageBackend, now_ms};

/// How many of a deleted chat's newest messages a whole-chat delete names, as Signal
/// Desktop sends (its `MAX_MESSAGE_COUNT` for conversation deletes is 5).
const DELETE_NAMES: usize = 5;
/// How many of the newest messages are looked through for those to name.
const DELETE_LOOKS_AT: u32 = 100;

/// The messages a whole-chat delete names, newest first, as (author, sent time).
#[derive(Debug, Default)]
struct Newest {
    /// The newest of all.
    all: Vec<(ServiceId, u64)>,
    /// The newest with no disappearing timer.
    lasting: Vec<(ServiceId, u64)>,
}

/// What our other devices said about who we talk to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum News {
    /// We answered `chat`'s request (or blocked it) on another device.
    Answered(ChatId, message_request_response::Type),
    /// Everyone blocked now: the whole list, people only.
    BlockList(Vec<ChatId>),
}

/// The person `aci` names, by its binary or text form.
fn person(binary: Option<&[u8]>, text: Option<&str>) -> Option<ChatId> {
    let uuid = binary
        .and_then(|b| Uuid::from_slice(b).ok())
        .or_else(|| text.and_then(|t| Uuid::parse_str(t).ok()))?;
    Chat::Direct(Aci::from(uuid).into()).id()
}

/// Whether `content` is our other device's answer to a chat, or its block list.
pub(crate) fn news(content: &Content, me: Aci) -> Option<News> {
    if content.metadata.sender != ServiceId::from(me) {
        return None;
    }
    let ContentBody::SynchronizeMessage(SyncMessage {
        content: Some(sync),
        ..
    }) = &content.body
    else {
        return None;
    };
    match sync {
        sync_message::Content::MessageRequestResponse(response) => {
            let chat = person(
                response.thread_aci_binary.as_deref(),
                response.thread_aci.as_deref(),
            )?;
            Some(News::Answered(chat, response.r#type()))
        }
        sync_message::Content::Blocked(blocked) => {
            let mut list: Vec<ChatId> = blocked
                .acis_binary
                .iter()
                .filter_map(|b| person(Some(b), None))
                .chain(blocked.acis.iter().filter_map(|t| person(None, Some(t))))
                .collect();
            list.sort();
            list.dedup();
            Some(News::BlockList(list))
        }
        _ => None,
    }
}

/// What an answer from another device does here: the person's new consent, and whether
/// the chat goes. `None` for answers that change nothing here (spam reports).
fn answered(mut consent: Consent, kind: message_request_response::Type) -> Option<(Consent, bool)> {
    use message_request_response::Type;
    match kind {
        Type::Accept => {
            consent.accepted = true;
            consent.blocked = false;
        }
        // Signal Android forgets the acceptance with the chat.
        Type::Delete => consent.accepted = false,
        Type::Block | Type::BlockAndSpam => consent.blocked = true,
        Type::BlockAndDelete => {
            consent.blocked = true;
            consent.accepted = false;
        }
        Type::Unknown | Type::Spam => return None,
    }
    let delete = matches!(kind, Type::Delete | Type::BlockAndDelete);
    Some((consent, delete))
}

/// Applies `news` from our other devices and pushes the rows that changed. `false` once
/// nobody listens.
pub(crate) async fn apply(
    live: &Handle,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    news: News,
) -> bool {
    let Some(db) = live.app_db.borrow().clone() else {
        tracing::debug!(%account, "a message request answer came before the app database");
        return true;
    };
    let changed = match news {
        News::Answered(chat, kind) => match answer_here(live, &db, &chat, kind).await {
            Ok(Some(true)) => {
                tracing::info!(%account, "another device deleted a chat");
                return updates
                    .send(Update::ChatRemoved {
                        account: account.clone(),
                        chat,
                    })
                    .await
                    .is_ok();
            }
            Ok(Some(false)) => vec![chat],
            Ok(None) => Vec::new(),
            Err(err) => {
                tracing::warn!(%account, error = %err, "could not apply a message request answer");
                Vec::new()
            }
        },
        News::BlockList(list) => match db.set_block_list(&list).await {
            Ok(changed) => {
                tracing::info!(%account, blocked = list.len(), changed = changed.len(), "block list from our phone");
                changed
            }
            Err(err) => {
                tracing::warn!(%account, error = %err, "could not save the block list");
                Vec::new()
            }
        },
    };
    push_rows(&db, account, updates, &changed).await
}

/// Keeps another device's answer for `chat`. `Some(true)` if the chat was deleted,
/// `Some(false)` if only its row changed, `None` if nothing did.
async fn answer_here(
    live: &Handle,
    db: &AppDb,
    chat: &ChatId,
    kind: message_request_response::Type,
) -> Result<Option<bool>, BackendError> {
    let consent = db.consent(chat).await.map_err(read_failed)?;
    let Some((consent, delete)) = answered(consent, kind) else {
        return Ok(None);
    };
    let changed = db.set_consent(chat, consent).await.map_err(db_failed)?;
    if delete {
        return Ok(Some(forget_chat(live, db, chat).await?));
    }
    Ok(changed.then_some(false))
}

/// Deletes `chat` from presage's store and the app database. `false` if it wasn't here.
pub(crate) async fn forget_chat(
    live: &Handle,
    db: &AppDb,
    chat: &ChatId,
) -> Result<bool, BackendError> {
    let (_, thread) = live.resolve(chat).await?;
    // presage's store first: the next start's backfill would bring the chat back.
    live.store()
        .clone()
        .clear_thread(&thread)
        .await
        .map_err(|err| BackendError::new(format!("could not delete the chat: {err}")))?;
    db.remove_chat(chat).await.map_err(db_failed)
}

/// Pushes each chat's row as the app database has it now. `false` once nobody listens.
pub(crate) async fn push_rows(
    db: &AppDb,
    account: &AccountId,
    updates: &mpsc::Sender<Update>,
    chats: &[ChatId],
) -> bool {
    for chat in chats {
        match db.chat(chat).await {
            Ok(Some(row)) => {
                let update = Update::ChatUpdated {
                    account: account.clone(),
                    chat: row,
                };
                if updates.send(update).await.is_err() {
                    return false;
                }
            }
            Ok(None) => {}
            Err(err) => tracing::warn!(%account, error = %err, "could not read a chat back"),
        }
    }
    true
}

/// Keeps what the Storage Service or Link & Sync says about a person, adding only (see
/// the module docs). Returns whether anything changed.
pub(crate) async fn raise(
    db: &AppDb,
    chat: &ChatId,
    found: Consent,
) -> Result<bool, lunfa_core::db::DbError> {
    if !found.accepted && !found.blocked {
        return Ok(false);
    }
    let now = db.consent(chat).await?;
    let next = Consent {
        accepted: now.accepted || found.accepted,
        blocked: now.blocked || found.blocked,
    };
    db.set_consent(chat, next).await
}

/// Whether a message from `sender` must be dropped: they are blocked.
pub(crate) async fn blocked(live: &Handle, sender: ServiceId) -> bool {
    let Some(chat) = Chat::Direct(sender).id() else {
        return false;
    };
    let Some(db) = live.app_db.borrow().clone() else {
        return false;
    };
    db.consent(&chat).await.is_ok_and(|c| c.blocked)
}

/// The sync that tells our other devices how we answered the request from `aci`.
fn response_sync(aci: Aci, kind: message_request_response::Type) -> SyncMessage {
    SyncMessage {
        content: Some(sync_message::Content::MessageRequestResponse(
            MessageRequestResponse {
                thread_aci: Some(aci.service_id_string()),
                thread_aci_binary: Some(Uuid::from(aci).as_bytes().to_vec()),
                group_id: None,
                r#type: Some(kind.into()),
            },
        )),
        ..SyncMessage::with_padding(&mut rand::rng())
    }
}

/// The sync that tells our other devices we deleted the whole chat with `aci`, naming
/// its newest messages so they find it.
fn delete_chat_sync(aci: Aci, newest: Newest) -> SyncMessage {
    let conversation = ConversationIdentifier {
        identifier: Some(conversation_identifier::Identifier::ThreadServiceId(
            aci.service_id_string(),
        )),
    };
    let name = |list: Vec<(ServiceId, u64)>| -> Vec<AddressableMessage> {
        list.into_iter()
            .map(|(author, sent_at_ms)| AddressableMessage {
                author: Some(addressable_message::Author::AuthorServiceId(
                    author.service_id_string(),
                )),
                sent_timestamp: Some(sent_at_ms),
            })
            .collect()
    };
    SyncMessage {
        content: Some(sync_message::Content::DeleteForMe(DeleteForMe {
            conversation_deletes: vec![delete_for_me::ConversationDelete {
                conversation: Some(conversation),
                most_recent_messages: name(newest.all),
                is_full_delete: Some(true),
                most_recent_non_expiring_messages: name(newest.lasting),
            }],
            ..Default::default()
        })),
        ..SyncMessage::with_padding(&mut rand::rng())
    }
}

impl PresageBackend {
    /// [`lunfa_core::Backend::closed_to_sends`]: from the app database's row. Without
    /// one (still filling), nothing is refused here; receipts and typing still wait
    /// (see [`PresageBackend::accepted`]).
    pub(crate) async fn closed_chat(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Option<&'static str> {
        let db = self.readable_db(account)?;
        match db.chat(chat).await {
            Ok(Some(row)) => row.closed_to_sends(),
            Ok(None) => None,
            Err(err) => {
                tracing::warn!(%account, error = %err, "could not read a chat's request state");
                None
            }
        }
    }

    /// Answers a chat ([`lunfa_core::Backend::respond_to_chat`]): kept here first, then
    /// told to our other devices. A failed sync is logged and the answer stands, as
    /// Signal Desktop does.
    pub(crate) async fn answer_chat(
        &self,
        account: &AccountId,
        chat: &ChatId,
        response: ChatResponse,
    ) -> Result<(), BackendError> {
        let live = self.linked(account).await?;
        let db = self.readable_db(account).ok_or_else(|| {
            BackendError::unsupported(
                "answering a chat needs the app database, which is still filling",
            )
        })?;
        let row = db
            .chat(chat)
            .await
            .map_err(read_failed)?
            .ok_or_else(|| BackendError::not_found(format!("no chat {chat}")))?;
        if row.kind != ChatKind::Direct {
            return Err(BackendError::unsupported(
                "only one-to-one chats take message requests for now",
            ));
        }
        let Chat::Direct(ServiceId::Aci(aci)) = live.recipient(chat)?.chat else {
            return Err(BackendError::unsupported(
                "this chat has no Signal account id to answer",
            ));
        };
        let mut consent = db.consent(chat).await.map_err(read_failed)?;
        use message_request_response::Type;
        let sync = match response {
            ChatResponse::Accept => {
                consent.accepted = true;
                response_sync(aci, Type::Accept)
            }
            ChatResponse::Block => {
                consent.blocked = true;
                response_sync(aci, Type::Block)
            }
            // Unblocking from the chat accepts it too, as in Signal.
            ChatResponse::Unblock => {
                consent.blocked = false;
                consent.accepted = true;
                response_sync(aci, Type::Accept)
            }
            ChatResponse::Delete if row.request => response_sync(aci, Type::Delete),
            ChatResponse::Delete => {
                // It was accepted, maybe only by our answers, which go with it: keep it
                // accepted, so their next message isn't a request.
                consent.accepted = true;
                // The newest few, and the newest few with no timer: the phone may have
                // seen the disappearing ones go already.
                let page = db
                    .messages(chat, None, DELETE_LOOKS_AT)
                    .await
                    .map_err(read_failed)?;
                let named = |m: &lunfa_core::Message| {
                    Some((
                        convert::message_author(&m.id)?,
                        convert::message_time(&m.id)?,
                    ))
                };
                let newest = page.messages.iter().rev().filter_map(named);
                let lasting = page
                    .messages
                    .iter()
                    .rev()
                    .filter(|m| m.extras.expire_timer_s.is_none())
                    .filter_map(named);
                let newest = Newest {
                    all: newest.take(DELETE_NAMES).collect(),
                    lasting: lasting.take(DELETE_NAMES).collect(),
                };
                delete_chat_sync(aci, newest)
            }
        };
        db.set_consent(chat, consent).await.map_err(db_failed)?;
        if response == ChatResponse::Delete {
            forget_chat(&live, &db, chat).await?;
            self.push(Update::ChatRemoved {
                account: account.clone(),
                chat: chat.clone(),
            });
        } else {
            self.push_row(account, &db, chat).await;
        }
        let sent_at_ms = now_ms()?;
        if let Err(err) = live
            .deliver(account, live.me.into(), sync, sent_at_ms)
            .await
        {
            tracing::warn!(%account, error = %err, "could not tell our other devices how we answered a chat");
        } else {
            tracing::info!(%account, ?response, "answered a chat");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
