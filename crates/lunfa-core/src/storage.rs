//! Where Lunfa keeps its data on disk, kept apart per Signal server.
//!
//! ```text
//! <root>/                    LUNFA_DATA_DIR, or the platform data dir
//!   staging/                 one directory per Server
//!     lunfa-server           marker: the server this directory belongs to
//!     acc-1/                 one directory per account
//!       lunfa.lock           AccountLock: one process at a time makes its key and database
//!       lunfa.sqlite         the app database (crate::db)
//!   production/
//!     ...
//! ```
//!
//! The marker makes the separation checkable: opening a directory for the wrong server
//! fails with [`StorageError::WrongServer`] instead of reusing staging keys on production
//! (or the reverse), even if someone copies or renames directories by hand.
//!
//! **Not encrypted yet.** Account stores are plain SQLite until the keyring lands (M1);
//! see `lunfa-presage`, which refuses to link a production account until then.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::ids::AccountId;
use crate::server::Server;

/// Environment variable that overrides the data root.
pub const DATA_DIR_ENV: &str = "LUNFA_DATA_DIR";
/// The marker file in each server directory.
pub const SERVER_MARKER: &str = "lunfa-server";
/// The lock file in each account directory ([`AccountLock`]).
pub const ACCOUNT_LOCK: &str = "lunfa.lock";
/// How long [`AccountLock::acquire`] waits for another process to let go.
pub const ACCOUNT_LOCK_WAIT: Duration = Duration::from_secs(10);
/// How often [`AccountLock::acquire`] tries again while it waits.
const ACCOUNT_LOCK_POLL: Duration = Duration::from_millis(100);

/// Failure to find or prepare a data directory.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StorageError {
    /// The platform has no data directory (no home directory) and none was given.
    #[error("no data directory: set {DATA_DIR_ENV} or pass --data-dir")]
    NoDataDir,
    /// The directory belongs to another server.
    #[error("{path} holds data for the {found} servers, not {wanted}; Lunfa never mixes them")]
    WrongServer {
        /// The server directory.
        path: PathBuf,
        /// The server asked for.
        wanted: Server,
        /// What the marker says (as written, in case it is not a known server).
        found: String,
    },
    /// The directory exists but has no marker and is not empty, so its origin is unknown.
    #[error("{0} is not empty and has no {SERVER_MARKER} marker; refusing to use it")]
    Unmarked(PathBuf),
    /// Another process holds the account's lock ([`AccountLock`]).
    #[error("another Lunfa process is using {0}; close it and try again")]
    Busy(PathBuf),
    /// Reading or writing failed.
    #[error("could not use {path}")]
    Io {
        /// What we were touching.
        path: PathBuf,
        /// Why it failed.
        #[source]
        source: std::io::Error,
    },
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> StorageError + '_ {
    move |source| StorageError::Io {
        path: path.to_owned(),
        source,
    }
}

/// The data root: `explicit` if given, else `LUNFA_DATA_DIR`, else the platform's data
/// directory for Lunfa (`~/.local/share/lunfa` on Linux).
///
/// # Errors
///
/// [`StorageError::NoDataDir`] if none of them is available.
pub fn data_root(explicit: Option<&Path>) -> Result<PathBuf, StorageError> {
    if let Some(path) = explicit {
        return Ok(path.to_owned());
    }
    if let Some(path) = std::env::var_os(DATA_DIR_ENV).filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    directories::ProjectDirs::from("", "", "lunfa")
        .map(|dirs| dirs.data_dir().to_owned())
        .ok_or(StorageError::NoDataDir)
}

/// The directory for one server under `root`. Pure: touches nothing.
#[must_use]
pub fn server_dir(root: &Path, server: Server) -> PathBuf {
    root.join(server.as_str())
}

/// The directory for one account inside a server directory. Pure: touches nothing.
#[must_use]
pub fn account_dir(server_dir: &Path, account: &AccountId) -> PathBuf {
    server_dir.join(account.as_str())
}

/// Creates (or checks) the directory for `server` under `root` and returns it.
///
/// A new directory gets a marker naming the server. An existing one must carry the
/// marker for the same server.
///
/// # Errors
///
/// [`StorageError::WrongServer`] if the directory belongs to the other server,
/// [`StorageError::Unmarked`] if it has data but no marker, [`StorageError::Io`] on I/O
/// failure.
pub fn open_server_dir(root: &Path, server: Server) -> Result<PathBuf, StorageError> {
    let dir = server_dir(root, server);
    std::fs::create_dir_all(&dir).map_err(io(&dir))?;
    if !check_marker(&dir, server)? {
        let marker = dir.join(SERVER_MARKER);
        std::fs::write(&marker, format!("{server}\n")).map_err(io(&marker))?;
    }
    Ok(dir)
}

/// What [`check_server_dir`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerDirState {
    /// The directory carries the marker for this server.
    Ready(PathBuf),
    /// The directory does not exist yet, or is empty: the first start makes and marks it.
    New(PathBuf),
}

/// Checks the directory for `server` under `root` as [`open_server_dir`] would, but
/// creates and writes nothing. For `--diagnose`.
///
/// # Errors
///
/// As [`open_server_dir`].
pub fn check_server_dir(root: &Path, server: Server) -> Result<ServerDirState, StorageError> {
    let dir = server_dir(root, server);
    if !dir.try_exists().map_err(io(&dir))? {
        return Ok(ServerDirState::New(dir));
    }
    if check_marker(&dir, server)? {
        Ok(ServerDirState::Ready(dir))
    } else {
        Ok(ServerDirState::New(dir))
    }
}

/// Whether existing `dir` carries `server`'s marker: `true` if it does, `false` if it
/// has no marker and is empty (so it may be marked). Writes nothing.
fn check_marker(dir: &Path, server: Server) -> Result<bool, StorageError> {
    let marker = dir.join(SERVER_MARKER);
    match std::fs::read_to_string(&marker) {
        Ok(found) => {
            let found = found.trim();
            if found == server.as_str() {
                Ok(true)
            } else {
                Err(StorageError::WrongServer {
                    path: dir.to_owned(),
                    wanted: server,
                    found: found.to_owned(),
                })
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let mut entries = std::fs::read_dir(dir).map_err(io(dir))?;
            if entries.next().is_some() {
                return Err(StorageError::Unmarked(dir.to_owned()));
            }
            Ok(false)
        }
        Err(err) => Err(io(&marker)(err)),
    }
}

/// An exclusive hold on one account's directory, shared by every Lunfa process (the
/// app and `lunfa-cli`): an OS file lock on [`ACCOUNT_LOCK`]. Released on drop, and by
/// the OS if the process dies.
///
/// Held while something must not happen twice at once, such as making the account's
/// first database key (`crate::startup::open_app_db`): two processes would each store a
/// key, and the second would orphan the database the first created.
#[derive(Debug)]
#[must_use = "the lock is released when this is dropped"]
pub struct AccountLock {
    _file: File,
}

impl AccountLock {
    /// Takes the lock on `account_dir`, creating the directory if needed, or `None` if
    /// another process holds it.
    ///
    /// # Errors
    ///
    /// [`StorageError::Io`] if the directory or lock file cannot be made or locked.
    pub fn try_acquire(account_dir: &Path) -> Result<Option<Self>, StorageError> {
        std::fs::create_dir_all(account_dir).map_err(io(account_dir))?;
        let path = account_dir.join(ACCOUNT_LOCK);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(io(&path))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(io(&path)(err)),
        }
    }

    /// Takes the lock on `account_dir`, waiting up to `wait` for another process to let
    /// go. The file calls are tiny and never block on the lock itself.
    ///
    /// # Errors
    ///
    /// [`StorageError::Busy`] if another process still holds it after `wait`;
    /// [`StorageError::Io`] as in [`AccountLock::try_acquire`].
    pub async fn acquire(account_dir: &Path, wait: Duration) -> Result<Self, StorageError> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if let Some(lock) = Self::try_acquire(account_dir)? {
                return Ok(lock);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(StorageError::Busy(account_dir.to_owned()));
            }
            tokio::time::sleep(ACCOUNT_LOCK_POLL).await;
        }
    }

    /// Keeps the lock until this process exits. For when something the lock guards may
    /// still happen after we stop waiting for it: a keyring write that timed out or was
    /// cancelled can still land, and another process must not make a second key
    /// meanwhile (`crate::startup::open_app_db`).
    pub fn keep_until_exit(self) {
        KEPT_LOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(self);
    }
}

/// The file [`InstanceLock`] locks, in the server directory.
pub const INSTANCE_LOCK: &str = "instance.lock";

/// The hold one running Lunfa (the app, or `lunfa-cli` with a command) has on a server
/// directory, so a second one started on the same data waits instead of touching it:
/// two would each receive and write the same accounts' Signal sessions, and one could
/// move a store from under the other (encrypting it in place, say). An OS file lock on
/// [`INSTANCE_LOCK`], so a crash never leaves it held: the OS lets go when the process
/// ends, however it ends. Read-only `lunfa-cli --diagnose` doesn't take it.
#[derive(Debug)]
#[must_use = "the lock is released when this is dropped"]
pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// Takes the lock on `server_dir`, or `None` if another process holds it.
    ///
    /// # Errors
    ///
    /// [`StorageError::Io`] if the lock file cannot be made or locked (a file system
    /// without locks, say).
    pub fn try_acquire(server_dir: &Path) -> Result<Option<Self>, StorageError> {
        let path = server_dir.join(INSTANCE_LOCK);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(io(&path))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(io(&path)(err)),
        }
    }
}

/// Locks given up on by [`AccountLock::keep_until_exit`], released by the OS at exit.
static KEPT_LOCKS: std::sync::Mutex<Vec<AccountLock>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn checking_a_server_directory_makes_nothing() {
        let root = root();
        let dir = server_dir(root.path(), Server::Production);
        assert_eq!(
            check_server_dir(root.path(), Server::Production).unwrap(),
            ServerDirState::New(dir.clone())
        );
        assert!(!dir.exists(), "checking must not create the directory");

        let opened = open_server_dir(root.path(), Server::Staging).unwrap();
        assert_eq!(
            check_server_dir(root.path(), Server::Staging).unwrap(),
            ServerDirState::Ready(opened.clone())
        );
        std::fs::rename(&opened, &dir).unwrap();
        let err = check_server_dir(root.path(), Server::Production).unwrap_err();
        assert!(matches!(err, StorageError::WrongServer { .. }), "{err:?}");
    }

    #[test]
    fn staging_and_production_never_share_a_directory() {
        let root = root();
        let staging = open_server_dir(root.path(), Server::Staging).unwrap();
        let production = open_server_dir(root.path(), Server::Production).unwrap();
        assert_ne!(staging, production);
        assert!(!staging.starts_with(&production) && !production.starts_with(&staging));
        let acc = AccountId::try_from("acc-1").unwrap();
        assert_ne!(account_dir(&staging, &acc), account_dir(&production, &acc));
    }

    #[test]
    fn reopening_with_the_same_server_works() {
        let root = root();
        let first = open_server_dir(root.path(), Server::Staging).unwrap();
        std::fs::create_dir(first.join("acc-1")).unwrap();
        let again = open_server_dir(root.path(), Server::Staging).unwrap();
        assert_eq!(first, again);
    }

    #[test]
    fn a_directory_for_the_other_server_is_refused() {
        let root = root();
        let staging = open_server_dir(root.path(), Server::Staging).unwrap();
        // Someone renames staging/ to production/ by hand.
        std::fs::rename(&staging, server_dir(root.path(), Server::Production)).unwrap();
        let err = open_server_dir(root.path(), Server::Production).unwrap_err();
        assert!(
            matches!(
                &err,
                StorageError::WrongServer { wanted: Server::Production, found, .. } if found == "staging"
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains("never mixes"), "{err}");
    }

    #[test]
    fn an_unmarked_directory_with_data_is_refused() {
        let root = root();
        let dir = server_dir(root.path(), Server::Staging);
        std::fs::create_dir_all(dir.join("acc-1")).unwrap();
        let err = open_server_dir(root.path(), Server::Staging).unwrap_err();
        assert!(matches!(err, StorageError::Unmarked(_)), "{err:?}");
    }

    #[test]
    fn an_account_lock_is_exclusive_until_dropped() {
        let root = root();
        let dir = root.path().join("acc-1");
        let held = AccountLock::try_acquire(&dir)
            .unwrap()
            .expect("free at first");
        assert!(AccountLock::try_acquire(&dir).unwrap().is_none(), "held");
        drop(held);
        assert!(
            AccountLock::try_acquire(&dir).unwrap().is_some(),
            "released"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_for_a_held_lock_gives_up_as_busy() {
        let root = root();
        let dir = root.path().join("acc-1");
        let _held = AccountLock::try_acquire(&dir).unwrap().unwrap();
        let err = AccountLock::acquire(&dir, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::Busy(_)), "{err:?}");
        assert!(err.to_string().contains("another Lunfa process"), "{err}");
    }

    #[test]
    fn an_explicit_root_wins() {
        let root = root();
        assert_eq!(data_root(Some(root.path())).unwrap(), root.path());
    }

    #[test]
    fn one_process_holds_a_server_directory_and_lets_go_when_done() {
        let root = root();
        let dir = open_server_dir(root.path(), Server::Staging).unwrap();
        let held = InstanceLock::try_acquire(&dir).unwrap().unwrap();
        assert!(InstanceLock::try_acquire(&dir).unwrap().is_none(), "held");
        // The other server's directory is not held.
        let other = open_server_dir(root.path(), Server::Production).unwrap();
        assert!(InstanceLock::try_acquire(&other).unwrap().is_some());
        drop(held);
        assert!(InstanceLock::try_acquire(&dir).unwrap().is_some(), "let go");
    }
}
