//! Sending photos and files (#35): the answer comes at once with the message `sending`;
//! the upload and the send run in the background, then the message is pushed as `sent`
//! or `failed`.
//!
//! While the files upload, [`Update::UploadProgress`] says how far they have gone, at most
//! every [`UPLOAD_PROGRESS_EVERY_MS`] (the hook is a patch in Lunfa's forks of presage and
//! libsignal-service-rs: docs/forks.md). A failed message is not kept: it shows `failed`
//! until the next start, and the bytes are not kept for a retry.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use lunfa_core::{
    AccountId, AttachmentId, AttachmentState, AttachmentSummary, BackendError, ChatId, Message,
    MessageId, MessageKind, MessageStatus, OutgoingFile, UPLOAD_PROGRESS_EVERY_MS, Update,
};
use presage::libsignal_service::sender::AttachmentSpec;
use presage::proto::DataMessage;
use tokio::sync::mpsc;

use crate::convert::{self, Chat, RawAttachment, RawQuote, Text};
use crate::live::Handle;
use crate::send::Reached;
use crate::send::{quote_proto, sent_message, shown_quote};
use crate::{PresageBackend, history, mirror};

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
        // Kept as it was asked for: it goes at that time, and fails visibly if it can't.
        let held = (!view_once)
            .then(|| self.take_held(account, chat, text, quote, true))
            .flatten();
        let sent_at_ms = match held {
            Some(at) => at,
            None => self.stamp()?,
        };
        let sent = Box::pin(self.send_files_at(
            &live, account, chat, text, files, quote, view_once, sent_at_ms,
        ))
        .await;
        if sent.is_err()
            && held.is_some()
            && let Some(id) = crate::convert::message_id(sent_at_ms, &live.me.into())
        {
            crate::outbox::failed(&live, account, &id).await;
        }
        sent
    }

    /// [`Self::send_files`] at `sent_at_ms`.
    #[allow(clippy::too_many_arguments)]
    async fn send_files_at(
        &self,
        live: &Handle,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        files: Vec<OutgoingFile>,
        quote: Option<&MessageId>,
        view_once: bool,
        sent_at_ms: u64,
    ) -> Result<Message, BackendError> {
        let live = live.clone();
        // Groups too (#255), if we may write there.
        let recipient = live.text_chat(chat).await?;
        let quoted = match quote {
            Some(quote) => Some(self.quoted(account, &live, chat, quote).await?),
            None => None,
        };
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
        self.push_chat_row(account, &live, &recipient, chat, preview, sent_at_ms)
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
    recipient: Chat,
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
            &updates,
        )
        .await;
        match outcome {
            Ok((saved, reached)) => {
                tracing::info!(%account, chat = %message.chat, view_once, "sent files");
                if view_once {
                    // presage keeps what it sent, pointer and key included: not ours to
                    // keep (#38).
                    forget_sent(&live, &recipient, message.sent_at_ms).await;
                }
                message.status = Some(MessageStatus::Sent);
                // In a group, who it reached (#255), as for a text.
                if let Some(reached) = &reached {
                    message.extras.group_delivery =
                        Some(crate::send::delivery(live.store(), reached).await);
                }
                let rows = reached.as_ref().map(crate::send::delivery_rows);
                // With an app database, the mirror saves it with its pointers (so it
                // loads after a restart too), then pushes it.
                // This task can wait for room in the queue: a full one must not lose
                // the saved copy.
                let has_db = live.app_db.borrow().is_some();
                if has_db {
                    match live.side.send(mirror::Side::SentFiles(saved, rows)).await {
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
    recipient: &Chat,
    message: &Message,
    quote: Option<&(RawQuote, presage::proto::data_message::Quote)>,
    uploads: Vec<Upload>,
    updates: &mpsc::Sender<Update>,
) -> Result<(Text, Option<Reached>), BackendError> {
    // Set on the message when it was made, before the upload started.
    let view_once = message.extras.view_once;
    let (specs, kept): (Vec<_>, Vec<_>) = uploads
        .into_iter()
        .map(|u| ((u.spec, u.data), u.summary))
        .unzip();
    let watch = Arc::new(UploadWatch::new(
        account,
        &message.chat,
        &message.id,
        specs.iter().map(|(spec, _)| spec.length),
        updates.clone(),
    ));
    // One upload per file, all at once, as presage's own upload_attachments does.
    let pointers =
        futures::future::join_all(specs.into_iter().enumerate().map(|(n, (spec, data))| {
            live.manager
                .upload_attachment_with_progress(spec, data, watch.hook(n))
        }))
        .await
        .into_iter()
        .map(|upload| match upload {
            Ok(Ok(pointer)) => Ok(pointer),
            Ok(Err(err)) => Err(BackendError::new(format!("uploading failed: {err}"))),
            Err(err) => Err(BackendError::new(format!("uploading failed: {err}"))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    watch.done().await;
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
    let reached = Box::pin(live.deliver_in(account, recipient, data, message.sent_at_ms)).await?;
    let text = Text {
        chat: *recipient,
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
    };
    Ok((text, reached))
}

/// Watches the uploads of one message's files and pushes [`Update::UploadProgress`].
///
/// libsignal-service-rs calls the hooks from inside the HTTP client, maybe on another
/// thread, so this only stores counts and `try_send`s: it never waits.
struct UploadWatch {
    account: AccountId,
    chat: ChatId,
    message: MessageId,
    /// Each file's upload: the bytes handed on so far, and the bytes it sends in all.
    /// Until its upload starts, a file counts its own size; the upload's total is a
    /// little more (padded and encrypted).
    files: Vec<(AtomicU64, AtomicU64)>,
    started: Instant,
    /// When the last update was pushed, in ms after `started`; `u64::MAX` before the first.
    pushed_at_ms: AtomicU64,
    updates: mpsc::Sender<Update>,
}

impl UploadWatch {
    fn new(
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        sizes: impl Iterator<Item = usize>,
        updates: mpsc::Sender<Update>,
    ) -> Self {
        Self {
            account: account.clone(),
            chat: chat.clone(),
            message: message.clone(),
            files: sizes
                .map(|size| {
                    let size = u64::try_from(size).unwrap_or(u64::MAX);
                    (AtomicU64::new(0), AtomicU64::new(size))
                })
                .collect(),
            started: Instant::now(),
            pushed_at_ms: AtomicU64::new(u64::MAX),
            updates,
        }
    }

    /// The hook for file `n`'s upload.
    fn hook(
        self: &Arc<Self>,
        n: usize,
    ) -> presage::libsignal_service::push_service::UploadProgress {
        let watch = Arc::clone(self);
        Arc::new(move |sent, total| watch.heard(n, sent, total))
    }

    /// File `n` has handed on `sent` of its `total` bytes: push the sum, unless one went
    /// out lately.
    fn heard(&self, n: usize, sent: u64, total: u64) {
        if let Some((file_sent, file_total)) = self.files.get(n) {
            file_sent.store(sent, Ordering::Relaxed);
            file_total.store(total, Ordering::Relaxed);
        }
        let now = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX - 1);
        let last = self.pushed_at_ms.load(Ordering::Relaxed);
        let due = last == u64::MAX || now.saturating_sub(last) >= UPLOAD_PROGRESS_EVERY_MS;
        // Only one hook pushes for each slot, if two hear at once.
        if due
            && self
                .pushed_at_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            // A full queue drops this one: the next, or the message's own update, follows.
            let _ = self.updates.try_send(self.update(false));
        }
    }

    /// All the files are uploaded: say so once, before the message goes out.
    async fn done(&self) {
        if self.updates.send(self.update(true)).await.is_err() {
            tracing::debug!("the core stopped while files were uploading");
        }
    }

    /// The progress of all the files together; `done` counts all of it as sent.
    fn update(&self, done: bool) -> Update {
        let sum = |pick: fn(&(AtomicU64, AtomicU64)) -> &AtomicU64| {
            self.files
                .iter()
                .map(|f| pick(f).load(Ordering::Relaxed))
                .fold(0u64, u64::saturating_add)
        };
        let total = sum(|f| &f.1);
        let sent = if done { total } else { sum(|f| &f.0) };
        Update::UploadProgress {
            account: self.account.clone(),
            chat: self.chat.clone(),
            message: self.message.clone(),
            sent_bytes: sent.min(total),
            total_bytes: total,
        }
    }
}

/// Deletes our sent view-once media from presage's store.
async fn forget_sent(live: &Handle, recipient: &Chat, sent_at_ms: u64) {
    use presage::store::ContentsStore as _;
    let mut store = live.store().clone();
    let thread = recipient.thread(live.me);
    if let Err(err) = store.delete_message(&thread, sent_at_ms).await {
        tracing::warn!(error = %err, "could not delete sent view-once media from the store");
    }
}

/// What the chat list says about this send, built as a received text would be.
fn text_of(
    live: &Handle,
    recipient: &Chat,
    body: &str,
    sent_at_ms: u64,
    uploads: &[Upload],
) -> Text {
    Text {
        chat: *recipient,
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
                gif: false,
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
                voice_note: file.voice_note,
                gif: false,
                state: AttachmentState::Ready,
            };
            let spec = AttachmentSpec {
                content_type: file.content_type,
                length: file.data.len(),
                file_name,
                preview: None,
                // libsignal-service-rs sets the pointer's VOICE_MESSAGE flag from this.
                voice_note: file.voice_note.then_some(true),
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
            voice_note: false,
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
    fn a_voice_note_carries_signal_s_voice_flag_and_no_name() {
        let mut note = file("voice-0a.m4a", "audio/aac", b"m4a".to_vec());
        note.voice_note = true;
        let [note, song] = prepare(vec![note, file("song.mp3", "audio/mpeg", b"mp3".to_vec())])
            .unwrap()
            .try_into()
            .unwrap_or_else(|_| panic!("two uploads"));
        // libsignal-service-rs turns this into AttachmentPointer flag VOICE_MESSAGE.
        assert_eq!(note.spec.voice_note, Some(true));
        assert!(note.summary.voice_note);
        assert_eq!(note.spec.file_name, None);
        assert_eq!(song.spec.voice_note, None);
        assert!(!song.summary.voice_note);
    }

    fn watch(sizes: &[usize]) -> (Arc<UploadWatch>, mpsc::Receiver<Update>) {
        let (tx, rx) = mpsc::channel(16);
        let watch = UploadWatch::new(
            &AccountId::try_from("acc-1").unwrap(),
            &ChatId::try_from("chat-1").unwrap(),
            &MessageId::try_from("msg-1").unwrap(),
            sizes.iter().copied(),
            tx,
        );
        (Arc::new(watch), rx)
    }

    fn progress(update: Update) -> (u64, u64) {
        match update {
            Update::UploadProgress {
                sent_bytes,
                total_bytes,
                message,
                ..
            } => {
                assert_eq!(message.as_str(), "msg-1");
                (sent_bytes, total_bytes)
            }
            other => panic!("expected upload progress, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn upload_progress_sums_the_files_and_waits_between_pushes() {
        let (watch, mut rx) = watch(&[1_000, 2_000]);
        let (first, second) = (watch.hook(0), watch.hook(1));
        // The first push goes at once, before the second file's upload has started: it
        // still counts its own size.
        first(100, 1_100);
        assert_eq!(progress(rx.try_recv().unwrap()), (100, 3_100));
        // The next ones wait their turn.
        second(200, 2_100);
        first(300, 1_100);
        assert!(rx.try_recv().is_err(), "pushed again too soon");
        watch.done().await;
        assert_eq!(progress(rx.try_recv().unwrap()), (3_200, 3_200));
    }

    #[tokio::test]
    async fn upload_progress_never_shows_more_than_all_of_it() {
        let (watch, mut rx) = watch(&[10]);
        watch.hook(0)(900, 600);
        assert_eq!(progress(rx.try_recv().unwrap()), (600, 600));
    }

    #[tokio::test]
    async fn upload_progress_pushes_again_after_the_pause() {
        let (watch, mut rx) = watch(&[100_000]);
        let hook = watch.hook(0);
        hook(10, 100_100);
        assert_eq!(progress(rx.try_recv().unwrap()).0, 10);
        tokio::time::sleep(std::time::Duration::from_millis(
            UPLOAD_PROGRESS_EVERY_MS + 20,
        ))
        .await;
        hook(20, 100_100);
        assert_eq!(progress(rx.try_recv().unwrap()).0, 20);
    }

    #[tokio::test]
    async fn a_full_queue_drops_progress_without_waiting() {
        let (tx, mut rx) = mpsc::channel(1);
        let watch = Arc::new(UploadWatch::new(
            &AccountId::try_from("acc-1").unwrap(),
            &ChatId::try_from("chat-1").unwrap(),
            &MessageId::try_from("msg-1").unwrap(),
            [10].into_iter(),
            tx.clone(),
        ));
        tx.try_send(watch.update(false)).unwrap();
        watch.hook(0)(5, 600);
        assert_eq!(progress(rx.try_recv().unwrap()).0, 0);
        assert!(rx.try_recv().is_err(), "the progress was dropped");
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
