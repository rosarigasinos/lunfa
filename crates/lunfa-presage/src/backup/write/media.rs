//! The photos and files of a backup made from Lunfa (#45): each one Lunfa can read is
//! copied, encrypted, into the `files/` folder the account's backups share, and its
//! message points at that copy, as Signal's own on-device backups do.
//!
//! - A copy is named `hex(sha256(plaintextHash || localKey))`, in a folder named by its
//!   first two characters (Signal-Desktop `ts/services/backups/util/localBackup.node.ts`
//!   `getLocalBackupFileName`, AGPL-3.0-only, Signal Messenger, LLC); the import reads
//!   them back the same way (`src/import.rs`, `local_copy`).
//! - Each is encrypted as an attachment is (AES-256-CBC, then HMAC-SHA256), with a key
//!   derived from the account's media root key and the file's hash. The same file gets
//!   the same name in every backup, so a later backup reuses the copy an earlier one
//!   wrote instead of writing it again.
//! - One Lunfa can't read (gone from Signal's servers, too big) keeps what describes it,
//!   and Signal's transit copy if the message had one, so a phone may still download it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hkdf::Hkdf;
use lunfa_core::db::{ExportMessage, StoredAttachment};
use presage::libsignal_service::prelude::AttachmentIdentifier;
use prost::Message as _;
use rand::RngCore as _;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use super::super::frames::{
    FilePointer, GIF, LocatorInfo, MessageAttachment, VOICE_MESSAGE, locator_info::IntegrityCheck,
};
use crate::attachments::StoredPointer;

/// The biggest file a backup copies: as big as a video Lunfa plays.
pub(crate) const FILE_MAX_BYTES: u64 = lunfa_core::VIDEO_MAX_BYTES;
/// Mixed into each copy's key, so no other use of the media root key gives the same.
const KEY_INFO: &[u8] = b"Lunfa local backup file key";

/// Where a backup gets the bytes of its photos and files.
pub(crate) trait Source {
    /// The bytes of `file`, one of `message`'s; `None` when they can't be had now. One
    /// bigger than [`FILE_MAX_BYTES`] is not read.
    async fn bytes(&self, message: &ExportMessage, file: &StoredAttachment) -> Option<Vec<u8>>;
}

/// The `LocalBackup.proto` `FilesFrame` of a backup's `files` list.
#[derive(Clone, PartialEq, prost::Message)]
struct FilesFrame {
    #[prost(string, optional, tag = "1")]
    media_name: Option<String>,
}

/// The copies one backup uses, written into the shared `files/` folder as they come.
pub(super) struct Copies {
    folder: PathBuf,
    seed: Zeroizing<[u8; 32]>,
    names: BTreeSet<String>,
}

impl std::fmt::Debug for Copies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Copies")
            .field("names", &self.names.len())
            .finish_non_exhaustive()
    }
}

impl Copies {
    /// Copies into `folder` (the `SignalBackups/files` folder), keyed from the account's
    /// media root key.
    pub(super) fn new(folder: PathBuf, media_root_key: &[u8; 32]) -> Self {
        Self {
            folder,
            seed: Zeroizing::new(*media_root_key),
            names: BTreeSet::new(),
        }
    }

    /// How many files the backup holds a copy of.
    pub(super) fn len(&self) -> u64 {
        u64::try_from(self.names.len()).unwrap_or(u64::MAX)
    }

    /// The backup's `files` list: every copy it uses, one `FilesFrame` each.
    pub(super) fn list(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for name in &self.names {
            let frame = FilesFrame {
                media_name: Some(name.clone()),
            };
            out.extend(frame.encode_length_delimited_to_vec());
        }
        out
    }

    /// `file` as a backup holds it, with a copy of its bytes when `source` has them; the
    /// flag says whether it got one.
    ///
    /// # Errors
    ///
    /// When a copy can't be written: the backup would be missing it.
    pub(super) async fn attachment(
        &mut self,
        source: &impl Source,
        message: &ExportMessage,
        file: &StoredAttachment,
    ) -> std::io::Result<(MessageAttachment, bool)> {
        let summary = &file.summary;
        let stored = file
            .pointer
            .as_deref()
            .and_then(|bytes| StoredPointer::decode(bytes).ok());
        let bytes = if summary.size_bytes > FILE_MAX_BYTES {
            None
        } else {
            source
                .bytes(message, file)
                .await
                .filter(|b| u64::try_from(b.len()).is_ok_and(|len| len <= FILE_MAX_BYTES))
        };
        let (locator, copied) = match bytes {
            Some(bytes) => (self.copy(bytes, stored.as_ref()).await?, true),
            None => (transit_only(stored.as_ref()), false),
        };
        let pointer = FilePointer {
            content_type: Some(summary.content_type.clone()).filter(|t| !t.is_empty()),
            file_name: summary.file_name.clone().filter(|n| !n.is_empty()),
            width: summary.width,
            height: summary.height,
            blur_hash: summary.blurhash.clone().filter(|b| !b.is_empty()),
            locator_info: Some(locator),
        };
        Ok((
            MessageAttachment {
                pointer: Some(pointer),
                flag: if summary.voice_note {
                    VOICE_MESSAGE
                } else if summary.gif {
                    GIF
                } else {
                    0
                },
                was_downloaded: copied,
            },
            copied,
        ))
    }

    /// Writes a copy of `plaintext` (unless an earlier backup did) and says where it is.
    async fn copy(
        &mut self,
        plaintext: Vec<u8>,
        stored: Option<&StoredPointer>,
    ) -> std::io::Result<LocatorInfo> {
        let size = u32::try_from(plaintext.len()).unwrap_or(u32::MAX);
        let hash = Sha256::digest(&plaintext).to_vec();
        let local_key = self.local_key(&hash);
        let name = media_name(&hash, local_key.as_slice());
        let dir = self.folder.join(name.get(..2).unwrap_or_default());
        let path = dir.join(&name);
        if !already_there(&path, plaintext.len(), &local_key).await {
            tokio::fs::create_dir_all(&dir).await?;
            let key = Zeroizing::new(*local_key);
            let encrypted = tokio::task::spawn_blocking(move || {
                let mut iv = [0_u8; 16];
                rand::rng().fill_bytes(&mut iv);
                let mut data = plaintext;
                presage::libsignal_service::attachment_cipher::encrypt_in_place(
                    iv, *key, &mut data,
                );
                data
            })
            .await
            .map_err(|_| std::io::Error::other("encrypting a file stopped"))?;
            write_new(&dir, &name, &encrypted).await?;
        }
        self.names.insert(name);
        // The attachment's own key where Signal gave one: a phone that later uploads
        // the file to its media backup names it by that key, as for any message.
        let key = stored
            .and_then(|s| s.pointer.as_ref())
            .and_then(|p| p.key.clone())
            .filter(|k| k.len() == 64)
            .unwrap_or_else(|| local_key.to_vec());
        let (transit_cdn_key, transit_cdn_number) = transit(stored).unzip();
        Ok(LocatorInfo {
            key,
            size,
            transit_cdn_key,
            transit_cdn_number,
            local_key: Some(local_key.to_vec()),
            integrity_check: Some(IntegrityCheck::PlaintextHash(hash)),
        })
    }

    /// The key of a file's copy: the same for the same file in every backup of this
    /// account, and no use without the account's media root key.
    fn local_key(&self, hash: &[u8]) -> Zeroizing<[u8; 64]> {
        let mut okm = Zeroizing::new([0_u8; 64]);
        // 64 bytes is far below HKDF-SHA256's limit: expanding can't fail.
        let _ = Hkdf::<Sha256>::new(None, self.seed.as_slice())
            .expand_multi_info(&[KEY_INFO, hash], okm.as_mut_slice());
        okm
    }
}

/// A copy's name: `hex(sha256(plaintextHash || localKey))`.
fn media_name(hash: &[u8], local_key: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(hash);
    digest.update(local_key);
    digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether an earlier backup wrote this copy whole and intact: a regular file of the
/// size its encryption gives (IV, PKCS#7-padded blocks, MAC) whose MAC checks under
/// `key`. One cut off or damaged is written again, so a restore never meets it.
async fn already_there(path: &Path, plaintext_len: usize, key: &[u8; 64]) -> bool {
    let want = 16 + (plaintext_len / 16 + 1) * 16 + 32;
    let right_size = tokio::fs::symlink_metadata(path)
        .await
        .is_ok_and(|m| m.is_file() && usize::try_from(m.len()).is_ok_and(|len| len == want));
    if !right_size {
        return false;
    }
    let Ok(bytes) = tokio::fs::read(path).await else {
        return false;
    };
    let mac_key = Zeroizing::new(key.get(32..).unwrap_or_default().to_vec());
    tokio::task::spawn_blocking(move || mac_checks(&bytes, &mac_key, want))
        .await
        .unwrap_or(false)
}

/// Whether `bytes` (IV, ciphertext, MAC) are `want` long and end in their HMAC-SHA256.
fn mac_checks(bytes: &[u8], mac_key: &[u8], want: usize) -> bool {
    use hmac::{KeyInit as _, Mac as _};
    if bytes.len() != want {
        return false;
    }
    let Some((body, mac)) = bytes.split_at_checked(want.saturating_sub(32)) else {
        return false;
    };
    let Ok(mut check) = hmac::Hmac::<Sha256>::new_from_slice(mac_key) else {
        return false;
    };
    check.update(body);
    check.verify_slice(mac).is_ok()
}

/// Removes the hidden `.<name>.<random>.tmp` files a crash left in `files` (the
/// `SignalBackups/files` folder) when they are older than `age`; younger ones may be
/// another run's, still being written.
pub(super) async fn sweep_stale_temps(files: &Path, age: std::time::Duration) {
    let Ok(mut subs) = tokio::fs::read_dir(files).await else {
        return;
    };
    while let Ok(Some(sub)) = subs.next_entry().await {
        if !sub.file_type().await.is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(mut entries) = tokio::fs::read_dir(sub.path()).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !(name.starts_with('.') && name.ends_with(".tmp")) {
                continue;
            }
            let stale = entry
                .metadata()
                .await
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|elapsed| elapsed >= age);
            if stale && tokio::fs::remove_file(entry.path()).await.is_ok() {
                tracing::info!("removed a file copy an earlier backup didn't finish");
            }
        }
    }
}

/// Writes `bytes` as `dir/name` so it is never seen half-written: into a hidden file,
/// synced, then renamed over.
async fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let temp = dir.join(format!(".{name}.{:016x}.tmp", rand::rng().next_u64()));
    let written = async {
        let mut file = tokio::fs::File::create(&temp).await?;
        tokio::io::AsyncWriteExt::write_all(&mut file, bytes).await?;
        file.sync_all().await?;
        tokio::fs::rename(&temp, dir.join(name)).await
    }
    .await;
    if written.is_err() {
        let _ = tokio::fs::remove_file(&temp).await;
    }
    written
}

/// The transit-CDN copy Signal gave the message, if it has a key and number.
fn transit(stored: Option<&StoredPointer>) -> Option<(String, u32)> {
    let pointer = stored?.pointer.as_ref()?;
    let Some(AttachmentIdentifier::CdnKey(cdn_key)) = &pointer.attachment_identifier else {
        return None;
    };
    Some((cdn_key.clone(), pointer.cdn_number?)).filter(|(k, _)| !k.is_empty())
}

/// A file the backup has no copy of: Signal's transit copy when the message had one
/// with its key and digest, so a phone may still download it; otherwise nothing, which
/// Signal shows as a file it can't get.
pub(super) fn transit_only(stored: Option<&StoredPointer>) -> LocatorInfo {
    let none = LocatorInfo::default();
    let Some((transit_cdn_key, transit_cdn_number)) = transit(stored) else {
        return none;
    };
    let Some(pointer) = stored.and_then(|s| s.pointer.as_ref()) else {
        return none;
    };
    let key = pointer.key.clone().filter(|k| k.len() == 64);
    let digest = pointer.digest.clone().filter(|d| !d.is_empty());
    let hash = stored
        .and_then(|s| s.plaintext_hash.clone())
        .filter(|h| !h.is_empty());
    let (Some(key), Some(check)) = (
        key,
        hash.map(IntegrityCheck::PlaintextHash)
            .or(digest.map(IntegrityCheck::EncryptedDigest)),
    ) else {
        return none;
    };
    LocatorInfo {
        key,
        size: pointer.size.unwrap_or(0),
        transit_cdn_key: Some(transit_cdn_key),
        transit_cdn_number: Some(transit_cdn_number),
        local_key: None,
        integrity_check: Some(check),
    }
}
