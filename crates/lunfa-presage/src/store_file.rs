//! presage's store on disk, encrypted with SQLCipher (#28).
//!
//! Each account's `presage.sqlite` is encrypted with a key the core derives from the
//! account's app database key ([`DbKey::presage_store_key`]), so one secret in the
//! keyring (or `key.wrapped`) opens both. The core hands it over with
//! [`lunfa_core::Backend::attach_store_key`] once the keyring step is done, so until then
//! an encrypted store can't be opened: it is listed as a linked account with no name.
//!
//! Stores made before this (plain SQLite) are encrypted in place the first time the
//! account loads with its key ([`encrypt`]):
//! 1. The store is locked, which fails if another program (a second Lunfa) has it
//!    open, and `sqlcipher_export` copies it into `presage.sqlite.encrypting`.
//! 2. The copy is opened with the key and every table's row count compared with the
//!    original. Any difference, error or crash so far leaves the original as it was and
//!    removes the copy.
//! 3. The original is renamed to `presage.sqlite.plain`, the copy to `presage.sqlite`,
//!    and the copy opened again with the key.
//! 4. Only then is `presage.sqlite.plain` removed.
//!
//! [`recover`] finishes or undoes a migration a crash stopped between steps 3 and 4.
//! A failed try leaves `presage.sqlite.encrypt-failed` with the reason ([`failed`]), for
//! `lunfa-cli --diagnose` ([`check`]); the next successful try removes it.
//!
//! A new link is encrypted from its first write: the core opens the new account's app
//! database before linking ([`lunfa_core::Backend::link_slot`]) and hands over the key,
//! and the link opens the store with it ([`PresageBackend::open_new_store`]). Only if
//! that database could not be opened does a link stay plain until the next start.
//!
//! [`PresageBackend::open_new_store`]: crate::PresageBackend::open_new_store

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lunfa_core::BackendError;
use lunfa_core::db::DbKey;
use lunfa_core::diagnose::Check;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{Connection as _, Row as _};

/// The copy being made, next to the store.
const ENCRYPTING: &str = "encrypting";
/// The original, kept until the encrypted copy has opened in its place.
const PLAIN: &str = "plain";
/// Why the last try to encrypt the store failed, while it stays plain.
const FAILED: &str = "encrypt-failed";

/// The first 16 bytes of every plain SQLite file. SQLCipher encrypts them too.
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// An account's store file and, once the core has handed it over, its key.
#[derive(Clone)]
pub(crate) struct StoreFile {
    pub(crate) path: PathBuf,
    pub(crate) key: Option<Arc<DbKey>>,
}

impl std::fmt::Debug for StoreFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreFile")
            .field("path", &self.path)
            .field("key", &self.key.as_ref().map(|_| "<key>"))
            .finish()
    }
}

impl StoreFile {
    /// A store with no key: plain SQLite (tests, and stores not yet encrypted).
    #[cfg(test)]
    pub(crate) fn plain(path: PathBuf) -> Self {
        Self { path, key: None }
    }

    /// Connection options for the store: SQLCipher's key when the file is encrypted.
    /// Not created if missing.
    pub(crate) fn options(&self) -> Result<SqliteConnectOptions, BackendError> {
        let options = SqliteConnectOptions::new()
            .filename(&self.path)
            .create_if_missing(false);
        match (state(&self.path)?, &self.key) {
            (State::Encrypted, Some(key)) => Ok(keyed(options, key)),
            (State::Encrypted, None) => Err(locked()),
            (State::Plain | State::Missing, _) => Ok(options),
        }
    }
}

/// What is on disk at a store's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    /// No file, or an empty one (SQLite writes its header with the first table).
    Missing,
    Plain,
    Encrypted,
}

/// Looks at the store's first bytes.
///
/// Never by opening and closing the file: on Unix, closing any descriptor of a file
/// drops every POSIX lock this process holds on it, SQLite's own included
/// (<https://sqlite.org/howtocorrupt.html>, section 2.2). The store is open here while
/// this runs (the mirror and history open more connections through
/// [`StoreFile::options`]), so a close would leave Lunfa with no lock on it, and another
/// process closing the store could then delete the WAL with Lunfa's latest writes in it
/// (QA, 29/12/2026). [`header`] keeps one descriptor per file instead.
pub(crate) fn state(path: &Path) -> Result<State, BackendError> {
    let header = match header(path) {
        Ok(header) => header,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(State::Missing),
        Err(err) => return Err(io(&err)),
    };
    Ok(if header.is_empty() {
        State::Missing
    } else if header == SQLITE_HEADER {
        State::Plain
    } else {
        State::Encrypted
    })
}

/// Up to the first 16 bytes of the file at `path`, read through a descriptor that stays
/// open for as long as the file exists (see [`state`]): one per file, found again by
/// device and inode. Descriptors of files that are gone from every directory (a store
/// replaced by its encrypted copy, or removed by a relink) are closed when the next one
/// is opened: nothing can open those files again, so their locks guard nothing.
#[cfg(unix)]
fn header(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::os::unix::fs::{FileExt as _, MetadataExt as _};
    use std::sync::Mutex;

    static KEPT: Mutex<Vec<std::fs::File>> = Mutex::new(Vec::new());

    let wanted = std::fs::metadata(path)?;
    let same = |file: &std::fs::File| {
        file.metadata()
            .is_ok_and(|have| have.dev() == wanted.dev() && have.ino() == wanted.ino())
    };
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let at = match kept.iter().position(same) {
        Some(at) => at,
        None => {
            kept.retain(|file| file.metadata().is_ok_and(|meta| meta.nlink() > 0));
            kept.push(std::fs::File::open(path)?);
            kept.len() - 1
        }
    };
    let file = kept
        .get(at)
        .ok_or_else(|| std::io::Error::other("lost the store's descriptor"))?;
    // A file shorter than the header: read what there is (none, for an empty one).
    let len = wanted
        .len()
        .min(SQLITE_HEADER.len().try_into().unwrap_or(u64::MAX));
    let mut header = vec![0; usize::try_from(len).unwrap_or(0)];
    file.read_exact_at(&mut header, 0)?;
    Ok(header)
}

/// Up to the first 16 bytes of the file at `path`. Closing a handle on Windows leaves
/// other handles' locks alone, so a short-lived one is fine there.
#[cfg(not(unix))]
fn header(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut header = Vec::with_capacity(SQLITE_HEADER.len());
    std::fs::File::open(path)?
        .take(SQLITE_HEADER.len().try_into().unwrap_or(u64::MAX))
        .read_to_end(&mut header)?;
    Ok(header)
}

/// `options` with SQLCipher's raw key.
pub(crate) fn keyed(options: SqliteConnectOptions, key: &DbKey) -> SqliteConnectOptions {
    options.pragma("key", String::clone(&key.sqlcipher_pragma()))
}

pub(crate) fn locked() -> BackendError {
    BackendError::new("the account store is encrypted and its key isn't read yet")
}

fn io(err: &std::io::Error) -> BackendError {
    BackendError::new(format!("could not read the account store: {err}"))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(suffix);
    PathBuf::from(name)
}

/// Removes `path` and SQLite's `-wal`, `-shm` and `-journal` files beside it, if any.
/// Returns whether none is left (a file still open on Windows can't be removed).
pub(crate) fn remove_db(path: &Path) -> bool {
    let mut removed = true;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        if let Err(err) = std::fs::remove_file(&name)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = %err, "could not remove a leftover store file");
            removed = false;
        }
    }
    removed
}

/// Finishes or undoes a migration a crash interrupted, before the store is opened:
/// - only the original left (`.plain`): it goes back in place;
/// - both: the encrypted store was already checked once, so the original goes;
/// - a half-made copy (`.encrypting`): removed.
pub(crate) fn recover(path: &Path) -> Result<(), BackendError> {
    let plain = sibling(path, PLAIN);
    let encrypting = sibling(path, ENCRYPTING);
    if encrypting.exists() {
        remove_db(&encrypting);
    }
    if plain.exists() {
        if state(path)? == State::Missing {
            tracing::warn!(
                "putting the unencrypted account store back after an interrupted migration"
            );
            std::fs::rename(&plain, path).map_err(|err| io(&err))?;
        } else {
            remove_db(&plain);
        }
    }
    Ok(())
}

/// Encrypts a plain store in place with `key` (see the module docs). Nothing may have the
/// store open. Returns `false`, leaving the plain store as it was, if the encrypted copy
/// doesn't match; an error leaves it as it was too.
pub(crate) async fn encrypt(path: &Path, key: &DbKey) -> Result<bool, BackendError> {
    let failed = |what: &str, err: &dyn std::fmt::Display| {
        BackendError::new(format!(
            "could not encrypt the account store ({what}): {err}"
        ))
    };
    let encrypting = sibling(path, ENCRYPTING);
    remove_db(&encrypting);
    let copied = async {
        // ATTACH opens the copy with this connection's flags, so it must be allowed to
        // create files; the store itself is known to exist.
        let mut plain = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await
        .map_err(|err| failed("open", &err))?;
        // Every way out closes the connection: one dropped open is closed later on
        // sqlx's worker thread, which can crash a process that is exiting.
        let copied = copy_and_count(&mut plain, &encrypting, key, &failed).await;
        // Closed (and the lock let go) only now, just before the swap: Windows can't
        // rename a file that is open.
        let closed = plain.close().await.map_err(|err| failed("close", &err));
        let same = copied?;
        closed?;
        Ok::<bool, BackendError>(same)
    };
    match copied.await {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(
                "the encrypted copy of the account store differs; keeping it unencrypted"
            );
            remove_db(&encrypting);
            return Ok(false);
        }
        Err(err) => {
            remove_db(&encrypting);
            return Err(err);
        }
    }

    // Swap, keeping the original until the copy opens in its place.
    let plain = sibling(path, PLAIN);
    remove_db(&plain);
    std::fs::rename(path, &plain).map_err(|err| failed("rename", &err))?;
    remove_db(path); // its -wal and -shm, emptied by the checkpoint
    if let Err(err) = std::fs::rename(&encrypting, path) {
        // Undo: the original goes back.
        let _ = std::fs::rename(&plain, path);
        remove_db(&encrypting);
        return Err(failed("rename", &err));
    }
    match open_keyed(path, key).await {
        Ok(db) => {
            let _ = db.close().await;
        }
        Err(err) => {
            remove_db(path);
            std::fs::rename(&plain, path).map_err(|err| failed("restore", &err))?;
            return Err(err);
        }
    }
    remove_db(&plain);
    tracing::info!("encrypted the account store");
    Ok(true)
}

/// Notes why encrypting the store failed, for `--diagnose`. Best effort: the store
/// stays usable either way.
pub(crate) fn failed(path: &Path, reason: &str) {
    if let Err(err) = std::fs::write(sibling(path, FAILED), reason) {
        tracing::warn!(error = %err, "could not note the failed store encryption");
    }
}

/// Removes the note [`failed`] left, if any.
pub(crate) fn clear_failed(path: &Path) {
    if let Err(err) = std::fs::remove_file(sibling(path, FAILED))
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(error = %err, "could not remove the failed store encryption note");
    }
}

/// The `--diagnose` check for one account's store, or `None` if the account has none.
/// Reads only the file's first bytes and the notes beside it: no key needed.
pub(crate) fn check(name: String, path: &Path) -> Option<Check> {
    let state = match state(path) {
        Ok(state) => state,
        Err(err) => return Some(Check::fail(name, err.to_string())),
    };
    let interrupted = sibling(path, PLAIN).exists() || sibling(path, ENCRYPTING).exists();
    let leftover = if interrupted {
        "; an interrupted encryption is finished or undone at the next start"
    } else {
        ""
    };
    match state {
        State::Missing if !interrupted => None,
        // Only the original is left; the next start puts it back.
        State::Missing => Some(Check::ok(name, format!("not encrypted yet{leftover}"))),
        State::Encrypted => Some(Check::ok(name, format!("encrypted{leftover}"))),
        State::Plain => match std::fs::read_to_string(sibling(path, FAILED)) {
            Ok(reason) => Some(Check::fail(
                name,
                format!(
                    "not encrypted: the last try failed ({}). The store still works \
                     unencrypted, and Lunfa tries again at each start{leftover}",
                    reason.trim()
                ),
            )),
            Err(_) => Some(Check::ok(
                name,
                format!(
                    "not encrypted yet: it is encrypted at the next start that reads its \
                     key (a store linked in this run waits for one restart){leftover}"
                ),
            )),
        },
    }
}

/// [`encrypt`]'s work on the open store: lock it, export it to `encrypting` with `key`,
/// and say whether the copy holds the same rows. The caller closes `plain`.
async fn copy_and_count(
    plain: &mut SqliteConnection,
    encrypting: &Path,
    key: &DbKey,
    failed: &impl Fn(&str, &dyn std::fmt::Display) -> BackendError,
) -> Result<bool, BackendError> {
    // Nobody else may have the store open: another Lunfa (a second window, or
    // lunfa-cli) would go on writing to the file renamed away below, and lose it.
    // An exclusive lock, kept until this connection closes, waits for a moment
    // (sqlx's busy timeout) and fails if one has it open: presage opens it in WAL
    // mode, where every open connection holds a shared lock.
    sqlx::query("PRAGMA locking_mode = EXCLUSIVE")
        .execute(&mut *plain)
        .await
        .map_err(|err| failed("lock", &err))?;
    sqlx::query("BEGIN EXCLUSIVE")
        .execute(&mut *plain)
        .await
        .map_err(|err| {
            failed(
                "lock",
                &format!("{err}; another program, maybe a second Lunfa, has it open"),
            )
        })?;
    sqlx::query("COMMIT")
        .execute(&mut *plain)
        .await
        .map_err(|err| failed("lock", &err))?;
    // Everything in the WAL goes into the main file, so the export sees it all.
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&mut *plain)
        .await
        .map_err(|err| failed("checkpoint", &err))?;
    let target = encrypting
        .to_str()
        .ok_or_else(|| BackendError::new("the data directory path is not valid UTF-8"))?
        .replace('\'', "''");
    let attach = format!(
        "ATTACH DATABASE '{target}' AS encrypted KEY {}",
        key.sqlcipher_pragma().as_str()
    );
    sqlx::query(sqlx::AssertSqlSafe(attach))
        .execute(&mut *plain)
        .await
        .map_err(|err| failed("attach", &err))?;
    sqlx::query("SELECT sqlcipher_export('encrypted')")
        .execute(&mut *plain)
        .await
        .map_err(|err| failed("export", &err))?;
    let version: i64 = sqlx::query_scalar("PRAGMA main.user_version")
        .fetch_one(&mut *plain)
        .await
        .map_err(|err| failed("version", &err))?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "PRAGMA encrypted.user_version = {version}"
    )))
    .execute(&mut *plain)
    .await
    .map_err(|err| failed("version", &err))?;
    sqlx::query("DETACH DATABASE encrypted")
        .execute(&mut *plain)
        .await
        .map_err(|err| failed("detach", &err))?;
    let before = counts(plain).await?;
    let mut copy = open_keyed(encrypting, key).await?;
    let after = counts(&mut copy).await;
    copy.close().await.map_err(|err| failed("close", &err))?;
    Ok(before == after?)
}

async fn open_keyed(path: &Path, key: &DbKey) -> Result<SqliteConnection, BackendError> {
    let options = keyed(
        SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(false),
        key,
    );
    let mut db = SqliteConnection::connect_with(&options)
        .await
        .map_err(|err| BackendError::new(format!("could not open the encrypted store: {err}")))?;
    // SQLCipher reports a wrong key only on the first read.
    let read = sqlx::query("SELECT count(*) FROM sqlite_master")
        .execute(&mut db)
        .await;
    if let Err(err) = read {
        // Closed here, not dropped: see `encrypt`.
        if let Err(close) = db.close().await {
            tracing::debug!(error = %close, "could not close the store after a failed read");
        }
        return Err(BackendError::new(format!(
            "could not read the encrypted account store ({err}). If its key changed (the \
             keyring entry or key.wrapped was replaced), the account must be linked again"
        )));
    }
    Ok(db)
}

/// Every table and its row count, sorted by name.
async fn counts(db: &mut SqliteConnection) -> Result<Vec<(String, i64)>, BackendError> {
    let failed =
        |err: sqlx::Error| BackendError::new(format!("could not count the store's rows: {err}"));
    let tables: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
         ORDER BY name",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(failed)?
    .iter()
    .map(|row| row.get::<String, _>(0))
    .collect();
    let mut counts = Vec::with_capacity(tables.len());
    for table in tables {
        let quoted = table.replace('"', "\"\"");
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM \"{quoted}\""
        )))
        .fetch_one(&mut *db)
        .await
        .map_err(failed)?;
        counts.push((table, n));
    }
    Ok(counts)
}

#[cfg(test)]
mod tests;
