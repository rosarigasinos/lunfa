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
    run(
        found,
        me(),
        db.clone(),
        Progress { updates, account },
        std::sync::Arc::default(),
    )
    .await;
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
        let found = find(&from, &recovery_key(KEY), &me(), BackupMedia::InFolder)
            .await
            .unwrap();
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
    let found = find(&folder, &recovery_key(&typed), &me(), BackupMedia::InFolder)
        .await
        .unwrap();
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
    let found = find(&folder, &recovery_key(KEY), &me(), BackupMedia::InFolder)
        .await
        .unwrap();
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
    let err = find(&folder, &other_key, &me(), BackupMedia::InFolder)
        .await
        .unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotAllowed);
    assert!(!err.message.contains("abcd"));
    let someone_else = Aci::from_uuid_bytes([42; 16]);
    let err = find(
        &folder,
        &recovery_key(KEY),
        &someone_else,
        BackupMedia::Copy,
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotAllowed);
}

#[tokio::test]
async fn a_folder_without_a_backup_is_not_found() {
    let root = tempfile::tempdir().unwrap();
    for folder in [root.path().to_path_buf(), root.path().join("missing")] {
        let err = find(&folder, &recovery_key(KEY), &me(), BackupMedia::InFolder)
            .await
            .unwrap_err();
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
    let found = find(&folder, &recovery_key(KEY), &me(), BackupMedia::InFolder)
        .await
        .unwrap();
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

/// A photo Ana sent, as an on-device backup keeps it: in the backup and, when `in_files`,
/// in the shared media folder under its local name. Returns the photo's bytes.
fn backup_with_photo(root: &Path, in_files: bool) -> (PathBuf, Vec<u8>) {
    use crate::import::tests::{
        ANA, Item, archive, chat, contact, field, number, recipient, standard,
    };
    use sha2::Digest as _;
    let photo: Vec<u8> = (0..5000_u32)
        .map(|n| u8::try_from(n % 251).unwrap())
        .collect();
    let hash = sha2::Sha256::digest(&photo).to_vec();
    let local_key = [8_u8; 64];
    let mut locator = Vec::new();
    field(&mut locator, 1, &[9; 64]); // the attachment's own key; no CDN copy
    number(&mut locator, 3, u64::try_from(photo.len()).unwrap());
    field(&mut locator, 9, &local_key);
    field(&mut locator, 10, &hash);
    let mut pointer = Vec::new();
    field(&mut pointer, 4, b"image/jpeg");
    field(&mut pointer, 13, &locator);
    let mut attachment = Vec::new();
    field(&mut attachment, 1, &pointer);
    let mut frames = Vec::new();
    recipient(&mut frames, 1, 5, &[]);
    recipient(&mut frames, 2, 2, &contact(ANA, "Ana"));
    chat(&mut frames, 10, 2);
    Item::incoming(10, 2, 1000, standard("el asado", &[attachment], &[])).write(&mut frames);

    let folder = root.join(BACKUPS_FOLDER);
    write_backup(&folder, NEWEST, &recovery_key(KEY), &me(), archive(&frames));
    let mut name_hash = sha2::Sha256::new();
    name_hash.update(&hash);
    name_hash.update(local_key);
    let name: String = name_hash
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    // The backup's files list names it: a length-prefixed FilesFrame { mediaName }.
    let mut list = vec![66, 0x0a, 64];
    list.extend_from_slice(name.as_bytes());
    std::fs::write(folder.join(NEWEST).join("files"), list).unwrap();
    if in_files {
        let dir = folder.join("files").join(name.get(..2).unwrap());
        std::fs::create_dir_all(&dir).unwrap();
        let mut encrypted = photo.clone();
        encrypt_in_place([4; 16], local_key, &mut encrypted);
        std::fs::write(dir.join(name), encrypted).unwrap();
    }
    (folder, photo)
}

/// The stored pointer of the one imported photo.
async fn imported_photo(db: &AppDb) -> (Option<crate::attachments::StoredPointer>, u64) {
    let chats = db.chats().await.unwrap();
    let ana = chats.iter().find(|c| c.title == "Ana").unwrap();
    let page = db.messages(&ana.id, None, 10).await.unwrap();
    let message = page.messages.first().unwrap();
    let attachment = message.attachments.first().unwrap();
    let stored = db
        .attachment(&ana.id, &message.id, &attachment.id)
        .await
        .unwrap()
        .unwrap();
    let pointer = stored
        .pointer
        .as_deref()
        .map(|p| crate::attachments::StoredPointer::decode(p).unwrap());
    (pointer, attachment.size_bytes)
}

#[tokio::test]
async fn photos_in_the_backup_load_from_its_media_folder_in_memory() {
    let root = tempfile::tempdir().unwrap();
    let (folder, photo) = backup_with_photo(root.path(), true);
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let found = find(&folder, &recovery_key(KEY), &me(), BackupMedia::InFolder)
        .await
        .unwrap();
    run_to_end(found, &db).await;
    let (pointer, size) = imported_photo(&db).await;
    let pointer = pointer.expect("the backup's copy is kept");
    assert!(pointer.pointer.is_none(), "no CDN copy");
    let read =
        crate::attachments::read_local(&pointer, size, lunfa_core::ATTACHMENT_DATA_MAX_BYTES)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(read, photo);

    // A copy that was changed fails its hash, and one that was moved away is gone.
    let file = PathBuf::from(pointer.local_file.clone().unwrap());
    let mut bytes = std::fs::read(&file).unwrap();
    let last = bytes.len() - 40;
    bytes[last] ^= 1;
    std::fs::write(&file, &bytes).unwrap();
    assert!(
        crate::attachments::read_local(&pointer, size, lunfa_core::ATTACHMENT_DATA_MAX_BYTES)
            .await
            .unwrap()
            .is_err()
    );
    std::fs::remove_file(&file).unwrap();
    let err = crate::attachments::read_local(&pointer, size, lunfa_core::ATTACHMENT_DATA_MAX_BYTES)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound);

    // A FIFO in its place is refused at once, not opened (which would wait for a writer).
    #[cfg(unix)]
    {
        let made = std::process::Command::new("mkfifo").arg(&file).status();
        if made.is_ok_and(|s| s.success()) {
            let read = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                crate::attachments::read_local(
                    &pointer,
                    size,
                    lunfa_core::ATTACHMENT_DATA_MAX_BYTES,
                ),
            )
            .await
            .expect("a FIFO doesn't hang the load");
            assert!(read.unwrap().is_err());
        }
    }
    db.close().await;
}

#[tokio::test]
async fn a_photo_the_backup_left_out_stays_a_description() {
    let root = tempfile::tempdir().unwrap();
    let (folder, _) = backup_with_photo(root.path(), false);
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let found = find(&folder, &recovery_key(KEY), &me(), BackupMedia::InFolder)
        .await
        .unwrap();
    run_to_end(found, &db).await;
    let (pointer, size) = imported_photo(&db).await;
    assert!(pointer.is_none(), "nothing to load it from");
    assert_eq!(size, 5000);
    db.close().await;
}

#[tokio::test]
async fn a_backup_is_inspected_without_its_key() {
    let root = tempfile::tempdir().unwrap();
    let (folder, _) = backup_with_photo(root.path(), true);
    let inspected = inspect(&folder).await.unwrap();
    assert_eq!(inspected.snapshot, NEWEST);
    assert_eq!(inspected.media_files, 1);
    assert!(inspected.media_bytes >= 5000, "{}", inspected.media_bytes);
    assert_eq!(inspected.missing_files, 0);

    let root = tempfile::tempdir().unwrap();
    let (folder, _) = backup_with_photo(root.path(), false);
    let inspected = inspect(&folder).await.unwrap();
    assert_eq!((inspected.media_files, inspected.missing_files), (0, 1));

    let empty = tempfile::tempdir().unwrap();
    let err = inspect(empty.path()).await.unwrap_err();
    assert_eq!(err.kind, lunfa_core::BackendErrorKind::NotFound);
}

#[tokio::test]
async fn copied_photos_load_after_the_backup_folder_is_gone() {
    let root = tempfile::tempdir().unwrap();
    let (folder, photo) = backup_with_photo(root.path(), true);
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let found = find(&folder, &recovery_key(KEY), &me(), BackupMedia::Copy)
        .await
        .unwrap();
    let states = run_to_end(found, &db).await;
    assert!(
        states.contains(&HistoryImport::CopyingMedia {
            copied_files: 1,
            left_files: 0,
            total_files: 1,
            copied_bytes: 5000,
            total_bytes: 5000,
        }),
        "{states:?}"
    );
    assert!(matches!(states.last(), Some(HistoryImport::Done { .. })));
    std::fs::remove_dir_all(&folder).unwrap();

    let chats = db.chats().await.unwrap();
    let ana = chats.iter().find(|c| c.title == "Ana").unwrap();
    let page = db.messages(&ana.id, None, 10).await.unwrap();
    let message = page.messages.first().unwrap();
    let attachment = message.attachments.first().unwrap();
    assert_eq!(attachment.state, lunfa_core::AttachmentState::Ready);
    let kept = db
        .attachment_data(&message.id, &attachment.id)
        .await
        .unwrap();
    assert_eq!(kept, Some(photo));

    // Nothing is left to copy: importing again copies nothing more.
    assert!(
        db.unkept_attachments(None, 10)
            .await
            .unwrap()
            .iter()
            .all(|a| a.message != message.id)
    );
    db.close().await;
}

#[tokio::test]
async fn in_folder_copies_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (folder, _) = backup_with_photo(root.path(), true);
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let found = find(&folder, &recovery_key(KEY), &me(), BackupMedia::InFolder)
        .await
        .unwrap();
    let states = run_to_end(found, &db).await;
    assert!(
        !states
            .iter()
            .any(|s| matches!(s, HistoryImport::CopyingMedia { .. }))
    );
    assert_eq!(db.unkept_attachments(None, 10).await.unwrap().len(), 1);
    db.close().await;
}
