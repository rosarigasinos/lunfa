//! A backup's photos and files (#45): counting them before an import
//! ([`lunfa_core::Command::InspectBackup`]) and copying them into the account's
//! encrypted database after its messages ([`lunfa_core::backup::BackupMedia::Copy`]), so
//! they stay when the backup folder is moved or deleted.
//!
//! The `files` list in each backup is a run of length-prefixed `FilesFrame`s, each one
//! media name, written as is (libsignal `rust/message-backup/src/proto/LocalBackup.proto`,
//! Signal-Desktop `ts/services/backups/util/localBackup.node.ts`
//! `writeLocalBackupFilesList`; both AGPL-3.0-only, Signal Messenger, LLC).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lunfa_core::backup::BackupInspected;
use lunfa_core::db::AppDb;
use lunfa_core::{
    ATTACHMENT_DATA_MAX_BYTES, BackendError, HistoryImport, MEDIA_PROGRESS_EVERY_MS,
    VIDEO_MAX_BYTES,
};
use prost::Message as _;

use super::Progress;
use crate::attachments::{self, StoredPointer};

/// A `files` list names one file in about 70 bytes: this is over a million of them.
const FILES_LIST_MAX_BYTES: u64 = 96 * 1024 * 1024;
/// Attachments read from the database at a time.
const PAGE: u32 = 200;

/// `LocalBackup.proto`'s `FilesFrame`.
#[derive(Clone, PartialEq, prost::Message)]
struct FilesFrame {
    #[prost(string, optional, tag = "1")]
    media_name: Option<String>,
}

/// Counts the photos and files of the backup in `snapshot`, in the media folder `files`
/// the backups share.
pub(crate) async fn inspect(
    snapshot: &Path,
    files: &Path,
) -> Result<BackupInspected, BackendError> {
    let snapshot_name = snapshot
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let list = snapshot.join("files");
    let files = files.to_path_buf();
    let mut inspected = tokio::task::spawn_blocking(move || count(&list, &files))
        .await
        .map_err(|_| BackendError::new("counting the backup's files stopped"))??;
    inspected.snapshot = snapshot_name;
    Ok(inspected)
}

fn count(list: &Path, files: &Path) -> Result<BackupInspected, BackendError> {
    let mut inspected = BackupInspected::default();
    for name in media_names(list)? {
        match std::fs::metadata(media_path(files, &name)) {
            Ok(meta) if meta.is_file() => {
                inspected.media_files = inspected.media_files.saturating_add(1);
                inspected.media_bytes = inspected.media_bytes.saturating_add(meta.len());
            }
            _ => inspected.missing_files = inspected.missing_files.saturating_add(1),
        }
    }
    Ok(inspected)
}

/// The media names in a backup's `files` list; none when it has no list.
fn media_names(list: &Path) -> Result<Vec<String>, BackendError> {
    let meta = match std::fs::metadata(list) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(BackendError::new(format!(
                "the backup can't be read: {err}"
            )));
        }
    };
    // Checked before opening: opening a FIFO would block until a writer came.
    if !meta.is_file() || meta.len() > FILES_LIST_MAX_BYTES {
        return Err(BackendError::new(
            "the backup's files list is not a file, or far too big",
        ));
    }
    let bytes = std::fs::read(list)
        .map_err(|err| BackendError::new(format!("the backup can't be read: {err}")))?;
    let mut rest = bytes.as_slice();
    let mut names = Vec::new();
    while !rest.is_empty() {
        let frame = FilesFrame::decode_length_delimited(&mut rest)
            .map_err(|_| BackendError::new("the backup's files list is damaged"))?;
        if let Some(name) = frame.media_name.filter(|n| media_name(n)) {
            names.push(name);
        }
    }
    Ok(names)
}

/// Whether `name` is a media name as backups write them: a hex SHA-256. Nothing else is
/// joined onto a path.
fn media_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Where a media name's file is: in a folder named by its first two characters.
fn media_path(files: &Path, name: &str) -> PathBuf {
    files.join(name.get(..2).unwrap_or_default()).join(name)
}

/// What a copy did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Copied {
    pub(crate) files: u64,
    pub(crate) left: u64,
}

/// Copies into `db` the bytes of every attachment that is read from a backup folder and
/// isn't kept yet, reporting [`HistoryImport::CopyingMedia`]. One that is too big for
/// the database or can't be read stays in the folder. Each copy is saved on its own,
/// so a stop keeps what was copied and a later import copies the rest.
pub(crate) async fn copy(db: &AppDb, progress: &Progress) -> Copied {
    let (total_files, total_bytes) = match totals(db).await {
        Ok(totals) => totals,
        Err(err) => {
            tracing::warn!(error = %err, "could not list the backup's attachments");
            return Copied::default();
        }
    };
    let mut state = HistoryImport::CopyingMedia {
        copied_files: 0,
        left_files: 0,
        total_files,
        copied_bytes: 0,
        total_bytes,
    };
    if total_files == 0 {
        return Copied::default();
    }
    progress.report(state).await;
    let every = Duration::from_millis(MEDIA_PROGRESS_EVERY_MS);
    let mut reported = Instant::now();
    let mut after = None;
    loop {
        let page = match db.unkept_attachments(after, PAGE).await {
            Ok(page) => page,
            Err(err) => {
                tracing::warn!(error = %err, "could not list the backup's attachments");
                break;
            }
        };
        let Some(last) = page.last() else { break };
        after = Some(last.at);
        for row in page {
            let Some(pointer) = in_folder(&row.pointer) else {
                continue;
            };
            let kept = keep(db, &row, &pointer).await;
            if let HistoryImport::CopyingMedia {
                copied_files,
                left_files,
                copied_bytes,
                ..
            } = &mut state
            {
                if kept {
                    *copied_files = copied_files.saturating_add(1);
                } else {
                    *left_files = left_files.saturating_add(1);
                }
                *copied_bytes = copied_bytes.saturating_add(row.size_bytes);
            }
            if reported.elapsed() >= every {
                progress.report(state).await;
                reported = Instant::now();
            }
        }
    }
    let HistoryImport::CopyingMedia {
        copied_files,
        left_files,
        ..
    } = state
    else {
        return Copied::default();
    };
    // The last one always goes, with what is left over: it says what stays behind.
    let end = HistoryImport::CopyingMedia {
        copied_files,
        left_files: total_files.saturating_sub(copied_files),
        total_files,
        copied_bytes: total_bytes,
        total_bytes,
    };
    progress.report(end).await;
    let _ = left_files;
    Copied {
        files: copied_files,
        left: total_files.saturating_sub(copied_files),
    }
}

/// How many attachments a copy would read from a backup folder, and their size.
async fn totals(db: &AppDb) -> Result<(u64, u64), lunfa_core::db::DbError> {
    let (mut files, mut bytes) = (0_u64, 0_u64);
    let mut after = None;
    loop {
        let page = db.unkept_attachments(after, PAGE).await?;
        let Some(last) = page.last() else { break };
        after = Some(last.at);
        for row in &page {
            if in_folder(&row.pointer).is_some() {
                files = files.saturating_add(1);
                bytes = bytes.saturating_add(row.size_bytes);
            }
        }
    }
    Ok((files, bytes))
}

/// The pointer, if the attachment is read from a backup folder.
fn in_folder(bytes: &[u8]) -> Option<StoredPointer> {
    StoredPointer::decode(bytes)
        .ok()
        .filter(|p| p.local_file.is_some())
}

/// Reads, checks and decrypts one attachment from the backup folder, in memory, and
/// keeps it in `db`; `false` if it stays in the folder.
async fn keep(db: &AppDb, row: &lunfa_core::db::UnkeptAttachment, pointer: &StoredPointer) -> bool {
    let max = if row.content_type.starts_with("video/") {
        VIDEO_MAX_BYTES
    } else {
        ATTACHMENT_DATA_MAX_BYTES
    };
    if row.size_bytes > max {
        return false;
    }
    let bytes = match attachments::read_local(pointer, row.size_bytes, max).await {
        Some(Ok(bytes)) => bytes,
        Some(Err(err)) => {
            tracing::info!(error = %err, "a backup's file can't be copied: it stays in the folder");
            return false;
        }
        None => return false,
    };
    match db
        .keep_attachment_data(&row.message, row.position, &bytes)
        .await
    {
        Ok(kept) => kept,
        Err(err) => {
            tracing::warn!(error = %err, "could not keep a backup's file");
            false
        }
    }
}
