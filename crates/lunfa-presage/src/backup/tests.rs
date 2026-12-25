//! A made-up `SignalBackups` folder, encrypted as Signal-Desktop writes one.

use lunfa_core::ChatSummary;
use presage::libsignal_service::attachment_cipher::encrypt_in_place;

use super::*;
use crate::import::tests::{me, open, sample};

const KEY: &str = "abcd0123efgh4567ijkl89mnopqrstuvwxyz0123456789abcdefghijklmnopqr";
const NEWEST: &str = "signal-backup-2026-12-20-10-00-00";

fn recovery_key(text: &str) -> RecoveryKey {
    RecoveryKey::new(text.to_owned()).unwrap()
}

/// `metadata` for `aci` under `key`, as Desktop's `writeLocalBackupMetadata` makes it.
fn metadata(key: &RecoveryKey, aci: &Aci) -> Vec<u8> {
    let backup_key = BackupKey(*backup_key(key));
    let iv = [9_u8; ID_IV_BYTES];
    let cipher =
        aes::Aes256::new_from_slice(&backup_key.derive_local_backup_metadata_key()).unwrap();
    let mut counter = [0_u8; 16];
    counter[..ID_IV_BYTES].copy_from_slice(&iv);
    let mut block = aes::Block::from(counter);
    cipher.encrypt_block(&mut block);
    let id = backup_key.derive_backup_id(aci);
    Metadata {
        version: METADATA_VERSION,
        backup_id: Some(EncryptedBackupId {
            iv: iv.to_vec(),
            encrypted_id: block.iter().zip(id.0).map(|(k, b)| k ^ b).collect(),
        }),
    }
    .encode_to_vec()
}

/// One backup folder named `name` in `root`, for `aci`, holding `compressed` frames.
fn write_backup(root: &Path, name: &str, key: &RecoveryKey, aci: &Aci, compressed: Vec<u8>) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let keys = ArchiveKeys::derive(&backup_key(key), aci, None);
    let mut main = compressed;
    encrypt_in_place([3; 16], *keys.cipher_key(), &mut main);
    std::fs::write(dir.join("main"), main).unwrap();
    std::fs::write(dir.join("metadata"), metadata(key, aci)).unwrap();
    std::fs::write(dir.join("files"), b"").unwrap();
}

/// A `SignalBackups` folder with the sample history as its newest backup, an older one
/// that can't be read (picking it would fail), and a folder that isn't a backup.
fn backups(root: &Path) -> PathBuf {
    let folder = root.join(BACKUPS_FOLDER);
    let key = recovery_key(KEY);
    write_backup(&folder, NEWEST, &key, &me(), sample());
    write_backup(
        &folder,
        "signal-backup-2026-12-19-10-00-00",
        &key,
        &me(),
        b"old".to_vec(),
    );
    std::fs::create_dir_all(folder.join("signal-backup-latest")).unwrap();
    std::fs::create_dir_all(folder.join("files")).unwrap();
    folder
}

async fn run_to_end(found: Found, db: &AppDb) -> Vec<HistoryImport> {
    let (updates, mut rx) = mpsc::channel(16);
    let account = AccountId::try_from("acc-1").unwrap();
    run(found, me(), db.clone(), Progress { updates, account }).await;
    let mut seen = Vec::new();
    while let Ok(update) = rx.try_recv() {
        let Update::BackupImport { progress, .. } = update else {
            panic!("{update:?}");
        };
        seen.push(progress);
    }
    seen
}

#[tokio::test]
async fn the_newest_backup_is_imported_like_link_and_sync_history() {
    let root = tempfile::tempdir().unwrap();
    let folder = backups(root.path());
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;

    // From the folder Signal made, its parent, or the backup's own folder.
    for from in [
        folder.clone(),
        root.path().to_path_buf(),
        folder.join(NEWEST),
    ] {
        let found = find(&from, &recovery_key(KEY), &me()).await.unwrap();
        assert_eq!(found.found.snapshot, NEWEST, "from {}", from.display());
    }
    // As people type it: in groups, in capitals.
    let typed = KEY
        .to_ascii_uppercase()
        .as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect::<Vec<_>>()
        .join(" ");
    let found = find(&folder, &recovery_key(&typed), &me()).await.unwrap();
    let seen = run_to_end(found, &db).await;
    let [
        HistoryImport::Importing { messages: 0 },
        HistoryImport::Done {
            chats, messages, ..
        },
    ] = seen.as_slice()
    else {
        panic!("{seen:?}");
    };
    assert!(*chats >= 3 && *messages >= 5, "{seen:?}");
    let listed: Vec<ChatSummary> = db.chats().await.unwrap();
    assert!(listed.iter().any(|c| c.title == "Asado"), "{listed:?}");

    // Again: merges, never duplicates.
    let before = db.chats().await.unwrap();
    let found = find(&folder, &recovery_key(KEY), &me()).await.unwrap();
    let again = run_to_end(found, &db).await;
    assert!(
        matches!(again.last(), Some(HistoryImport::Done { .. })),
        "{again:?}"
    );
    assert_eq!(db.chats().await.unwrap(), before);
    db.close().await;
}

#[tokio::test]
async fn the_wrong_key_or_account_is_refused_before_reading() {
    let root = tempfile::tempdir().unwrap();
    let folder = backups(root.path());
    let other_key = recovery_key(&KEY.replace('a', "b"));
    let err = find(&folder, &other_key, &me()).await.unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotAllowed);
    assert!(!err.message.contains("abcd"));
    let someone_else = Aci::from_uuid_bytes([42; 16]);
    let err = find(&folder, &recovery_key(KEY), &someone_else)
        .await
        .unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotAllowed);
}

#[tokio::test]
async fn a_folder_without_a_backup_is_not_found() {
    let root = tempfile::tempdir().unwrap();
    for folder in [root.path().to_path_buf(), root.path().join("missing")] {
        let err = find(&folder, &recovery_key(KEY), &me()).await.unwrap_err();
        assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound, "{err}");
    }
}

#[tokio::test]
async fn a_tampered_backup_fails_and_saves_nothing() {
    let root = tempfile::tempdir().unwrap();
    let folder = backups(root.path());
    let main = folder.join(NEWEST).join("main");
    let mut bytes = std::fs::read(&main).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(&main, bytes).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let found = find(&folder, &recovery_key(KEY), &me()).await.unwrap();
    let seen = run_to_end(found, &db).await;
    assert_eq!(
        seen.last(),
        Some(&HistoryImport::Failed {
            reason: HistoryImportFailure::Archive
        })
    );
    assert!(db.chats().await.unwrap().is_empty());
    db.close().await;
}

#[test]
fn only_dated_folders_are_backups() {
    assert!(snapshot_name(NEWEST));
    for name in [
        "signal-backup-latest",
        "signal-backup-2026-12-20",
        "backup-2026-12-20-10-00-00",
        "signal-backup-2026-12-20-10-00-0x",
    ] {
        assert!(!snapshot_name(name), "{name}");
    }
}
