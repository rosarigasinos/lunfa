//! Forwarding a message ([`Command::ForwardMessage`]), as Signal does: the message's
//! text and files go as a new message of ours in each chat asked, each send checked as
//! any send there is. Built on the backend's own sends, so every rule that holds a send
//! (the allow-list, message requests, blocked people, admins-only groups, safety
//! numbers, the chat's timer) holds a forward too.
//!
//! [`Command::ForwardMessage`]: crate::Command::ForwardMessage

use crate::api::{ErrorCode, Event, FORWARD_MAX_CHATS, TEXT_MAX_CHARS};
use crate::backend::{Backend, OutgoingFile};
use crate::chat::{
    AttachmentVariant, ChatId, CommentFailed, ForwardFailed, ForwardSent, Message, MessageId,
    MessageKind,
};
use crate::engine::{backend_error, check_allowed};
use crate::guard::SendAllowList;
use crate::ids::AccountId;
use crate::ids::RequestId;

/// What one forward asks.
pub(crate) struct Forward {
    pub(crate) request_id: RequestId,
    pub(crate) account: AccountId,
    pub(crate) chat: ChatId,
    pub(crate) message: MessageId,
    pub(crate) to: Vec<ChatId>,
    pub(crate) comment: Option<String>,
}

/// Runs a forward: checks it, loads the message and its files once, then sends to each
/// chat in turn. New messages are pushed through `progress` as they go.
pub(crate) async fn forward<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    ask: Forward,
    progress: &mut dyn FnMut(Event),
) -> Event {
    let Forward {
        request_id,
        account,
        chat,
        message,
        to,
        comment,
    } = ask;
    if let Err(why) = check_targets(&to) {
        return invalid(request_id, why);
    }
    let comment = comment.filter(|c| !c.trim().is_empty());
    if comment
        .as_ref()
        .is_some_and(|c| c.chars().count() > TEXT_MAX_CHARS)
    {
        return invalid(
            request_id,
            format!("a comment has at most {TEXT_MAX_CHARS} characters"),
        );
    }
    let source = match backend.messages_from(&account, &chat, &message, 1).await {
        Ok(page) => match page.messages.into_iter().next() {
            Some(found) if found.id == message => found,
            _ => return not_found(request_id, &message),
        },
        Err(err) => return backend_error(request_id, err),
    };
    if let Err(why) = forwardable(&source) {
        return Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::NotAllowed,
            message: why.to_owned(),
        };
    }
    let text = plain_text(&source);
    let mut files = Vec::with_capacity(source.attachments.len());
    for attachment in &source.attachments {
        match backend
            .load_attachment(
                &account,
                &chat,
                &source.id,
                &attachment.id,
                AttachmentVariant::Full,
            )
            .await
        {
            Ok(bytes) => files.push(OutgoingFile {
                file_name: attachment
                    .file_name
                    .clone()
                    .unwrap_or_else(|| "attachment".to_owned()),
                content_type: bytes.content_type,
                data: bytes.data,
                // A forwarded voice note stays a voice note, as on the phones.
                voice_note: attachment.voice_note,
            }),
            // Nothing went anywhere yet: say why once.
            Err(err) => return backend_error(request_id, err),
        }
    }
    if files.is_empty() && text.trim().is_empty() {
        return Event::Error {
            request_id: Some(request_id),
            code: ErrorCode::NotAllowed,
            message: "this message has nothing to forward".to_owned(),
        };
    }

    let mut sent = Vec::new();
    let mut failed = Vec::new();
    for target in to {
        let answer = send_one(backend, allow, request_id, &account, &target, &text, &files).await;
        let new = match answer {
            Ok(new) => new,
            Err((code, why)) => {
                failed.push(ForwardFailed {
                    chat: target,
                    code,
                    message: why,
                });
                continue;
            }
        };
        let id = new.id.clone();
        progress(Event::MessageAdded {
            account: account.clone(),
            message: new,
        });
        // The comment follows; the forward stands even if it fails.
        let (mut comment_id, mut comment_failed) = (None, None);
        if let Some(comment) = &comment {
            match backend.send_text(&account, &target, comment).await {
                Ok(said) => {
                    comment_id = Some(said.id.clone());
                    progress(Event::MessageAdded {
                        account: account.clone(),
                        message: said,
                    });
                }
                Err(err) => {
                    tracing::warn!(%account, error = %err, "a forward's comment failed");
                    let (code, message) = why(backend_error(request_id, err));
                    comment_failed = Some(CommentFailed { code, message });
                }
            }
        }
        sent.push(ForwardSent {
            chat: target,
            message: id,
            comment: comment_id,
            comment_failed,
        });
    }
    tracing::info!(
        %account,
        sent = sent.len(),
        failed = failed.len(),
        "forwarded a message"
    );
    Event::Forwarded {
        request_id,
        account,
        chat,
        message,
        sent,
        failed,
    }
}

/// The forward to one chat: its checks, then the send.
async fn send_one<B: Backend>(
    backend: &B,
    allow: &SendAllowList,
    request_id: RequestId,
    account: &AccountId,
    target: &ChatId,
    text: &str,
    files: &[OutgoingFile],
) -> Result<Message, (ErrorCode, String)> {
    if let Some(refused) = check_allowed(backend, allow, request_id, account, target).await {
        return Err(why(refused));
    }
    let sent = if files.is_empty() {
        backend.send_text(account, target, text).await
    } else {
        backend
            .send_files(account, target, text, files.to_vec(), None)
            .await
    };
    sent.map_err(|err| why(backend_error(request_id, err)))
}

/// An error event's code and words.
fn why(event: Event) -> (ErrorCode, String) {
    match event {
        Event::Error { code, message, .. } => (code, message),
        other => (
            ErrorCode::Backend,
            format!("the send answered {}", <&str>::from(other.kind())),
        ),
    }
}

/// 1 to [`FORWARD_MAX_CHATS`] chats, each once.
fn check_targets(to: &[ChatId]) -> Result<(), String> {
    if to.is_empty() || to.len() > FORWARD_MAX_CHATS {
        return Err(format!("forward to 1 to {FORWARD_MAX_CHATS} chats"));
    }
    let mut seen = std::collections::BTreeSet::new();
    if to.iter().any(|chat| !seen.insert(chat)) {
        return Err("each chat once".to_owned());
    }
    Ok(())
}

/// Why `message` can't be forwarded, if so.
fn forwardable(message: &Message) -> Result<(), &'static str> {
    let extras = &message.extras;
    if extras.deleted {
        return Err("a deleted message can't be forwarded");
    }
    if extras.view_once {
        return Err("view-once media can't be forwarded");
    }
    match extras.kind {
        MessageKind::Text | MessageKind::StoryReply => Ok(()),
        MessageKind::Sticker => Err("stickers can't be forwarded yet"),
        // Group changes, calls, timer and safety-number notices; any new kind too, until
        // it is known to be a message.
        _ => Err("only messages can be forwarded, not notices"),
    }
}

/// The text with each mention's placeholder replaced by "@Name": the new chat may not
/// have the same people.
pub(crate) fn plain_text(message: &Message) -> String {
    let text = &message.text;
    if message.extras.mentions.is_empty() {
        return text.clone();
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut mentions: Vec<_> = message.extras.mentions.iter().collect();
    mentions.sort_by_key(|m| m.start);
    let mut out = Vec::with_capacity(units.len());
    let mut at = 0usize;
    for mention in mentions {
        let (Ok(start), Ok(length)) = (
            usize::try_from(mention.start),
            usize::try_from(mention.length),
        ) else {
            continue;
        };
        let end = start.saturating_add(length);
        if start < at || end > units.len() {
            continue;
        }
        out.extend_from_slice(units.get(at..start).unwrap_or_default());
        out.extend(format!("@{}", mention.name).encode_utf16());
        at = end;
    }
    out.extend_from_slice(units.get(at..).unwrap_or_default());
    String::from_utf16_lossy(&out)
}

fn invalid(request_id: RequestId, message: String) -> Event {
    Event::Error {
        request_id: Some(request_id),
        code: ErrorCode::InvalidCommand,
        message,
    }
}

fn not_found(request_id: RequestId, message: &MessageId) -> Event {
    Event::Error {
        request_id: Some(request_id),
        code: ErrorCode::NotFound,
        message: format!("no message {message}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{Mention, MessageExtras};

    fn with(text: &str, mentions: Vec<Mention>) -> Message {
        Message {
            id: MessageId::new_unchecked("m"),
            chat: ChatId::new_unchecked("c"),
            from_me: false,
            sender_name: None,
            text: text.to_owned(),
            sent_at_ms: 0,
            status: None,
            attachments: Vec::new(),
            extras: MessageExtras {
                mentions,
                ..MessageExtras::default()
            },
        }
    }

    fn mention(start: u32, name: &str) -> Mention {
        Mention {
            start,
            length: 1,
            name: name.to_owned(),
            is_me: false,
            recipient: None,
        }
    }

    #[test]
    fn mentions_become_plain_names() {
        let m = with(
            "hola \u{FFFC} y \u{FFFC} 🥩",
            vec![mention(9, "Lucía"), mention(5, "Ana")],
        );
        assert_eq!(plain_text(&m), "hola @Ana y @Lucía 🥩");
        let broken = with("x", vec![mention(9, "Nadie")]);
        assert_eq!(plain_text(&broken), "x");
    }

    #[test]
    fn targets_are_one_to_five_different_chats() {
        let chat = |n: u8| ChatId::new_unchecked(&format!("c{n}"));
        assert!(check_targets(&[]).is_err());
        assert!(check_targets(&(0..5).map(chat).collect::<Vec<_>>()).is_ok());
        assert!(check_targets(&(0..6).map(chat).collect::<Vec<_>>()).is_err());
        assert!(check_targets(&[chat(1), chat(1)]).is_err());
    }
}
