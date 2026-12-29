use std::path::Path;

use presage::store::StateStore as _;

use super::*;
use crate::PresageBackend;

fn key() -> DbKey {
    DbKey::from_bytes([7; 32]).presage_store_key()
}

/// A plain presage store with presage's tables, at `dir/presage.sqlite`.
async fn plain_store(dir: &Path) -> PathBuf {
    let path = dir.join("presage.sqlite");
    let store = PresageBackend::open_store(&path).await.unwrap();
    presage::store::Store::close(&store).await.unwrap();
    path
}

async fn table_counts(file: &StoreFile) -> Vec<(String, i64)> {
    let mut db = SqliteConnection::connect_with(&file.options().unwrap())
        .await
        .unwrap();
    let counts = counts(&mut db).await.unwrap();
    db.close().await.unwrap();
    counts
}

#[tokio::test]
async fn a_plain_store_is_encrypted_in_place_and_opens_only_with_its_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = plain_store(dir.path()).await;
    assert_eq!(state(&path).unwrap(), State::Plain);
    let before = table_counts(&StoreFile::plain(path.clone())).await;
    assert!(!before.is_empty());

    assert!(encrypt(&path, &key()).await.unwrap());
    assert_eq!(state(&path).unwrap(), State::Encrypted);
    assert!(!sibling(&path, PLAIN).exists());
    assert!(!sibling(&path, ENCRYPTING).exists());

    let file = StoreFile {
        path: path.clone(),
        key: Some(Arc::new(key())),
    };
    assert_eq!(table_counts(&file).await, before);
    // presage opens it, and it is still a store it knows.
    let store = PresageBackend::open_store_file(&file).await.unwrap();
    assert!(!store.is_registered().await);
    presage::store::Store::close(&store).await.unwrap();

    // Without the key it doesn't open, and a wrong key fails on the first read.
    assert!(StoreFile::plain(path.clone()).options().is_err());
    let wrong = DbKey::from_bytes([8; 32]).presage_store_key();
    assert!(open_keyed(&path, &wrong).await.is_err());
}

#[tokio::test]
async fn a_failed_encryption_leaves_the_plain_store_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let path = plain_store(dir.path()).await;
    let before = std::fs::read(&path).unwrap();
    // The copy can't be made: a directory sits where it would go.
    std::fs::create_dir(sibling(&path, ENCRYPTING)).unwrap();
    std::fs::write(sibling(&path, ENCRYPTING).join("x"), b"x").unwrap();
    assert!(encrypt(&path, &key()).await.is_err());
    assert_eq!(state(&path).unwrap(), State::Plain);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!sibling(&path, PLAIN).exists());
}

#[tokio::test]
async fn an_interrupted_swap_is_undone_or_finished_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    // Stopped after the original moved aside, before the copy took its place.
    let path = plain_store(dir.path()).await;
    std::fs::rename(&path, sibling(&path, PLAIN)).unwrap();
    std::fs::write(sibling(&path, ENCRYPTING), b"half a copy").unwrap();
    recover(&path).unwrap();
    assert_eq!(state(&path).unwrap(), State::Plain);
    assert!(!sibling(&path, PLAIN).exists());
    assert!(!sibling(&path, ENCRYPTING).exists());

    // Stopped after the swap, before the original was removed.
    assert!(encrypt(&path, &key()).await.unwrap());
    std::fs::write(sibling(&path, PLAIN), b"the old plain store").unwrap();
    recover(&path).unwrap();
    assert_eq!(state(&path).unwrap(), State::Encrypted);
    assert!(!sibling(&path, PLAIN).exists());
}

#[test]
fn a_missing_or_empty_file_is_no_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("presage.sqlite");
    assert_eq!(state(&path).unwrap(), State::Missing);
    std::fs::write(&path, b"").unwrap();
    assert_eq!(state(&path).unwrap(), State::Missing);
}

#[test]
fn the_key_never_shows_in_debug_output() {
    let file = StoreFile {
        path: PathBuf::from("presage.sqlite"),
        key: Some(Arc::new(key())),
    };
    let text = format!("{file:?}");
    assert!(!text.contains(&*key().sqlcipher_pragma()), "{text}");
}

#[tokio::test]
async fn the_diagnose_check_names_each_store_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("presage.sqlite");
    // No store: no line.
    assert_eq!(check("store".to_owned(), &path), None);

    let path = plain_store(dir.path()).await;
    let plain = check("store".to_owned(), &path).unwrap();
    assert!(!plain.failed(), "{plain}");
    assert!(plain.to_string().contains("not encrypted yet"), "{plain}");

    failed(&path, "export: disk full");
    let noted = check("store".to_owned(), &path).unwrap();
    assert!(noted.failed(), "{noted}");
    assert!(noted.to_string().contains("export: disk full"), "{noted}");

    assert!(encrypt(&path, &key()).await.unwrap());
    clear_failed(&path);
    assert!(!sibling(&path, FAILED).exists());
    let encrypted = check("store".to_owned(), &path).unwrap();
    assert_eq!(encrypted, Check::ok("store", "encrypted"));

    // A crash left the original beside it: still fine, and said so.
    std::fs::write(sibling(&path, PLAIN), b"").unwrap();
    let leftover = check("store".to_owned(), &path).unwrap();
    assert!(!leftover.failed(), "{leftover}");
    assert!(leftover.to_string().contains("interrupted"), "{leftover}");
}

#[tokio::test]
async fn a_store_another_lunfa_has_open_is_left_plain() {
    let dir = tempfile::tempdir().unwrap();
    let path = plain_store(dir.path()).await;
    // Another Lunfa (a second window, or lunfa-cli) receiving on the same account: its
    // writes would go to the file being renamed away and then removed.
    let other = PresageBackend::open_store_file(&StoreFile::plain(path.clone()))
        .await
        .unwrap();
    assert!(!other.is_registered().await);

    let err = encrypt(&path, &key()).await.unwrap_err();
    assert!(err.to_string().contains("open"), "{err}");
    assert_eq!(state(&path).unwrap(), State::Plain);
    assert!(!sibling(&path, PLAIN).exists());
    assert!(!sibling(&path, ENCRYPTING).exists());
    // The other one still works on the store it has.
    assert!(!other.is_registered().await);
    presage::store::Store::close(&other).await.unwrap();

    // Once it has closed, the next try encrypts it.
    assert!(encrypt(&path, &key()).await.unwrap());
}

#[tokio::test]
async fn a_new_link_s_store_is_encrypted_from_its_first_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("acc-1").join("presage.sqlite");
    let store = PresageBackend::open_new_store(&path, &key()).await.unwrap();
    assert!(!store.is_registered().await);
    presage::store::Store::close(&store).await.unwrap();
    assert_eq!(state(&path).unwrap(), State::Encrypted);
    let keyed = StoreFile {
        path: path.clone(),
        key: Some(Arc::new(key())),
    };
    assert!(
        !table_counts(&keyed).await.is_empty(),
        "presage's tables, under the key"
    );

    // A plain store an earlier (failed) link left is encrypted before the new link.
    let other = dir.path().join("acc-2");
    std::fs::create_dir_all(&other).unwrap();
    let left = plain_store(&other).await;
    let store = PresageBackend::open_new_store(&left, &key()).await.unwrap();
    presage::store::Store::close(&store).await.unwrap();
    assert_eq!(state(&left).unwrap(), State::Encrypted);
}

/// The POSIX locks this process holds on the file at `path`, from `/proc/locks`.
#[cfg(target_os = "linux")]
fn locks_held(path: &Path) -> usize {
    use std::os::unix::fs::MetadataExt as _;
    let inode = std::fs::metadata(path).unwrap().ino();
    let pid = std::process::id().to_string();
    std::fs::read_to_string("/proc/locks")
        .unwrap()
        .lines()
        .filter(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // "1: POSIX ADVISORY READ <pid> <major>:<minor>:<inode> <start> <end>"
            fields.get(1) == Some(&"POSIX")
                && fields.get(4) == Some(&pid.as_str())
                && fields
                    .get(5)
                    .and_then(|id| id.rsplit(':').next())
                    .is_some_and(|ino| ino == inode.to_string())
        })
        .count()
}

/// Reading a store's state while the store is open keeps SQLite's lock on it (QA,
/// 29/12/2026). Before, `state` opened and closed the file, which dropped every lock
/// this process held on it: another process closing the store could then delete the
/// WAL and Lunfa's latest writes with it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn reading_the_state_of_an_open_store_keeps_its_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = plain_store(dir.path()).await;
    let file = StoreFile::plain(path.clone());
    let mut db = SqliteConnection::connect_with(
        &file
            .options()
            .unwrap()
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal),
    )
    .await
    .unwrap();
    sqlx::query("SELECT count(*) FROM sqlite_schema")
        .fetch_one(&mut db)
        .await
        .unwrap();
    // SQLite may hold more than one range for a moment (more so under load), so only
    // "none left" counts: that is what closing a descriptor does to every lock.
    assert!(
        locks_held(&path) > 0,
        "an open WAL store holds a lock on its file"
    );
    for _ in 0..3 {
        assert_eq!(state(&path).unwrap(), State::Plain);
        file.options().unwrap();
        assert!(
            locks_held(&path) > 0,
            "reading the state dropped the store's lock"
        );
    }
    db.close().await.unwrap();
}

/// A store replaced on disk (as by its encrypted copy) is read afresh, not through the
/// descriptor kept for the old one.
#[tokio::test]
async fn a_replaced_store_is_read_afresh() {
    let dir = tempfile::tempdir().unwrap();
    let path = plain_store(dir.path()).await;
    assert_eq!(state(&path).unwrap(), State::Plain);
    let copy = dir.path().join("copy");
    std::fs::write(&copy, [0x5a; 64]).unwrap();
    std::fs::rename(&copy, &path).unwrap();
    assert_eq!(state(&path).unwrap(), State::Encrypted);
    remove_db(&path);
    assert_eq!(state(&path).unwrap(), State::Missing);
    std::fs::write(&path, b"").unwrap();
    assert_eq!(state(&path).unwrap(), State::Missing);
}
