//! Changing messages already sent (#36): reactions, deletes and edits. Each is sent to
//! the chat (or, for a delete for us, to our other devices), then written to the app
//! database the same way a change synced from our phone is ([`mirror::apply_change`]),
//! and the message's new state is pushed and answered. They need the app database: the
//! message changed is read from it.

use lunfa_core::db::AppDb;
use lunfa_core::{
    AccountId, BackendError, ChatId, DELETE_WINDOW_MS, EDIT_WINDOW_MS, Message, MessageId,
    MessageKind, MessageStatus, Update,
};
use presage::libsignal_service::content::ContentBody;
use presage::libsignal_service::protocol::{Aci, ServiceId};
use presage::proto::sync_message::{self, DeleteForMe, delete_for_me};
use presage::proto::{
    AddressableMessage, ConversationIdentifier, DataMessage, EditMessage, GroupContextV2,
    SyncMessage, addressable_message, conversation_identifier, data_message,
};
use presage::store::ContentsStore as _;

use crate::convert::Chat;
use crate::convert::{self, Changed, RawQuote, Text};
use crate::live::Handle;
use crate::send::quote_proto;
use crate::timeline::read_failed;
use crate::{PresageBackend, mirror, now_ms};

/// A message to change, as the app database has it, with what Signal names it by.
struct Target {
    message: Message,
    author: Aci,
    sent_at_ms: u64,
}

impl PresageBackend {
    /// Sets or removes our reaction ([`lunfa_core::Backend::react`]).
    pub(crate) async fn send_reaction(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        emoji: &str,
        remove: bool,
    ) -> Result<Message, BackendError> {
        let (live, to, db) = self.prepare_change(account, chat).await?;
        let target = target(&live, &db, chat, message).await?;
        if target.message.extras.deleted
            || matches!(
                target.message.extras.kind,
                MessageKind::GroupUpdate | MessageKind::Call
            )
        {
            return Err(BackendError::not_allowed(
                "a deleted message, group change or call can't take reactions",
            ));
        }
        let sent_at_ms = now_ms()?;
        let reaction = reaction_message(&target, emoji, remove, sent_at_ms);
        Box::pin(live.deliver_in(account, &to, reaction, sent_at_ms)).await?;
        tracing::info!(%account, %chat, remove, "sent a reaction");
        let change = Changed::Reaction {
            chat: to,
            target_author: target.author.into(),
            target_sent_at_ms: target.sent_at_ms,
            author: live.me.into(),
            emoji: (!remove).then(|| emoji.to_owned()),
            sent_at_ms,
        };
        mirror::apply_change(&db, &target.message.id, &change).await?;
        self.push_changed(account, &db, chat, &target.message.id)
            .await
    }

    /// Deletes a message for everyone or for us ([`lunfa_core::Backend::delete_message`]).
    pub(crate) async fn send_delete(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        for_everyone: bool,
    ) -> Result<(), BackendError> {
        let (live, to, db) = self.prepare_change(account, chat).await?;
        let target = target(&live, &db, chat, message).await?;
        let sent_at_ms = now_ms()?;
        if for_everyone {
            check_ours(
                &target.message,
                sent_at_ms,
                DELETE_WINDOW_MS,
                "deleted for everyone",
            )?;
            let delete = delete_message(&target, sent_at_ms);
            Box::pin(live.deliver_in(account, &to, delete, sent_at_ms)).await?;
            tracing::info!(%account, %chat, "deleted a message for everyone");
            let change = Changed::Delete {
                chat: to,
                target_sent_at_ms: target.sent_at_ms,
                author: live.me.into(),
                sent_at_ms,
            };
            mirror::apply_change(&db, &target.message.id, &change).await?;
            self.push_changed(account, &db, chat, &target.message.id)
                .await?;
        } else {
            // Gone here first: telling our other devices is best effort, as a delete for
            // us must work offline too.
            db.remove_message(&target.message.id)
                .await
                .map_err(mirror::db_failed)?;
            self.push(Update::MessageRemoved {
                account: account.clone(),
                chat: chat.clone(),
                message: target.message.id.clone(),
            });
            self.push_row(account, &db, chat).await;
            // presage deletes it from its store only once the sync below has gone out;
            // offline, it would stay, and the next start's copy would bring it back.
            self.forget_expired(account, &[(chat.clone(), target.message.id.clone())])
                .await;
            let sync = delete_for_me_sync(&to, live.me, &target);
            if let Err(err) =
                Box::pin(live.deliver(account, live.me.into(), sync, sent_at_ms)).await
            {
                tracing::warn!(%account, error = %err, "could not tell our other devices about a delete");
            } else {
                tracing::info!(%account, %chat, "deleted a message for us");
            }
        }
        Ok(())
    }

    /// Edits one of our texts ([`lunfa_core::Backend::edit_text`]).
    pub(crate) async fn send_edit(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        text: &str,
        mentions: &[lunfa_core::chat::OutgoingMention],
    ) -> Result<Message, BackendError> {
        let (live, to, db) = self.prepare_change(account, chat).await?;
        let tagged = crate::send::tagged(&live, &to, mentions).await?;
        let target = target(&live, &db, chat, message).await?;
        let sent_at_ms = now_ms()?;
        check_ours(&target.message, sent_at_ms, EDIT_WINDOW_MS, "edited")?;
        if target.message.extras.kind != MessageKind::Text {
            return Err(BackendError::not_allowed("only texts can be edited"));
        }
        if !target.message.attachments.is_empty() {
            // The edit would have to carry the attachments again, or receivers drop them.
            return Err(BackendError::unsupported(
                "editing a message with attachments is not built yet",
            ));
        }
        let quote = kept_quote(live.me, &target.message);
        let mut edit = edit_message(&target, text, quote.as_ref(), sent_at_ms);
        if let Some(data) = edit.data_message.as_mut() {
            data.body_ranges = tagged.ranges;
        }
        // An edit in a group names the group inside, as the message it replaces did.
        if let Chat::Group(key) = to
            && let Some(data) = edit.data_message.as_mut()
        {
            let revision = live
                .store()
                .group(key)
                .await
                .ok()
                .flatten()
                .map(|g| g.revision);
            data.group_v2 = Some(GroupContextV2 {
                master_key: Some(key.to_vec()),
                revision,
                group_change: None,
            });
        }
        Box::pin(live.deliver_in(account, &to, ContentBody::EditMessage(edit), sent_at_ms)).await?;
        tracing::info!(%account, %chat, "sent an edit");
        let change = Changed::Edit {
            target_sent_at_ms: target.sent_at_ms,
            text: Text {
                chat: to,
                author: live.me.into(),
                from_me: true,
                body: text.to_owned(),
                sent_at_ms,
                kind: MessageKind::Text,
                quote,
                mentions: tagged.raw,
                attachments: Vec::new(),
                // An edit keeps the timer the message already has.
                expire_timer_s: None,
                group_call: None,
                view_once: false,
            },
        };
        mirror::apply_change(&db, &target.message.id, &change).await?;
        let edited = self
            .push_changed(account, &db, chat, &target.message.id)
            .await?;
        self.push_row(account, &db, chat).await;
        Ok(edited)
    }

    /// The account, where its sends go, and its app database.
    async fn prepare_change(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<(Handle, Chat, AppDb), BackendError> {
        let live = self.linked(account).await?;
        // Groups too (#255), if we may write there.
        let to = live.text_chat(chat).await?;
        let db = self.readable_db(account).ok_or_else(|| {
            BackendError::unsupported(
                "changing messages needs the app database, which is still filling",
            )
        })?;
        Ok((live, to, db))
    }

    /// Reads the changed message back, pushes it and returns it.
    async fn push_changed(
        &self,
        account: &AccountId,
        db: &AppDb,
        chat: &ChatId,
        message: &MessageId,
    ) -> Result<Message, BackendError> {
        let now = db
            .message(message)
            .await
            .map_err(read_failed)?
            .filter(|m| &m.chat == chat)
            .ok_or_else(|| BackendError::not_found(format!("no message {message} in {chat}")))?;
        self.push(Update::MessageUpdated {
            account: account.clone(),
            message: now.clone(),
        });
        Ok(now)
    }

    /// Pushes `chat`'s row as the app database has it now (its preview may have changed).
    pub(crate) async fn push_row(&self, account: &AccountId, db: &AppDb, chat: &ChatId) {
        match db.chat(chat).await {
            Ok(Some(row)) => self.push(Update::ChatUpdated {
                account: account.clone(),
                chat: row,
            }),
            Ok(None) => {}
            Err(err) => tracing::warn!(%account, error = %err, "could not read a chat row"),
        }
    }

    /// Hands an update to the core without waiting: the core is the one reading.
    pub(crate) fn push(&self, update: Update) {
        if self.updates_tx.try_send(update).is_err() {
            tracing::warn!("dropped an update: the update queue is full");
        }
    }
}

/// `message` in `chat`, with its author and sent time, or `not_found`.
async fn target(
    live: &Handle,
    db: &AppDb,
    chat: &ChatId,
    message: &MessageId,
) -> Result<Target, BackendError> {
    let found = db
        .message(message)
        .await
        .map_err(read_failed)?
        .filter(|m| &m.chat == chat)
        .ok_or_else(|| BackendError::not_found(format!("no message {message} in {chat}")))?;
    let author = if found.from_me {
        live.me
    } else {
        match convert::message_author(&found.id) {
            Some(ServiceId::Aci(aci)) => aci,
            // Only an ACI can be named in a reaction; a PNI sender has none to give.
            _ => {
                return Err(BackendError::not_allowed(
                    "this message's sender can't be named in a change",
                ));
            }
        }
    };
    let sent_at_ms = convert::message_time(&found.id)
        .ok_or_else(|| BackendError::not_allowed("this message has no sent time"))?;
    Ok(Target {
        message: found,
        author,
        sent_at_ms,
    })
}

/// Refuses anything but one of our sent messages, not deleted, within `window_ms` of
/// sending (`what`: "edited", "deleted for everyone").
fn check_ours(
    message: &Message,
    now_ms: u64,
    window_ms: u64,
    what: &str,
) -> Result<(), BackendError> {
    if !message.from_me {
        return Err(BackendError::not_allowed(format!(
            "only our own messages can be {what}"
        )));
    }
    if message.extras.deleted {
        return Err(BackendError::not_allowed("the message is deleted"));
    }
    if matches!(
        message.status,
        Some(MessageStatus::Sending | MessageStatus::Failed)
    ) {
        return Err(BackendError::not_allowed(format!(
            "a message that wasn't sent can't be {what}"
        )));
    }
    if now_ms.saturating_sub(message.sent_at_ms) > window_ms {
        return Err(BackendError::not_allowed(format!(
            "Signal allows a message to be {what} only within 24 hours of sending"
        )));
    }
    Ok(())
}

/// The quote an edit keeps: the one the message had, when its message is known.
fn kept_quote(me: Aci, message: &Message) -> Option<RawQuote> {
    let quote = message.extras.quote.as_ref()?;
    let id = quote.message.as_ref()?;
    let author = if quote.from_me {
        me
    } else {
        match convert::message_author(id)? {
            ServiceId::Aci(aci) => aci,
            ServiceId::Pni(_) => return None,
        }
    };
    Some(RawQuote {
        sent_at_ms: convert::message_time(id)?,
        author: Some(author),
        from_me: quote.from_me,
        text: quote.text.clone(),
        has_attachments: quote.has_attachments,
    })
}

/// Our reaction to `target`, or its removal (Signal's removal names the emoji).
fn reaction_message(target: &Target, emoji: &str, remove: bool, sent_at_ms: u64) -> DataMessage {
    DataMessage {
        reaction: Some(data_message::Reaction {
            emoji: Some(emoji.to_owned()),
            remove: Some(remove),
            target_author_aci: Some(target.author.service_id_string()),
            target_author_aci_binary: Some(target.author.service_id_binary()),
            target_sent_timestamp: Some(target.sent_at_ms),
        }),
        timestamp: Some(sent_at_ms),
        ..Default::default()
    }
}

/// Deletes `target`, one of ours, for everyone.
fn delete_message(target: &Target, sent_at_ms: u64) -> DataMessage {
    DataMessage {
        delete: Some(data_message::Delete {
            target_sent_timestamp: Some(target.sent_at_ms),
        }),
        timestamp: Some(sent_at_ms),
        ..Default::default()
    }
}

/// `target`'s new text. The edit names the first version's sent time, also when the
/// message was edited before, and carries the quote again, or receivers drop it.
fn edit_message(
    target: &Target,
    text: &str,
    quote: Option<&RawQuote>,
    sent_at_ms: u64,
) -> EditMessage {
    EditMessage {
        target_sent_timestamp: Some(target.sent_at_ms),
        data_message: Some(DataMessage {
            body: Some(text.to_owned()),
            timestamp: Some(sent_at_ms),
            quote: quote.map(|raw| quote_proto(raw, &target.message)),
            ..Default::default()
        }),
    }
}

/// The sync that tells our other devices we deleted `target` for ourselves.
fn delete_for_me_sync(chat: &Chat, me: Aci, target: &Target) -> SyncMessage {
    let identifier = match chat {
        Chat::NoteToSelf => {
            conversation_identifier::Identifier::ThreadServiceId(me.service_id_string())
        }
        Chat::Direct(person) => {
            conversation_identifier::Identifier::ThreadServiceId(person.service_id_string())
        }
        Chat::Group(key) => conversation_identifier::Identifier::ThreadGroupId(
            convert::group_identifier(*key).to_vec(),
        ),
    };
    let deletes = delete_for_me::MessageDeletes {
        conversation: Some(ConversationIdentifier {
            identifier: Some(identifier),
        }),
        messages: vec![AddressableMessage {
            author: Some(addressable_message::Author::AuthorServiceId(
                target.author.service_id_string(),
            )),
            sent_timestamp: Some(target.sent_at_ms),
        }],
    };
    SyncMessage {
        content: Some(sync_message::Content::DeleteForMe(DeleteForMe {
            message_deletes: vec![deletes],
            ..Default::default()
        })),
        ..SyncMessage::with_padding(&mut rand::rng())
    }
}

#[cfg(test)]
mod tests {
    //! What we send must read back, on the other side, as the change we meant: these run
    //! our messages through the same parser the receive loop uses.

    use lunfa_core::{ChatId, MessageExtras, Quote};
    use presage::libsignal_service::content::ContentBody;

    use super::*;
    use crate::convert::tests::{ME, THEM, aci, content_to};
    use crate::convert::{Chat, change, text};

    const SENT: u64 = 1_000;
    const NOW: u64 = 2_000;

    fn message(from_me: bool) -> Message {
        let author = if from_me { aci(ME) } else { aci(THEM) };
        Message {
            id: convert::message_id(SENT, &author.into()).unwrap(),
            chat: ChatId::try_from(format!("aci:{THEM}")).unwrap(),
            from_me,
            sender_name: (!from_me).then(|| "Ana".to_owned()),
            text: "hola".into(),
            sent_at_ms: SENT,
            status: from_me.then_some(MessageStatus::Sent),
            attachments: Vec::new(),
            extras: MessageExtras::default(),
        }
    }

    fn target(from_me: bool) -> Target {
        Target {
            message: message(from_me),
            author: if from_me { aci(ME) } else { aci(THEM) },
            sent_at_ms: SENT,
        }
    }

    /// `body` as `THEM` receives it from us.
    fn as_they_get_it(body: ContentBody) -> crate::convert::Changed {
        change(&content_to(aci(ME), aci(THEM), body), aci(THEM)).expect("a change")
    }

    #[test]
    fn a_reaction_names_their_message_and_a_removal_too() {
        let theirs = target(false);
        let sent = reaction_message(&theirs, "👍", false, NOW);
        let got = as_they_get_it(ContentBody::DataMessage(sent));
        assert_eq!(got.target().as_ref(), Some(&theirs.message.id));
        let Changed::Reaction {
            emoji,
            author,
            sent_at_ms,
            chat,
            ..
        } = got
        else {
            panic!("{got:?}");
        };
        assert_eq!(emoji.as_deref(), Some("👍"));
        assert_eq!(author, ServiceId::Aci(aci(ME)));
        assert_eq!(sent_at_ms, NOW);
        assert_eq!(chat, Chat::Direct(aci(ME).into()), "their chat with us");

        let removed = reaction_message(&theirs, "👍", true, NOW + 1);
        assert!(matches!(
            as_they_get_it(ContentBody::DataMessage(removed)),
            Changed::Reaction { emoji: None, .. }
        ));
    }

    #[test]
    fn a_delete_names_our_message() {
        let ours = target(true);
        let got = as_they_get_it(ContentBody::DataMessage(delete_message(&ours, NOW)));
        assert_eq!(got.target().as_ref(), Some(&ours.message.id));
        assert!(matches!(
            got,
            Changed::Delete {
                sent_at_ms: NOW,
                ..
            }
        ));
    }

    #[test]
    fn an_edit_names_the_first_version_and_keeps_the_quote() {
        let theirs = message(false);
        let mut ours = target(true);
        ours.message.extras.quote = Some(Quote {
            message: Some(theirs.id.clone()),
            from_me: false,
            sender_name: Some("Ana".into()),
            text: "¿venís?".into(),
            has_attachments: false,
        });
        // Signal names the first version also when it was edited before.
        ours.message.extras.edited_at_ms = Some(SENT + 500);
        let quote = kept_quote(aci(ME), &ours.message);
        let edit = edit_message(&ours, "sí, voy", quote.as_ref(), NOW);
        let got = as_they_get_it(ContentBody::EditMessage(edit));
        assert_eq!(got.target().as_ref(), Some(&ours.message.id));
        let Changed::Edit { text: new, .. } = got else {
            panic!("{got:?}");
        };
        assert_eq!(new.body, "sí, voy");
        assert_eq!(new.sent_at_ms, NOW);
        let quote = new.quote.expect("the quote is kept");
        assert_eq!((quote.sent_at_ms, quote.author), (SENT, Some(aci(THEM))));
        assert_eq!(quote.text, "¿venís?");
    }

    #[test]
    fn a_reply_reads_back_with_its_quote() {
        let theirs = message(false);
        let raw = RawQuote {
            sent_at_ms: SENT,
            author: Some(aci(THEM)),
            from_me: false,
            text: theirs.text.clone(),
            has_attachments: false,
        };
        let reply = DataMessage {
            body: Some("dale".into()),
            timestamp: Some(NOW),
            quote: Some(quote_proto(&raw, &theirs)),
            ..Default::default()
        };
        let got = text(
            &content_to(aci(ME), aci(THEM), ContentBody::DataMessage(reply)),
            aci(THEM),
        )
        .expect("a text");
        let quote = got.quote.expect("quoted");
        assert_eq!(quote.sent_at_ms, SENT);
        assert_eq!(quote.author, Some(aci(THEM)));
        assert!(quote.from_me, "from where they stand, they wrote it");
        assert_eq!(quote.text, "hola");
    }

    #[test]
    fn only_our_sent_recent_live_messages_can_be_deleted_or_edited() {
        let window = DELETE_WINDOW_MS;
        assert!(check_ours(&message(true), NOW, window, "deleted").is_ok());
        let not = |m: &Message, now| check_ours(m, now, window, "deleted").unwrap_err().kind;
        let kind = lunfa_core::BackendErrorKind::NotAllowed;
        assert_eq!(not(&message(false), NOW), kind, "theirs");
        assert_eq!(not(&message(true), SENT + window + 1), kind, "too old");
        let mut gone = message(true);
        gone.extras.deleted = true;
        assert_eq!(not(&gone, NOW), kind, "deleted");
        let mut failed = message(true);
        failed.status = Some(MessageStatus::Failed);
        assert_eq!(not(&failed, NOW), kind, "never sent");
    }

    #[test]
    fn a_delete_for_us_names_the_chat_and_the_message() {
        let theirs = target(false);
        let sync = delete_for_me_sync(&Chat::Direct(aci(THEM).into()), aci(ME), &theirs);
        let Some(sync_message::Content::DeleteForMe(delete)) = sync.content else {
            panic!("{sync:?}");
        };
        let [deletes] = delete.message_deletes.as_slice() else {
            panic!("one chat");
        };
        assert_eq!(
            deletes.conversation,
            Some(ConversationIdentifier {
                identifier: Some(conversation_identifier::Identifier::ThreadServiceId(
                    aci(THEM).service_id_string()
                )),
            })
        );
        assert_eq!(
            deletes.messages,
            [AddressableMessage {
                author: Some(addressable_message::Author::AuthorServiceId(
                    aci(THEM).service_id_string()
                )),
                sent_timestamp: Some(SENT),
            }]
        );
    }
}
