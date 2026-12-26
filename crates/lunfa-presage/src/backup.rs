//! Importing Signal on-device backups (#45, `SPEC.md` "History: import and backups").
//!
//! Signal for Android, iOS and Desktop write them into a `SignalBackups` folder, one
//! `signal-backup-YYYY-MM-DD-HH-MM-SS` folder per backup, with three files:
//!
//! - `main`: the Backups.proto frames, encrypted as a Link & Sync archive is
//!   (`src/archive.rs`), with keys from the account's backup key and no forward-secrecy
//!   token. So the same importer reads it (`src/import.rs`).
//! - `metadata`: the backup id, encrypted with a key from the backup key. It tells at
//!   once whether the recovery key and the account fit, before the long HMAC pass.
//! - `files`: the media names the backup uses, in the shared `files/` folder next to
//!   the backups. Each attachment keeps where its file is there and its own key, and is
//!   read from it, decrypted in memory, when it is shown (`src/attachments.rs`). One the
//!   backup left out loads from the transit CDN as after Link & Sync, if it is there.
//!
//! The layout and the metadata's crypto follow Signal-Desktop
//! `ts/services/backups/util/localBackup.node.ts` (`verifyLocalBackupMetadata`) and
//! libsignal `rust/message-backup/src/proto/LocalBackup.proto` and
//! `rust/account-keys/src/backup.rs` (both AGPL-3.0-only, Signal Messenger, LLC).

use std::path::{Path, PathBuf};

use aes::cipher::{BlockCipherEncrypt as _, KeyInit as _};
use hkdf::Hkdf;
use lunfa_core::backup::{BackupFound, BackupInspected, BackupMedia, RecoveryKey};
use lunfa_core::db::AppDb;
use lunfa_core::{AccountId, BackendError, HistoryImport, HistoryImportFailure, Update};
use presage::libsignal_service::libsignal_account_keys::BackupKey;
use presage::libsignal_service::protocol::Aci;
use prost::Message as _;
use sha2::Sha256;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use crate::archive::{self, ArchiveKeys};
use crate::import::{self, ImportError, ImportReport};

/// One backup's folder name starts with this, then the time it was made.
const SNAPSHOT_PREFIX: &str = "signal-backup-";
/// The folder Signal keeps its backups in.
const BACKUPS_FOLDER: &str = "SignalBackups";
/// The metadata versions this reader knows (Desktop's `LOCAL_BACKUP_VERSION`).
const METADATA_VERSION: u32 = 1;
/// A metadata file is a few dozen bytes; anything much bigger is not one.
const METADATA_MAX_BYTES: u64 = 4096;
/// libsignal's label for the backup key, from the recovery key
/// (`BackupKey::derive_from_account_entropy_pool`).
const BACKUP_KEY_INFO: &[u8] = b"20240801_SIGNAL_BACKUP_KEY";
/// The backup id's IV length (Desktop's `LOCAL_BACKUP_BACKUP_ID_IV_LENGTH`).
const ID_IV_BYTES: usize = 12;

/// `LocalBackup.proto`'s `Metadata`, the fields Lunfa reads.
#[derive(Clone, PartialEq, prost::Message)]
struct Metadata {
    #[prost(uint32, tag = "1")]
    version: u32,
    #[prost(message, optional, tag = "2")]
    backup_id: Option<EncryptedBackupId>,
}

/// `Metadata.EncryptedBackupId`.
#[derive(Clone, PartialEq, prost::Message)]
struct EncryptedBackupId {
    /// 12 random bytes.
    #[prost(bytes = "vec", tag = "1")]
    iv: Vec<u8>,
    /// AES-256-CTR of the 16-byte backup id.
    #[prost(bytes = "vec", tag = "2")]
    encrypted_id: Vec<u8>,
}

/// A backup found in a folder, and the keys that open it.
pub(crate) struct Found {
    /// Its `main` file.
    pub(crate) main: PathBuf,
    /// The media folder the backups share, next to them.
    pub(crate) files: PathBuf,
    /// For the answer.
    pub(crate) found: BackupFound,
    /// The keys for `main`.
    pub(crate) keys: ArchiveKeys,
    /// Whether to copy the media into the database after the messages.
    pub(crate) media: BackupMedia,
}

impl std::fmt::Debug for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Found")
            .field("snapshot", &self.found.snapshot)
            .finish_non_exhaustive()
    }
}

/// Finds the newest backup in `folder` and checks that `key` opens it for `aci`.
/// Quick: reads the folder and the small metadata file only.
///
/// # Errors
///
/// `not_found` when there is no backup in `folder`; `not_allowed` when the key and the
/// account don't fit it; a failure when the folder can't be read.
pub(crate) async fn find(
    folder: &Path,
    key: &RecoveryKey,
    aci: &Aci,
    media: BackupMedia,
) -> Result<Found, BackendError> {
    let snapshot = newest_snapshot(folder).await?;
    let name = snapshot
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let backup_key = backup_key(key);
    let metadata = read_small(&snapshot.join("metadata")).await?;
    check_metadata(&metadata, &backup_key, aci)?;
    Ok(Found {
        main: snapshot.join("main"),
        files: media_folder(&snapshot),
        found: BackupFound { snapshot: name },
        keys: ArchiveKeys::derive(&backup_key, aci, None),
        media,
    })
}

/// The media folder the backups share, next to them.
fn media_folder(snapshot: &Path) -> PathBuf {
    snapshot
        .parent()
        .map_or_else(|| snapshot.join("files"), |backups| backups.join("files"))
}

/// Counts the photos and files of the newest backup in `folder` and their size
/// ([`lunfa_core::Command::InspectBackup`]). Needs no key: the list of media names
/// isn't encrypted.
///
/// # Errors
///
/// As [`find`], without the key's.
pub(crate) async fn inspect(folder: &Path) -> Result<BackupInspected, BackendError> {
    let snapshot = newest_snapshot(folder).await?;
    media::inspect(&snapshot, &media_folder(&snapshot)).await
}

/// Where an import reports: as [`Update::BackupImport`] for the UI.
pub(crate) struct Progress {
    pub(crate) updates: mpsc::Sender<Update>,
    pub(crate) account: AccountId,
}

impl Progress {
    /// Pushes one state, waiting for room: the end state must arrive.
    async fn report(&self, progress: HistoryImport) {
        let update = Update::BackupImport {
            account: self.account.clone(),
            progress,
        };
        if self.updates.send(update).await.is_err() {
            tracing::debug!("nobody reads updates any more");
        }
    }
}

/// Imports `found` into `db`, reporting `importing`, `copying_media` when it copies the
/// media, and then one end state.
/// Setting `stop` ends the decryption pass early (the task itself is aborted).
pub(crate) async fn run(
    found: Found,
    aci: Aci,
    db: AppDb,
    progress: Progress,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    progress
        .report(HistoryImport::Importing { messages: 0 })
        .await;
    let media = found.media;
    let ended = import_main(found, aci, &db, stop).await;
    let end = match ended {
        Ok(report) => {
            if media == BackupMedia::Copy {
                let copied = media::copy(&db, &progress).await;
                tracing::info!(
                    copied = copied.files,
                    left = copied.left,
                    "copied a Signal backup's media"
                );
            }
            tracing::info!(
                chats = report.chats,
                inserted = report.messages_inserted,
                merged = report.messages_merged,
                "imported a Signal backup"
            );
            HistoryImport::Done {
                chats: report.chats,
                messages: report
                    .messages_inserted
                    .saturating_add(report.messages_merged),
                skipped: report
                    .skipped
                    .values()
                    .fold(0, |sum, n| sum.saturating_add(*n)),
            }
        }
        Err(reason) => HistoryImport::Failed { reason },
    };
    progress.report(end).await;
}

async fn import_main(
    found: Found,
    aci: Aci,
    db: &AppDb,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<ImportReport, HistoryImportFailure> {
    let Found {
        main, keys, files, ..
    } = found;
    // The HMAC pass reads the whole file: off the core's thread.
    let compressed = tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&main).map_err(archive::ArchiveError::Decompress)?;
        archive::decrypt_unless(file, &keys, &stop)
    })
    .await
    .map_err(|_| HistoryImportFailure::Archive)?
    .map_err(|err| {
        tracing::warn!(error = %err, "could not read a Signal backup");
        HistoryImportFailure::Archive
    })?;
    import::import(compressed, aci, db, Some(&files))
        .await
        .map_err(|err| {
            tracing::warn!(error = %err, "could not import a Signal backup");
            match err {
                ImportError::Archive(_) => HistoryImportFailure::Archive,
                ImportError::Db(_) => HistoryImportFailure::NotSaved,
            }
        })
}

/// The backup folder to read: `folder` itself when it is one backup, otherwise the
/// newest backup in it (or in its `SignalBackups` folder).
async fn newest_snapshot(folder: &Path) -> Result<PathBuf, BackendError> {
    if is_snapshot(folder).await {
        return Ok(folder.to_path_buf());
    }
    let mut newest: Option<(String, PathBuf)> = None;
    for dir in [folder.to_path_buf(), folder.join(BACKUPS_FOLDER)] {
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !snapshot_name(&name) || newest.as_ref().is_some_and(|(n, _)| *n >= name) {
                continue;
            }
            if is_snapshot(&entry.path()).await {
                newest = Some((name, entry.path()));
            }
        }
    }
    match newest {
        Some((_, path)) => Ok(path),
        None if tokio::fs::metadata(folder).await.is_err() => Err(BackendError::not_found(
            "that folder isn't there or can't be read",
        )),
        None => Err(BackendError::not_found(
            "no Signal backup in that folder: pick the SignalBackups folder, or one signal-backup folder in it",
        )),
    }
}

/// Whether `name` is `signal-backup-YYYY-MM-DD-HH-MM-SS`.
fn snapshot_name(name: &str) -> bool {
    let Some(time) = name.strip_prefix(SNAPSHOT_PREFIX) else {
        return false;
    };
    let parts: Vec<&str> = time.split('-').collect();
    let widths = [4, 2, 2, 2, 2, 2];
    parts.len() == widths.len()
        && parts
            .iter()
            .zip(widths)
            .all(|(part, width)| part.len() == width && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `dir` holds one backup's `main` and `metadata` files.
async fn is_snapshot(dir: &Path) -> bool {
    let file = |name: &str| {
        let path = dir.join(name);
        async move { tokio::fs::metadata(path).await.is_ok_and(|m| m.is_file()) }
    };
    file("main").await && file("metadata").await
}

/// A small file's bytes, refusing a big one.
async fn read_small(path: &Path) -> Result<Vec<u8>, BackendError> {
    let unreadable = |_| BackendError::new("could not read the backup's metadata file");
    let meta = tokio::fs::metadata(path).await.map_err(unreadable)?;
    if !meta.is_file() || meta.len() > METADATA_MAX_BYTES {
        return Err(BackendError::new(
            "the backup's metadata file is not one Signal wrote",
        ));
    }
    tokio::fs::read(path).await.map_err(unreadable)
}

/// The backup key, from the recovery key, as libsignal derives it.
fn backup_key(key: &RecoveryKey) -> Zeroizing<[u8; 32]> {
    let mut out = Zeroizing::new([0_u8; 32]);
    // `expand` fails only when asked for more than 255 hash lengths.
    let _ = Hkdf::<Sha256>::new(None, key.as_bytes()).expand(BACKUP_KEY_INFO, out.as_mut_slice());
    out
}

/// Checks that the metadata's backup id is the one `backup_key` gives `aci`.
fn check_metadata(file: &[u8], backup_key: &[u8; 32], aci: &Aci) -> Result<(), BackendError> {
    let refused = || {
        BackendError::not_allowed(
            "this recovery key doesn't open that backup: check the key, and that the backup is this account's",
        )
    };
    let metadata = Metadata::decode(file)
        .map_err(|_| BackendError::new("the backup's metadata file is not one Signal wrote"))?;
    if metadata.version != METADATA_VERSION {
        return Err(BackendError::unsupported(format!(
            "this backup's format (version {}) is newer than Lunfa reads",
            metadata.version
        )));
    }
    let id = metadata.backup_id.ok_or_else(refused)?;
    let (Ok(iv), Ok(encrypted)) = (
        <[u8; ID_IV_BYTES]>::try_from(id.iv.as_slice()),
        <[u8; 16]>::try_from(id.encrypted_id.as_slice()),
    ) else {
        return Err(refused());
    };
    let key = BackupKey(*backup_key);
    let metadata_key = Zeroizing::new(key.derive_local_backup_metadata_key());
    let expected = key.derive_backup_id(aci);
    let stream = id_keystream(&metadata_key, &iv);
    let decrypted: Vec<u8> = stream.iter().zip(encrypted).map(|(k, c)| k ^ c).collect();
    if decrypted == expected.0 {
        Ok(())
    } else {
        Err(refused())
    }
}

/// The AES-256-CTR key stream over the one block a backup id takes: the IV, then a
/// 32-bit counter from 0. Wiped when dropped.
fn id_keystream(metadata_key: &[u8; 32], iv: &[u8; ID_IV_BYTES]) -> Zeroizing<[u8; 16]> {
    let cipher = aes::Aes256::new(&(*metadata_key).into());
    let mut counter = [0_u8; 16];
    for (to, from) in counter.iter_mut().zip(iv) {
        *to = *from;
    }
    let mut block = aes::Block::from(counter);
    cipher.encrypt_block(&mut block);
    Zeroizing::new(block.into())
}

mod frames;
mod media;
#[cfg(test)]
mod tests;
pub(crate) mod write;
