//! Attachments' bytes ([`lunfa_core::Backend::load_attachment`], #166): fetched from
//! Signal's CDN when the UI first asks, checked, decrypted, and kept in memory only.
//!
//! - **What the app database keeps** for each attachment is a [`StoredPointer`]: Signal's
//!   `AttachmentPointer` (where it is on the CDN, its key, its plaintext size) plus how
//!   to check the bytes. Live messages carry a digest of the encrypted file; Link & Sync
//!   archives carry either that or a hash of the plaintext (`Backups.proto`,
//!   `FilePointer.LocatorInfo`). One of the two must match, or the bytes are refused.
//! - **Never on disk decrypted** (`CLAUDE.md`, D1): the bytes live in a small
//!   least-recently-used cache in memory ([`Cache`]), so opening a picture after its
//!   thumbnail doesn't fetch it twice. After a restart they are fetched again.
//! - **Thumbnails** are made here, off the async thread: decoded, scaled to at most
//!   [`THUMBNAIL_MAX_PX`] on the longest side and encoded as JPEG.
//! - **Where it can't be fetched:** an attachment with no pointer (the phone's archive
//!   had no CDN copy: Link & Sync uploads about 45 days of media) or one the CDN no
//!   longer has answers `not_found`, which the UI shows as "No longer available".

use std::collections::VecDeque;
use std::rc::Rc;

use futures::AsyncReadExt as _;
use lunfa_core::db::StoredAttachment;
use lunfa_core::{
    ATTACHMENT_DATA_MAX_BYTES, AccountId, AttachmentBytes, AttachmentId, AttachmentState,
    AttachmentVariant, BackendError, ChatId, MessageId, THUMBNAIL_MAX_PX, Update, VIDEO_MAX_BYTES,
};
use presage::libsignal_service::attachment_cipher::decrypt_in_place;
use presage::libsignal_service::prelude::PushService;
use presage::libsignal_service::push_service::ServiceError;
use presage::proto::AttachmentPointer;
use prost::Message as _;
use sha2::{Digest as _, Sha256};

use crate::PresageBackend;
use crate::accounts::slot_number;
use crate::timeline::read_failed;

/// How many decrypted bytes the in-memory cache keeps, all accounts together.
const CACHE_BYTES: usize = 64 << 20;
/// JPEG quality of thumbnails: small, and good enough at timeline size.
const THUMBNAIL_QUALITY: u8 = 80;

/// What the presage backend saves in `attachments.pointer` (see the module docs).
#[derive(Clone, PartialEq, prost::Message)]
#[prost(skip_debug)]
pub(crate) struct StoredPointer {
    /// Where the encrypted file is, its key and its plaintext size. `digest` is set when
    /// the sender gave one (a SHA-256 of the encrypted file).
    #[prost(message, optional, tag = "1")]
    pub(crate) pointer: Option<AttachmentPointer>,
    /// A SHA-256 of the plaintext, when the archive gave that instead of a digest.
    #[prost(bytes = "vec", optional, tag = "2")]
    pub(crate) plaintext_hash: Option<Vec<u8>>,
    /// From an on-device backup (#45): the encrypted file in the backup's media folder,
    /// read first while it is there. Never decrypted to disk.
    #[prost(string, optional, tag = "3")]
    pub(crate) local_file: Option<String>,
    /// That file's key (AES-256 then HMAC-SHA256, as an attachment's).
    #[prost(bytes = "vec", optional, tag = "4")]
    pub(crate) local_key: Option<Vec<u8>>,
}

impl std::fmt::Debug for StoredPointer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // It holds the attachment's key and CDN location: neither goes to a log.
        f.debug_struct("StoredPointer").finish_non_exhaustive()
    }
}

impl StoredPointer {
    /// The bytes for `NewAttachment::pointer`.
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        self.encode_to_vec()
    }
}

/// Decrypted attachments, newest use last, at most [`CACHE_BYTES`] in all.
#[derive(Default)]
pub(crate) struct Cache {
    entries: VecDeque<(CacheKey, Rc<[u8]>)>,
    bytes: usize,
}

type CacheKey = (AccountId, MessageId, AttachmentId);

impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cache")
            .field("entries", &self.entries.len())
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl Cache {
    fn get(&mut self, key: &CacheKey) -> Option<Rc<[u8]>> {
        let at = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(at)?;
        let bytes = Rc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(bytes)
    }

    /// Drops one account's entries for the messages `gone` picks.
    pub(crate) fn forget(&mut self, account: &AccountId, gone: impl Fn(&MessageId) -> bool) {
        let mut freed = 0;
        self.entries.retain(|((a, message, _), bytes)| {
            let keep = a != account || !gone(message);
            if !keep {
                freed += bytes.len();
            }
            keep
        });
        self.bytes -= freed;
    }

    fn insert(&mut self, key: CacheKey, bytes: Rc<[u8]>) {
        if bytes.len() > CACHE_BYTES {
            return;
        }
        if let Some(at) = self.entries.iter().position(|(k, _)| *k == key)
            && let Some((_, old)) = self.entries.remove(at)
        {
            self.bytes -= old.len();
        }
        self.bytes += bytes.len();
        self.entries.push_back((key, bytes));
        while self.bytes > CACHE_BYTES {
            let Some((_, old)) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= old.len();
        }
    }
}

impl PresageBackend {
    /// Keeps the bytes of a file we are sending, so it shows without a download. Too
    /// large ones are left to the download, as received ones are.
    pub(crate) fn keep_sent(
        &self,
        account: &AccountId,
        message: &MessageId,
        attachment: &AttachmentId,
        bytes: Rc<[u8]>,
    ) {
        if u64::try_from(bytes.len()).is_ok_and(|n| n <= ATTACHMENT_DATA_MAX_BYTES) {
            self.attachment_cache.borrow_mut().insert(
                (account.clone(), message.clone(), attachment.clone()),
                bytes,
            );
        }
    }

    /// An attachment's bytes ([`lunfa_core::Backend::load_attachment`]).
    pub(crate) async fn attachment_bytes(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
        variant: AttachmentVariant,
    ) -> Result<AttachmentBytes, BackendError> {
        self.bytes_up_to(
            account,
            chat,
            message,
            attachment,
            variant,
            Limit::Attachment,
        )
        .await
    }

    /// A video's whole bytes ([`lunfa_core::Backend::load_video`]), up to
    /// [`VIDEO_MAX_BYTES`].
    pub(crate) async fn video_bytes(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<AttachmentBytes, BackendError> {
        self.bytes_up_to(
            account,
            chat,
            message,
            attachment,
            AttachmentVariant::Full,
            Limit::Video,
        )
        .await
    }

    /// A video that plays while it downloads ([`lunfa_core::Backend::stream_video`],
    /// #238): only when its pointer has the sender's incremental MAC, and it isn't in
    /// memory or the app database already (then the whole of it is quicker). The
    /// download runs beside the command loop and fills the feed with checked bytes
    /// ([`crate::video_stream`]).
    pub(crate) async fn video_stream(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<Option<lunfa_core::StreamedVideo>, BackendError> {
        if slot_number(account).is_none() {
            return Err(BackendError::not_found(format!("no account {account}")));
        }
        let db = self.app_db_watch(account).borrow().clone();
        let Some(db) = db else {
            return Ok(None);
        };
        if db.is_view_once(message).await.map_err(read_failed)? {
            return Err(BackendError::not_allowed(
                "view-once media opens only with open_view_once",
            ));
        }
        let Some(stored) = db
            .attachment(chat, message, attachment)
            .await
            .map_err(read_failed)?
        else {
            return Ok(None);
        };
        let summary = &stored.summary;
        if !summary.content_type.starts_with("video/") || summary.size_bytes > VIDEO_MAX_BYTES {
            // load_video says why.
            return Ok(None);
        }
        let key = (account.clone(), message.clone(), attachment.clone());
        if self.attachment_cache.borrow_mut().get(&key).is_some()
            || db
                .attachment_data(message, attachment)
                .await
                .map_err(read_failed)?
                .is_some()
        {
            return Ok(None);
        }
        let Some(stored_pointer) = stored
            .pointer
            .as_deref()
            .and_then(|bytes| StoredPointer::decode(bytes).ok())
        else {
            return Ok(None);
        };
        let Some(pointer) = stored_pointer.pointer.clone() else {
            return Ok(None);
        };
        let (Some(macs), Some(chunk)) = (pointer.incremental_mac.as_deref(), pointer.chunk_size)
        else {
            return Ok(None);
        };
        let Ok(key) = <[u8; 64]>::try_from(pointer.key.as_deref().unwrap_or_default()) else {
            return Ok(None);
        };
        let Ok(size) = usize::try_from(summary.size_bytes) else {
            return Ok(None);
        };
        let Ok(opener) = crate::video_stream::Opener::new(
            &key,
            size,
            usize::try_from(chunk).unwrap_or(0),
            macs,
            pointer.digest.as_deref(),
            stored_pointer.plaintext_hash.as_deref(),
        ) else {
            return Ok(None);
        };
        let servers = self
            .linked(account)
            .await?
            .manager
            .registration_data()
            .signal_servers;
        let push = PushService::new(servers, None, crate::transfer::USER_AGENT);
        let feed = lunfa_core::media_server::VideoFeed::new(size);
        tokio::task::spawn_local(stream_into(
            push,
            pointer,
            opener,
            std::sync::Arc::clone(&feed),
        ));
        tracing::info!(%account, %attachment, "streaming a video");
        Ok(Some(lunfa_core::StreamedVideo {
            content_type: summary.content_type.clone(),
            feed,
        }))
    }

    /// [`Self::attachment_bytes`] under `limit`.
    async fn bytes_up_to(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
        variant: AttachmentVariant,
        limit: Limit,
    ) -> Result<AttachmentBytes, BackendError> {
        let (max, video_only) = match limit {
            Limit::Attachment => (ATTACHMENT_DATA_MAX_BYTES, false),
            Limit::Video => (VIDEO_MAX_BYTES, true),
        };
        if slot_number(account).is_none() {
            return Err(BackendError::not_found(format!("no account {account}")));
        }
        let db = self.app_db_watch(account).borrow().clone();
        let Some(db) = db else {
            return Err(BackendError::unsupported(
                "attachments load once the account's database is open; try again in a moment",
            ));
        };
        if db.is_view_once(message).await.map_err(read_failed)? {
            return Err(BackendError::not_allowed(
                "view-once media opens only with open_view_once",
            ));
        }
        let stored = db
            .attachment(chat, message, attachment)
            .await
            .map_err(read_failed)?
            .ok_or_else(|| BackendError::not_found(format!("no attachment {attachment}")))?;
        let summary = &stored.summary;
        if variant == AttachmentVariant::Thumbnail && !summary.is_image() {
            return Err(BackendError::unsupported(format!(
                "{attachment} is not an image, so it has no thumbnail"
            )));
        }
        if video_only && !summary.content_type.starts_with("video/") {
            return Err(BackendError::unsupported(format!(
                "{attachment} is not a video"
            )));
        }
        if summary.size_bytes > max {
            return Err(BackendError::too_large(format!(
                "{attachment} is {} MiB; at most {} MiB load here",
                summary.size_bytes >> 20,
                max >> 20
            )));
        }

        let key = (account.clone(), message.clone(), attachment.clone());
        let cached = self.attachment_cache.borrow_mut().get(&key);
        let bytes = match cached {
            Some(bytes) => bytes,
            None => {
                let fetched = self
                    .fetch(account, &db, message, attachment, &stored, max)
                    .await?;
                self.attachment_cache
                    .borrow_mut()
                    .insert(key, Rc::clone(&fetched));
                fetched
            }
        };
        match variant {
            AttachmentVariant::Full => Ok(AttachmentBytes {
                content_type: summary.content_type.clone(),
                data: bytes.to_vec(),
            }),
            AttachmentVariant::Thumbnail => {
                let bytes = bytes.to_vec();
                let data = tokio::task::spawn_blocking(move || thumbnail(&bytes))
                    .await
                    .map_err(|_| BackendError::new("making the thumbnail stopped"))??;
                Ok(AttachmentBytes {
                    content_type: "image/jpeg".to_owned(),
                    data,
                })
            }
        }
    }

    /// View-once media's bytes (#38), fetched and never cached: [`crate::view_once`]
    /// forgets them once answered.
    pub(crate) async fn view_once_bytes(
        &self,
        account: &AccountId,
        db: &lunfa_core::db::AppDb,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<AttachmentBytes, BackendError> {
        let stored = db
            .attachment(chat, message, attachment)
            .await
            .map_err(read_failed)?
            .ok_or_else(|| BackendError::not_found(format!("no attachment {attachment}")))?;
        if stored.summary.size_bytes > ATTACHMENT_DATA_MAX_BYTES {
            return Err(BackendError::too_large(format!(
                "this view-once media is {} MiB; at most {} MiB open here",
                stored.summary.size_bytes >> 20,
                ATTACHMENT_DATA_MAX_BYTES >> 20
            )));
        }
        let bytes = self
            .fetch(
                account,
                db,
                message,
                attachment,
                &stored,
                ATTACHMENT_DATA_MAX_BYTES,
            )
            .await?;
        Ok(AttachmentBytes {
            content_type: stored.summary.content_type.clone(),
            data: bytes.to_vec(),
        })
    }

    /// Downloads, checks and decrypts an attachment, and records the outcome in its row
    /// (pushed as [`Update::MessageUpdated`] when the state changes).
    async fn fetch(
        &self,
        account: &AccountId,
        db: &lunfa_core::db::AppDb,
        message: &MessageId,
        attachment: &AttachmentId,
        stored: &StoredAttachment,
        max: u64,
    ) -> Result<Rc<[u8]>, BackendError> {
        // An imported photo or file (#81) is kept in the database itself.
        if let Some(bytes) = db
            .attachment_data(message, attachment)
            .await
            .map_err(read_failed)?
        {
            return Ok(Rc::from(bytes));
        }
        let pointer = stored
            .pointer
            .as_deref()
            .and_then(|bytes| StoredPointer::decode(bytes).ok())
            .filter(|p| p.pointer.is_some() || p.local_file.is_some());
        let Some(pointer) = pointer else {
            return Err(BackendError::not_found(format!(
                "{attachment} can't be downloaded: Signal never gave this device a copy"
            )));
        };
        // An on-device backup's copy first: no network, and older media than the CDN
        // keeps. If it is gone (the backup was moved), the CDN copy, if any.
        let local = match read_local(&pointer, stored.summary.size_bytes, max).await {
            Some(Ok(bytes)) => Some(Ok(bytes)),
            Some(Err(err)) if pointer.pointer.is_none() => Some(Err(err)),
            Some(Err(err)) => {
                tracing::info!(error = %err, "the backup's copy can't be read: trying the CDN");
                None
            }
            None => None,
        };
        if let Some(outcome) = local {
            let state = match &outcome {
                Ok(_) => AttachmentState::Ready,
                Err(_) => AttachmentState::Failed,
            };
            if stored.summary.state != state {
                self.record_state(account, db, message, attachment, state)
                    .await;
            }
            return outcome.map(Rc::from);
        }
        let servers = self
            .linked(account)
            .await?
            .manager
            .registration_data()
            .signal_servers;
        let push = PushService::new(servers, None, crate::transfer::USER_AGENT);
        let outcome = download(push, &pointer, max).await;
        let state = match &outcome {
            Ok(_) => AttachmentState::Ready,
            Err(_) => AttachmentState::Failed,
        };
        if stored.summary.state != state {
            self.record_state(account, db, message, attachment, state)
                .await;
        }
        outcome.map(Rc::from)
    }

    /// Saves an attachment's new state and pushes its message again. Best effort: the
    /// bytes are answered either way.
    async fn record_state(
        &self,
        account: &AccountId,
        db: &lunfa_core::db::AppDb,
        message: &MessageId,
        attachment: &AttachmentId,
        state: AttachmentState,
    ) {
        let Ok(position) = attachment.as_str().parse::<u32>() else {
            return;
        };
        match db.set_attachment_state(message, position, state).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(err) => {
                tracing::warn!(error = %err, "could not save an attachment's state");
                return;
            }
        }
        match db.message(message).await {
            Ok(Some(message)) => {
                let update = Update::MessageUpdated {
                    account: account.clone(),
                    message,
                };
                if self.updates_tx.try_send(update).is_err() {
                    tracing::warn!("dropped a message update: the update queue is full");
                }
            }
            Ok(None) => {}
            Err(err) => tracing::warn!(error = %err, "could not read a message back"),
        }
    }
}

/// Where a backup made from Lunfa reads its photos and files (#45): kept in the
/// database, an imported backup's copy, or Signal's servers, one at a time. Nothing is
/// recorded in the attachment's row: the backup only reads.
pub(crate) struct ForBackup {
    pub(crate) db: lunfa_core::db::AppDb,
    pub(crate) servers: presage::libsignal_service::configuration::SignalServers,
}

impl crate::backup::write::Source for ForBackup {
    async fn bytes(
        &self,
        message: &lunfa_core::db::ExportMessage,
        file: &StoredAttachment,
    ) -> Option<Vec<u8>> {
        use crate::backup::write::FILE_MAX_BYTES;
        let attachment = &file.summary.id;
        match self.db.attachment_data(&message.id, attachment).await {
            Ok(Some(bytes)) => return Some(bytes),
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(error = %err, "could not read a kept file for a backup");
                return None;
            }
        }
        let stored = file
            .pointer
            .as_deref()
            .and_then(|bytes| StoredPointer::decode(bytes).ok())?;
        let size = file.summary.size_bytes;
        if let Some(read) = read_local(&stored, size, FILE_MAX_BYTES).await {
            match read {
                Ok(bytes) => return Some(bytes),
                Err(err) => tracing::info!(error = %err, "a backup's copy can't be read"),
            }
        }
        stored.pointer.as_ref()?;
        let push = PushService::new(self.servers, None, crate::transfer::USER_AGENT);
        match download(push, &stored, FILE_MAX_BYTES).await {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                tracing::info!(error = %err, "a file for the backup can't be downloaded");
                None
            }
        }
    }
}

/// Reads an on-device backup's copy of an attachment, checks it against its plaintext
/// hash and decrypts it, in memory; `None` when the pointer has no such copy.
pub(crate) async fn read_local(
    stored: &StoredPointer,
    size: u64,
    max: u64,
) -> Option<Result<Vec<u8>, BackendError>> {
    let path = stored.local_file.clone()?;
    Some(read_local_file(path, stored, size, max).await)
}

async fn read_local_file(
    path: String,
    stored: &StoredPointer,
    size: u64,
    max: u64,
) -> Result<Vec<u8>, BackendError> {
    use tokio::io::AsyncReadExt as _;
    let key: [u8; 64] = stored
        .local_key
        .as_deref()
        .and_then(|k| k.try_into().ok())
        .ok_or_else(|| BackendError::new("the backup's copy has no key"))?;
    let Some(hash) = stored.plaintext_hash.clone() else {
        return Err(BackendError::new(
            "the backup's copy has no hash to check it against",
        ));
    };
    let gone = |_| {
        BackendError::not_found("the backup's copy of this file is gone (was the backup moved?)")
    };
    // As for a download: padding, an IV, a block and a MAC on top, nothing much more.
    let limit = size.min(max).saturating_add(size / 8).saturating_add(4096);
    // Checked before opening: opening a FIFO (or a device) would block until a writer
    // came. A symlink to a regular file is harmless: the key and hash still decide.
    let meta = tokio::fs::metadata(&path).await.map_err(gone)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(BackendError::new(
            "the backup's copy is larger than it should be, or not a file",
        ));
    }
    let file = tokio::fs::File::open(&path).await.map_err(gone)?;
    let meta = file.metadata().await.map_err(gone)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(BackendError::new(
            "the backup's copy is larger than it should be",
        ));
    }
    let mut ciphertext = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(limit.saturating_add(1))
        .read_to_end(&mut ciphertext)
        .await
        .map_err(gone)?;
    if u64::try_from(ciphertext.len()).map_or(true, |len| len > limit) {
        return Err(BackendError::new(
            "the backup's copy is larger than it should be",
        ));
    }
    tokio::task::spawn_blocking(move || open(key, ciphertext, size, None, Some(&hash)))
        .await
        .map_err(|_| BackendError::new("decrypting the attachment stopped"))?
}

/// Which bytes a load may answer.
#[derive(Debug, Clone, Copy)]
enum Limit {
    /// Any attachment, up to [`ATTACHMENT_DATA_MAX_BYTES`].
    Attachment,
    /// A video, up to [`VIDEO_MAX_BYTES`].
    Video,
}

/// Downloads a video for [`PresageBackend::video_stream`], handing each checked piece
/// to `feed`; a failed check or download fails it.
async fn stream_into(
    mut push: PushService,
    pointer: AttachmentPointer,
    mut opener: crate::video_stream::Opener,
    feed: std::sync::Arc<lunfa_core::media_server::VideoFeed>,
) {
    let fail = |why: &dyn std::fmt::Display| {
        tracing::warn!(reason = %why, "a streamed video stopped");
        feed.fail();
    };
    let mut download = match push.get_attachment(&pointer).await {
        Ok(download) => download,
        Err(err) => return fail(&format!("the download did not start: {err}")),
    };
    let mut piece = vec![0_u8; 64 * 1024];
    loop {
        let n = match download.stream.read(&mut piece).await {
            Ok(n) => n,
            Err(err) => return fail(&format!("the download failed: {err}")),
        };
        if n == 0 {
            break;
        }
        match opener.update(piece.get(..n).unwrap_or_default()) {
            Ok(plain) => {
                if !feed.push(&plain) {
                    tracing::debug!("a streamed video was closed before it finished");
                    return;
                }
            }
            Err(err) => return fail(&err),
        }
    }
    match opener.finish() {
        Ok(rest) => {
            feed.push(&rest);
            feed.finish();
            tracing::info!("a streamed video is in");
        }
        Err(err) => fail(&err),
    }
}

/// Downloads the encrypted file, checks it against the pointer's digest or plaintext
/// hash, and decrypts it.
async fn download(
    mut push: PushService,
    stored: &StoredPointer,
    max: u64,
) -> Result<Vec<u8>, BackendError> {
    let Some(pointer) = &stored.pointer else {
        return Err(BackendError::not_found("the attachment has no pointer"));
    };
    let key: [u8; 64] = pointer
        .key
        .as_deref()
        .and_then(|k| k.try_into().ok())
        .ok_or_else(|| BackendError::new("the attachment's key is not 64 bytes"))?;
    if pointer.digest.is_none() && stored.plaintext_hash.is_none() {
        return Err(BackendError::new(
            "the attachment has neither a digest nor a hash to check it against",
        ));
    }
    let size = u64::from(pointer.size.unwrap_or(0));
    // The encrypted file adds Signal's padding (at most about 5%), an IV, a block of
    // PKCS#7 padding and a MAC. Anything much bigger is not this attachment.
    let limit = size.min(max).saturating_add(size / 8).saturating_add(4096);

    let download = push
        .get_attachment(pointer)
        .await
        .map_err(|err| match err {
            ServiceError::NotFoundError => {
                BackendError::not_found("Signal's servers no longer have this attachment")
            }
            other => BackendError::new(format!("downloading the attachment failed: {other}")),
        })?;
    if download.content_length.is_some_and(|len| len > limit) {
        return Err(BackendError::new(
            "the attachment on the server is larger than it should be",
        ));
    }
    let mut ciphertext = Vec::new();
    download
        .stream
        .take(limit.saturating_add(1))
        .read_to_end(&mut ciphertext)
        .await
        .map_err(|err| BackendError::new(format!("downloading the attachment failed: {err}")))?;
    if u64::try_from(ciphertext.len()).map_or(true, |len| len > limit) {
        return Err(BackendError::new(
            "the attachment on the server is larger than it should be",
        ));
    }

    let digest = pointer.digest.clone();
    let plaintext_hash = stored.plaintext_hash.clone();
    tokio::task::spawn_blocking(move || {
        open(
            key,
            ciphertext,
            size,
            digest.as_deref(),
            plaintext_hash.as_deref(),
        )
    })
    .await
    .map_err(|_| BackendError::new("decrypting the attachment stopped"))?
}

/// Checks and decrypts a downloaded attachment: the digest of the encrypted file, or
/// the hash of the plaintext, must match; Signal's padding past `size` is cut.
fn open(
    key: [u8; 64],
    mut ciphertext: Vec<u8>,
    size: u64,
    digest: Option<&[u8]>,
    plaintext_hash: Option<&[u8]>,
) -> Result<Vec<u8>, BackendError> {
    let mismatch = || BackendError::new("the attachment does not match its checksum");
    if let Some(digest) = digest
        && Sha256::digest(&ciphertext).as_slice() != digest
    {
        return Err(mismatch());
    }
    decrypt_in_place(key, &mut ciphertext)
        .map_err(|_| BackendError::new("the attachment did not decrypt"))?;
    if let Ok(size) = usize::try_from(size)
        && size < ciphertext.len()
    {
        ciphertext.truncate(size);
    }
    if let Some(hash) = plaintext_hash
        && Sha256::digest(&ciphertext).as_slice() != hash
    {
        return Err(mismatch());
    }
    Ok(ciphertext)
}

/// A JPEG at most [`THUMBNAIL_MAX_PX`] on its longest side, upright.
fn thumbnail(bytes: &[u8]) -> Result<Vec<u8>, BackendError> {
    use image::ImageDecoder as _;

    let unsupported = |_| BackendError::unsupported("this picture's format can't be shown");
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| BackendError::unsupported("this picture's format can't be shown"))?
        .into_decoder()
        .map_err(unsupported)?;
    let orientation = decoder.orientation().ok();
    let mut picture = image::DynamicImage::from_decoder(decoder).map_err(unsupported)?;
    if let Some(orientation) = orientation {
        picture.apply_orientation(orientation);
    }
    let small = if picture.width().max(picture.height()) > THUMBNAIL_MAX_PX {
        picture.thumbnail(THUMBNAIL_MAX_PX, THUMBNAIL_MAX_PX)
    } else {
        picture
    };
    let mut jpeg = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, THUMBNAIL_QUALITY);
    small
        .into_rgb8()
        .write_with_encoder(encoder)
        .map_err(|err| BackendError::new(format!("could not make the thumbnail: {err}")))?;
    Ok(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encrypt(plain: &[u8], key: [u8; 64]) -> Vec<u8> {
        let mut bytes = plain.to_vec();
        presage::libsignal_service::attachment_cipher::encrypt_in_place([7; 16], key, &mut bytes);
        bytes
    }

    #[test]
    fn open_checks_the_digest_cuts_the_padding_and_decrypts() {
        let key = [3; 64];
        let mut padded = b"una foto".to_vec();
        padded.extend([0; 24]);
        let ciphertext = encrypt(&padded, key);
        let digest = Sha256::digest(&ciphertext).to_vec();
        let plain = open(key, ciphertext.clone(), 8, Some(&digest), None).unwrap();
        assert_eq!(plain, b"una foto");

        let mut tampered = ciphertext;
        if let Some(last) = tampered.last_mut() {
            *last ^= 1;
        }
        assert!(open(key, tampered, 8, Some(&digest), None).is_err());
    }

    #[test]
    fn open_checks_the_plaintext_hash_when_there_is_no_digest() {
        let key = [5; 64];
        let ciphertext = encrypt(b"otra foto", key);
        let hash = Sha256::digest(b"otra foto").to_vec();
        assert_eq!(
            open(key, ciphertext.clone(), 9, None, Some(&hash)).unwrap(),
            b"otra foto"
        );
        let wrong = Sha256::digest(b"another").to_vec();
        assert!(open(key, ciphertext, 9, None, Some(&wrong)).is_err());
    }

    #[test]
    fn the_wrong_key_does_not_decrypt() {
        let ciphertext = encrypt(b"secreto", [1; 64]);
        let hash = Sha256::digest(b"secreto").to_vec();
        assert!(open([2; 64], ciphertext, 7, None, Some(&hash)).is_err());
    }

    #[test]
    fn thumbnails_are_small_upright_jpegs() {
        let wide = image::RgbImage::from_pixel(1200, 300, image::Rgb([200, 100, 50]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(wide)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let jpeg = thumbnail(&png).unwrap();
        let small = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((small.width(), small.height()), (THUMBNAIL_MAX_PX, 128));
        assert_eq!(
            image::guess_format(&jpeg).unwrap(),
            image::ImageFormat::Jpeg
        );
        assert_eq!(
            thumbnail(b"not a picture").unwrap_err().kind,
            lunfa_core::BackendErrorKind::Unsupported
        );
    }

    #[test]
    fn the_cache_drops_the_least_recently_used_past_its_budget() {
        let key = |n: u32| {
            (
                AccountId::try_from("acc-1").unwrap(),
                MessageId::try_from(format!("{n}:aci:ana")).unwrap(),
                AttachmentId::try_from("0").unwrap(),
            )
        };
        let big = || Rc::<[u8]>::from(vec![0_u8; CACHE_BYTES / 3]);
        let mut cache = Cache::default();
        cache.insert(key(1), big());
        cache.insert(key(2), big());
        cache.insert(key(3), big());
        assert!(cache.get(&key(1)).is_some());
        cache.insert(key(4), big());
        assert!(cache.get(&key(2)).is_none(), "the least recently used goes");
        assert!(cache.get(&key(1)).is_some());
        assert!(cache.bytes <= CACHE_BYTES);
        // Too big to keep at all.
        cache.insert(key(5), Rc::from(vec![0_u8; CACHE_BYTES + 1]));
        assert!(cache.get(&key(5)).is_none());
    }

    #[test]
    fn forgetting_a_message_drops_only_its_bytes() {
        let key = |account: &str, n: u32| {
            (
                AccountId::try_from(account).unwrap(),
                MessageId::try_from(format!("{n}:aci:ana")).unwrap(),
                AttachmentId::try_from("0").unwrap(),
            )
        };
        let bytes = || Rc::<[u8]>::from(vec![1_u8; 10]);
        let mut cache = Cache::default();
        cache.insert(key("acc-1", 1), bytes());
        cache.insert(key("acc-1", 2), bytes());
        cache.insert(key("acc-2", 1), bytes());
        let gone = MessageId::try_from("1:aci:ana").unwrap();
        cache.forget(&AccountId::try_from("acc-1").unwrap(), |id| *id == gone);
        assert!(cache.get(&key("acc-1", 1)).is_none());
        assert!(cache.get(&key("acc-1", 2)).is_some());
        assert!(
            cache.get(&key("acc-2", 1)).is_some(),
            "another account's is kept"
        );
        assert_eq!(cache.bytes, 20);
    }

    #[test]
    fn a_stored_pointer_round_trips_and_never_prints_its_key() {
        let stored = StoredPointer {
            pointer: Some(AttachmentPointer {
                key: Some(vec![9; 64]),
                cdn_number: Some(3),
                ..AttachmentPointer::default()
            }),
            plaintext_hash: Some(vec![1; 32]),
            local_file: Some("/backups/files/ab/abcd".to_owned()),
            local_key: Some(vec![8; 64]),
        };
        let back = StoredPointer::decode(stored.to_bytes().as_slice()).unwrap();
        assert_eq!(back, stored);
        assert!(!format!("{stored:?}").contains('9'));
    }
}
