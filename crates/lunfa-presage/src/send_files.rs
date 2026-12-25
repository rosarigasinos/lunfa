//! Sending photos and files (#35): the answer comes at once with the message `sending`;
//! the upload and the send run in the background, then the message is pushed as `sent`
//! or `failed`.
//!
//! presage's upload reports no progress, so there is none to show. A failed message is
//! not kept: it shows `failed` until the next start, and the bytes are not kept for a
//! retry.

use std::rc::Rc;

use lunfa_core::{
    AccountId, AttachmentId, AttachmentState, AttachmentSummary, BackendError, ChatId, Message,
    MessageId, MessageKind, MessageStatus, OutgoingFile, Update,
};
use presage::libsignal_service::sender::AttachmentSpec;
use presage::proto::DataMessage;
use tokio::sync::mpsc;

use crate::convert::{self, RawAttachment, RawQuote, Text};
use crate::live::Handle;
use crate::send::{Recipient, quote_proto, sent_message, shown_quote};
use crate::{PresageBackend, history, mirror, now_ms};

/// A file ready to upload, with what the message shows of it.
struct Upload {
    spec: AttachmentSpec,
    data: Vec<u8>,
    summary: AttachmentSummary,
}

impl PresageBackend {
    /// Sends `files` with `text` as their caption ([`lunfa_core::Backend::send_files`]),
    /// or one photo or video as view-once media (#38,
    /// [`lunfa_core::Backend::send_view_once`]): then nothing of it is kept here, as we
    /// can't open our own.
    pub(crate) async fn send_files(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        files: Vec<OutgoingFile>,
        quote: Option<&MessageId>,
        view_once: bool,
    ) -> Result<Message, BackendError> {
        let live = self.linked(account).await?;
        let recipient = live.recipient(chat)?;
        let quoted = match quote {
            Some(quote) => Some(self.quoted(account, &live, chat, quote).await?),
            None => None,
        };
        let sent_at_ms = now_ms()?;
        let timer = live.chat_timer(&recipient).await;
        let mut message = sent_message(
            &live,
            chat,
            text,
            sent_at_ms,
            quoted
                .as_ref()
                .map(|(raw, quoted)| shown_quote(raw, quoted)),
            timer,
        )?;
        let uploads = tokio::task::spawn_blocking(move || prepare(files))
            .await
            .map_err(|_| BackendError::new("reading the files stopped"))??;
        for upload in uploads.iter().filter(|_| !view_once) {
            // Shown at once, with no download: our own bytes, from memory.
            self.keep_sent(
                account,
                &message.id,
                &upload.summary.id,
                Rc::from(upload.data.as_slice()),
            );
        }
        message.status = Some(MessageStatus::Sending);
        if view_once {
            message.extras.view_once = true;
            message.extras.viewed = true;
        } else {
            message.attachments = uploads.iter().map(|u| u.summary.clone()).collect();
        }
        let sending = Text {
            view_once,
            ..text_of(&live, &recipient, text, sent_at_ms, &uploads)
        };
        let preview = history::preview(&sending);
        if live.app_db.borrow().is_some() {
            let sending = Text {
                quote: quoted.as_ref().map(|(raw, _)| raw.clone()),
                expire_timer_s: timer,
                ..sending
            };
            if live
                .side
                .send(mirror::Side::SendingFiles(sending))
                .await
                .is_err()
            {
                tracing::warn!(%account, "could not save the files being sent");
            }
        }
        self.push_chat_row(account, &live, &recipient.chat, chat, preview, sent_at_ms)
            .await;
        tracing::info!(%account, %chat, files = uploads.len(), "sending files");
        self.typing_ended(account, chat);

        let task = Background {
            account: account.clone(),
            live,
            recipient,
            message: message.clone(),
            quote: quoted.map(|(raw, quoted)| {
                let proto = quote_proto(&raw, &quoted);
                (raw, proto)
            }),
            updates: self.updates_tx.clone(),
            view_once,
        };
        tokio::task::spawn_local(task.run(uploads));
        Ok(message)
    }
}

/// The part of a files send that runs after the answer.
struct Background {
    account: AccountId,
    live: Handle,
    recipient: Recipient,
    /// The message as answered, `sending`.
    message: Message,
    quote: Option<(RawQuote, presage::proto::data_message::Quote)>,
    updates: mpsc::Sender<Update>,
    view_once: bool,
}

impl Background {
    async fn run(self, uploads: Vec<Upload>) {
        let Self {
            account,
            live,
            recipient,
            mut message,
            quote,
            updates,
            view_once,
        } = self;
        let outcome = send(
            &account,
            &live,
            &recipient,
            &message,
            quote.as_ref(),
            uploads,
            view_once,
        )
        .await;
        match outcome {
            Ok(saved) => {
                tracing::info!(%account, chat = %message.chat, view_once, "sent files");
                if view_once {
                    // presage keeps what it sent, pointer and key included: not ours to
                    // keep (#38).
                    forget_sent(&live, &recipient, message.sent_at_ms).await;
                }
                message.status = Some(MessageStatus::Sent);
                // With an app database, the mirror saves it with its pointers (so it
                // loads after a restart too), then pushes it.
                // This task can wait for room in the queue: a full one must not lose
                // the saved copy.
                let has_db = live.app_db.borrow().is_some();
                if has_db {
                    match live.side.send(mirror::Side::SentFiles(saved)).await {
                        Ok(()) => return,
                        Err(_) => tracing::warn!(
                            %account,
                            "could not hand sent files to the app database"
                        ),
                    }
                }
            }
            Err(err) => {
                tracing::warn!(%account, error = %err, "could not send files");
                message.status = Some(MessageStatus::Failed);
                let has_db = live.app_db.borrow().is_some();
                if has_db
                    && live
                        .side
                        .send(mirror::Side::FilesFailed(message.id.clone()))
                        .await
                        .is_err()
                {
                    tracing::warn!(%account, "could not mark the failed files send");
                }
            }
        }
        if updates
            .send(Update::MessageUpdated { account, message })
            .await
            .is_err()
        {
            tracing::debug!("the core stopped before the files were sent");
        }
    }
}

/// Uploads the files, then sends the message that points at them. Returns the message
/// as the mirror saves it.
async fn send(
    account: &AccountId,
    live: &Handle,
    recipient: &Recipient,
    message: &Message,
    quote: Option<&(RawQuote, presage::proto::data_message::Quote)>,
    uploads: Vec<Upload>,
    view_once: bool,
) -> Result<Text, BackendError> {
    let (specs, kept): (Vec<_>, Vec<_>) = uploads
        .into_iter()
        .map(|u| ((u.spec, u.data), u.summary))
        .unzip();
    let pointers = live
        .manager
        .upload_attachments(specs)
        .await
        .map_err(|err| BackendError::new(format!("uploading failed: {err}")))?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| BackendError::new(format!("uploading failed: {err}")))?;
    let raw: Vec<RawAttachment> = pointers
        .iter()
        .filter_map(convert::raw_attachment)
        .collect();
    if raw.len() != kept.len() {
        return Err(BackendError::new("the server gave an unusable upload"));
    }
    let data = DataMessage {
        body: Some(message.text.clone()).filter(|t| !t.is_empty()),
        timestamp: Some(message.sent_at_ms),
        attachments: pointers,
        quote: quote.map(|(_, proto)| proto.clone()),
        is_view_once: view_once.then_some(true),
        ..Default::default()
    };
    live.deliver(account, recipient.to, data, message.sent_at_ms)
        .await?;
    Ok(Text {
        chat: recipient.chat,
        author: live.me.into(),
        from_me: true,
        body: message.text.clone(),
        sent_at_ms: message.sent_at_ms,
        kind: MessageKind::Text,
        quote: quote.map(|(raw, _)| raw.clone()),
        mentions: Vec::new(),
        attachments: raw,
        expire_timer_s: message.extras.expire_timer_s,
        group_call: None,
        view_once,
    })
}

/// Deletes our sent view-once media from presage's store.
async fn forget_sent(live: &Handle, recipient: &Recipient, sent_at_ms: u64) {
    use presage::store::ContentsStore as _;
    let mut store = live.store().clone();
    let thread = recipient.chat.thread(live.me);
    if let Err(err) = store.delete_message(&thread, sent_at_ms).await {
        tracing::warn!(error = %err, "could not delete sent view-once media from the store");
    }
}

/// What the chat list says about this send, built as a received text would be.
fn text_of(
    live: &Handle,
    recipient: &Recipient,
    body: &str,
    sent_at_ms: u64,
    uploads: &[Upload],
) -> Text {
    Text {
        chat: recipient.chat,
        author: live.me.into(),
        from_me: true,
        body: body.to_owned(),
        sent_at_ms,
        kind: MessageKind::Text,
        quote: None,
        mentions: Vec::new(),
        attachments: uploads
            .iter()
            .map(|u| RawAttachment {
                content_type: u.summary.content_type.clone(),
                size_bytes: u.summary.size_bytes,
                width: u.summary.width,
                height: u.summary.height,
                blurhash: None,
                file_name: u.summary.file_name.clone(),
                voice_note: false,
                pointer: Vec::new(),
            })
            .collect(),
        expire_timer_s: None,
        group_call: None,
        view_once: false,
    }
}

/// The upload spec and the shown summary for each file. Pictures get their size in
/// pixels, which receivers use to lay the message out before the download.
fn prepare(files: Vec<OutgoingFile>) -> Result<Vec<Upload>, BackendError> {
    files
        .into_iter()
        .enumerate()
        .map(|(n, file)| {
            let id = AttachmentId::try_from(n.to_string())
                .map_err(|_| BackendError::new("could not build an attachment id (a bug)"))?;
            let is_image = file.content_type.starts_with("image/");
            let (width, height) = if is_image {
                image::ImageReader::new(std::io::Cursor::new(&file.data))
                    .with_guessed_format()
                    .ok()
                    .and_then(|r| r.into_dimensions().ok())
                    .map_or((None, None), |(w, h)| (Some(w), Some(h)))
            } else {
                (None, None)
            };
            // As Signal: pictures, videos and voice notes carry no file name (#61).
            let is_media = ["image/", "video/", "audio/"]
                .iter()
                .any(|p| file.content_type.starts_with(p));
            let file_name = (!is_media).then_some(file.file_name);
            let summary = AttachmentSummary {
                id,
                content_type: file.content_type.clone(),
                size_bytes: u64::try_from(file.data.len()).unwrap_or(u64::MAX),
                width,
                height,
                blurhash: None,
                file_name: file_name.clone(),
                voice_note: false,
                state: AttachmentState::Ready,
            };
            let spec = AttachmentSpec {
                content_type: file.content_type,
                length: file.data.len(),
                file_name,
                preview: None,
                voice_note: None,
                borderless: None,
                width,
                height,
                caption: None,
                blur_hash: None,
            };
            Ok(Upload {
                spec,
                data: file.data,
                summary,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, content_type: &str, data: Vec<u8>) -> OutgoingFile {
        OutgoingFile {
            file_name: name.to_owned(),
            content_type: content_type.to_owned(),
            data,
        }
    }

    #[test]
    fn pictures_get_their_size_and_lose_their_name() {
        let mut png = Vec::new();
        image::RgbImage::new(3, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let [picture, notes] = prepare(vec![
            file("IMG_2026-12-24_home.png", "image/png", png),
            file("notes.txt", "text/plain", b"hola".to_vec()),
        ])
        .unwrap()
        .try_into()
        .unwrap_or_else(|_| panic!("two uploads"));
        assert_eq!(
            (picture.spec.width, picture.spec.height),
            (Some(3), Some(2))
        );
        assert_eq!(picture.summary.width, Some(3));
        assert_eq!(picture.spec.file_name, None);
        assert_eq!(picture.summary.id.as_str(), "0");
        assert_eq!(notes.spec.file_name.as_deref(), Some("notes.txt"));
        assert_eq!(notes.spec.length, 4);
        assert_eq!(notes.summary.id.as_str(), "1");
        assert_eq!(notes.summary.width, None);
    }

    #[test]
    fn a_broken_picture_is_still_sent_without_a_size() {
        let [upload] = prepare(vec![file("a.jpg", "image/jpeg", b"not a jpeg".to_vec())])
            .unwrap()
            .try_into()
            .unwrap_or_else(|_| panic!("one upload"));
        assert_eq!(upload.spec.width, None);
        assert_eq!(upload.spec.content_type, "image/jpeg");
    }
}
