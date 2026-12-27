//! Opening an account's app database with its key from the OS keyring, the first steps
//! of `SPEC.md`'s startup ("keyring → open database → ..."; #28, #29).
//!
//! [`open_app_db`] holds the account's [`AccountLock`] from reading the key until the
//! database file exists, so two processes starting a new account at once (the app and
//! `lunfa-cli`) cannot each store a key: the second would overwrite the first's in the
//! keyring and leave its database unreadable (review of #72, point 3). If the keyring
//! write times out or is cancelled, it may still land later, so the lock is then kept
//! until the process exits ([`AccountLock::keep_until_exit`]).

use std::path::Path;

use tokio_util::sync::CancellationToken;

use crate::api::StartupState;
use crate::db::{APP_DB_FILE, AppDb, DbError, DbKey};
use crate::ids::AccountId;
use crate::passphrase::{
    Passphrase, PassphraseError, WRAPPED_KEY_FILE, read_wrapped_key, write_wrapped_key,
};
use crate::secrets::{
    KeyError, KeyringScope, SecretName, SecretStore, app_db_key, put_app_db_key, read_app_db_key,
};
use crate::server::Server;
use crate::storage::{ACCOUNT_LOCK_WAIT, AccountLock, StorageError, account_dir};

/// Where the core finds the app databases at startup, and the keyring holding their
/// keys. Without one (the fake and demo backends), the core opens no database.
#[derive(Debug)]
pub struct StartupPlan<S> {
    /// The servers the accounts belong to; part of each key's name.
    pub server: Server,
    /// The server's data directory, from [`crate::storage::open_server_dir`].
    pub server_dir: std::path::PathBuf,
    /// The keyring.
    pub store: S,
}

/// Why an app database did not open. Never holds a key.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OpenError {
    /// The account directory or its lock.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// The keyring.
    #[error(transparent)]
    Key(#[from] KeyError),
    /// The database.
    #[error(transparent)]
    Db(#[from] DbError),
    /// The passphrase-protected key file ([`crate::passphrase`]).
    #[error(transparent)]
    Passphrase(#[from] PassphraseError),
    /// The account's key is protected by a passphrase, and none was given.
    #[error("this account's key is protected by a passphrase: enter it to open the database")]
    NeedsPassphrase,
    /// A passphrase was given, but the account's key is only in the keyring.
    #[error(
        "this account's key is kept in the keyring, not by a passphrase: the keyring has to \
         work to open it"
    )]
    KeyringOnly,
    /// Shutdown began before the database opened.
    #[error("cancelled: Lunfa is shutting down")]
    Cancelled,
    /// This data folder is a copy (or was moved), and the original's keyring entry no
    /// longer opens this database: the original turned the app lock on, or linked the
    /// account again, after the copy was made.
    #[error(
        "this data folder is a copy of another one, and the original has since turned the \
         app lock on or linked this account again: its key no longer opens this copy"
    )]
    CopyKeyGone,
}

/// Opens `account`'s app database, creating it and its key if this is a new account.
/// Returns it with the key for the account's presage store
/// ([`DbKey::presage_store_key`]), for [`crate::Backend::attach_store_key`].
///
/// The key comes from the passphrase-protected [`WRAPPED_KEY_FILE`] when the account has
/// one (then `passphrase` is needed and the keyring is never asked), otherwise from the
/// keyring. With `passphrase`, a new account's key is protected by it instead of being
/// stored in the keyring.
///
/// Calls `on_step` with [`StartupState::Keyring`] before asking the keyring and
/// [`StartupState::OpenDatabase`] before opening the file.
///
/// `cancel` stops the wait for the lock and the keyring, not the database step: a
/// database dropped half-open, without [`AppDb::close`], can crash the process at exit,
/// so once opening starts it finishes and the caller closes it.
///
/// For a new account, if the key step times out or is cancelled, the account's lock is
/// kept until the process exits, since the keyring may still store the key.
///
/// # Errors
///
/// [`OpenError::Storage`] if the directory cannot be used or another process holds its
/// lock past [`ACCOUNT_LOCK_WAIT`]; [`OpenError::Key`] if the keyring times out, fails,
/// or has no key for an existing database; [`OpenError::Db`] if the key does not open
/// the file or the file cannot be opened; [`OpenError::Cancelled`] if `cancel` fired
/// before the database step.
pub async fn open_app_db(
    store: &impl SecretStore,
    server: Server,
    server_dir: &Path,
    account: &AccountId,
    passphrase: Option<&Passphrase>,
    cancel: &CancellationToken,
    on_step: &mut dyn FnMut(StartupState),
) -> Result<(AppDb, DbKey), OpenError> {
    let dir = account_dir(server_dir, account);
    let lock = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(OpenError::Cancelled),
        lock = AccountLock::acquire(&dir, ACCOUNT_LOCK_WAIT) => lock?,
    };
    let path = dir.join(APP_DB_FILE);
    let exists = path.try_exists().map_err(|source| StorageError::Io {
        path: path.clone(),
        source,
    })?;
    on_step(StartupState::Keyring);
    let wrapped = dir.join(WRAPPED_KEY_FILE);
    let has_wrapped = wrapped.try_exists().map_err(|source| StorageError::Io {
        path: wrapped.clone(),
        source,
    })?;
    if has_wrapped || passphrase.is_some() {
        let Some(passphrase) = passphrase else {
            return Err(OpenError::NeedsPassphrase);
        };
        let key = if has_wrapped {
            // Argon2id runs on the blocking pool; not raced against `cancel` (a second or
            // so, and nothing is written).
            read_wrapped_key(&dir, passphrase.clone()).await?
        } else if exists {
            return Err(OpenError::KeyringOnly);
        } else {
            let key = DbKey::random().map_err(PassphraseError::Random)?;
            let copy = DbKey::from_slice(key.as_bytes())
                .ok_or(PassphraseError::BadFile("the new key has the wrong length"))?;
            write_wrapped_key(&dir, copy, passphrase.clone()).await?;
            key
        };
        on_step(StartupState::OpenDatabase);
        let db = AppDb::open(&path, &key).await?;
        drop(lock);
        return Ok((db, key.presage_store_key()));
    }
    let scope = KeyringScope::open(server_dir)?;
    let name = SecretName::app_db(server, &scope, account);
    if exists {
        // A database whose key is under another name: the folder's name before it was
        // copied or moved, or the old name shared by every data folder (before #306).
        // Copy the key to this folder's own name.
        let moved = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(OpenError::Cancelled),
            moved = move_old_key(store, server, &scope, account, &name, &path) => moved,
        };
        match moved? {
            Moved::Opened(opened) => {
                on_step(StartupState::OpenDatabase);
                drop(lock);
                return Ok(opened);
            }
            Moved::CopyKeyGone => return Err(OpenError::CopyKeyGone),
            Moved::NotNeeded => {}
        }
    }
    // A new database gets a new key under this folder's own name: an old-style entry
    // of the same account, which another data folder may use, is never reused.
    let key = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(OpenError::Cancelled),
        key = app_db_key(store, &name, exists) => key.map_err(OpenError::from),
    };
    let key = match key {
        Ok(key) => key,
        Err(err) => {
            let write_may_land = !exists
                && matches!(
                    err,
                    OpenError::Cancelled | OpenError::Key(KeyError::Timeout(_))
                );
            if write_may_land {
                // Another process must not make a second key while ours may still land.
                tracing::warn!(%account, "keeping the account locked until exit: a keyring write may still land");
                lock.keep_until_exit();
            }
            return Err(err);
        }
    };
    on_step(StartupState::OpenDatabase);
    // Not raced against `cancel`: see above.
    let db = AppDb::open(&path, &key).await?;
    // The file exists now: a second process will find it and read the same key.
    drop(lock);
    Ok((db, key.presage_store_key()))
}

/// What [`move_old_key`] did.
enum Moved {
    /// The key was under another name, opened the database, and was copied.
    Opened((AppDb, DbKey)),
    /// The folder is a copy, and no old name's key opens its database any more.
    CopyKeyGone,
    /// Nothing to move: the folder's own name holds a key, or no old one opens it.
    NotNeeded,
}

/// For a database that exists but has no key under this folder's name `name`: its key
/// under the folder's previous scope (before it was copied or moved), else under the
/// old name shared by every data folder ([`SecretName::legacy_app_db`]), whichever
/// opens the database. That key is then also stored under `name` (and read back), so
/// the next start uses it. Neither old entry is ever removed or changed: the original
/// folder, or another data folder, may still be using it.
async fn move_old_key(
    store: &impl SecretStore,
    server: Server,
    scope: &KeyringScope,
    account: &AccountId,
    name: &SecretName,
    path: &Path,
) -> Result<Moved, OpenError> {
    if read_app_db_key(store, name).await?.is_some() {
        return Ok(Moved::NotNeeded);
    }
    let previous = scope.previous();
    let mut old = Vec::new();
    if let Some(previous) = &previous {
        old.push(SecretName::app_db(server, previous, account));
    }
    old.push(SecretName::legacy_app_db(server, account));
    for old in old {
        let Some(key) = read_app_db_key(store, &old).await? else {
            continue;
        };
        let db = match AppDb::open(path, &key).await {
            Ok(db) => db,
            Err(err) => {
                // Another folder's key, or the original's newer one: not this database's.
                tracing::warn!(%account, error = %err, "an older keyring entry doesn't open this database");
                continue;
            }
        };
        match put_app_db_key(store, name, &key).await {
            Ok(()) => {
                tracing::info!(%account, "copied the key to this data folder's own keyring entry")
            }
            // Opens all the same; the copy is tried again at the next start.
            Err(err) => {
                tracing::warn!(%account, error = %err, "could not copy the key to this data folder's own entry")
            }
        }
        return Ok(Moved::Opened((db, key.presage_store_key())));
    }
    Ok(if previous.is_some() {
        Moved::CopyKeyGone
    } else {
        Moved::NotNeeded
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemorySecretStore;

    fn account() -> AccountId {
        AccountId::try_from("acc-1").unwrap()
    }

    #[tokio::test]
    async fn a_new_account_gets_a_database_that_opens_again_with_the_same_key() {
        let root = tempfile::tempdir().unwrap();
        let store = MemorySecretStore::new();
        let mut steps = Vec::new();
        let mut on_step = |s| steps.push(s);
        let (db, _) = open_app_db(
            &store,
            Server::Staging,
            root.path(),
            &account(),
            None,
            &CancellationToken::new(),
            &mut on_step,
        )
        .await
        .unwrap();
        db.close().await;
        assert_eq!(steps, [StartupState::Keyring, StartupState::OpenDatabase]);
        assert!(root.path().join("acc-1").join(APP_DB_FILE).exists());

        let (again, store_key) = open_app_db(
            &store,
            Server::Staging,
            root.path(),
            &account(),
            None,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .unwrap();
        assert!(again.schema_version().await.unwrap() > 0);
        again.close().await;
        // The presage store's key comes from the same keyring entry, every time.
        let key = store
            .get(&SecretName::app_db(
                Server::Staging,
                &KeyringScope::open(root.path()).unwrap(),
                &account(),
            ))
            .await
            .unwrap()
            .unwrap();
        let expected = DbKey::from_slice(&key).unwrap().presage_store_key();
        assert_eq!(*store_key.sqlcipher_pragma(), *expected.sqlcipher_pragma());
        assert_ne!(
            *store_key.sqlcipher_pragma(),
            *DbKey::from_slice(&key).unwrap().sqlcipher_pragma()
        );
    }

    #[tokio::test]
    async fn an_existing_database_whose_key_is_gone_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let (db, _) = open_app_db(
            &MemorySecretStore::new(),
            Server::Staging,
            root.path(),
            &account(),
            None,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .unwrap();
        db.close().await;
        let err = open_app_db(
            &MemorySecretStore::new(),
            Server::Staging,
            root.path(),
            &account(),
            None,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, OpenError::Key(KeyError::Missing(_))),
            "{err:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_made_while_another_process_holds_the_account() {
        let root = tempfile::tempdir().unwrap();
        let dir = account_dir(root.path(), &account());
        let _other = AccountLock::try_acquire(&dir).unwrap().unwrap();
        let store = MemorySecretStore::new();
        let err = open_app_db(
            &store,
            Server::Staging,
            root.path(),
            &account(),
            None,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, OpenError::Storage(StorageError::Busy(_))),
            "{err:?}"
        );
        let name = SecretName::app_db(
            Server::Staging,
            &KeyringScope::open(root.path()).unwrap(),
            &account(),
        );
        assert!(store.get(&name).await.unwrap().is_none(), "no key made");
        assert!(!dir.join(APP_DB_FILE).exists(), "no database made");
    }

    /// A keyring whose reads (`stuck_get`) or writes never answer, like a prompt nobody
    /// answers.
    #[derive(Debug)]
    struct StuckStore {
        stuck_get: bool,
    }

    impl SecretStore for StuckStore {
        fn prompts_on_access(&self) -> bool {
            false
        }

        async fn unlock(&self) -> Result<(), crate::secrets::StoreError> {
            Ok(())
        }

        async fn get(
            &self,
            _: &SecretName,
        ) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, crate::secrets::StoreError> {
            if self.stuck_get {
                std::future::pending::<()>().await;
            }
            Ok(None)
        }

        async fn set(&self, _: &SecretName, _: &[u8]) -> Result<(), crate::secrets::StoreError> {
            std::future::pending().await
        }
    }

    fn still_locked(root: &Path) -> bool {
        AccountLock::try_acquire(&account_dir(root, &account()))
            .unwrap()
            .is_none()
    }

    #[tokio::test(start_paused = true)]
    async fn a_timed_out_key_write_keeps_the_account_locked() {
        let root = tempfile::tempdir().unwrap();
        let err = open_app_db(
            &StuckStore { stuck_get: false },
            Server::Staging,
            root.path(),
            &account(),
            None,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, OpenError::Key(KeyError::Timeout(_))),
            "{err:?}"
        );
        assert!(still_locked(root.path()), "the write may still land");
        assert!(
            !account_dir(root.path(), &account())
                .join(APP_DB_FILE)
                .exists()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_write_cancelled_by_shutdown_keeps_the_account_locked() {
        let root = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let store = StuckStore { stuck_get: false };
        let mut on_step = |_| {};
        let account = account();
        let opening = open_app_db(
            &store,
            Server::Staging,
            root.path(),
            &account,
            None,
            &cancel,
            &mut on_step,
        );
        let quit = async {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            cancel.cancel();
        };
        let (opened, ()) = tokio::join!(opening, quit);
        let err = opened.unwrap_err();
        assert!(matches!(err, OpenError::Cancelled), "{err:?}");
        assert!(still_locked(root.path()), "the write may still land");
    }

    #[tokio::test(start_paused = true)]
    async fn a_timed_out_read_for_an_existing_database_lets_the_lock_go() {
        let root = tempfile::tempdir().unwrap();
        let dir = account_dir(root.path(), &account());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(APP_DB_FILE), b"x").unwrap();
        let err = open_app_db(
            &StuckStore { stuck_get: true },
            Server::Staging,
            root.path(),
            &account(),
            None,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, OpenError::Key(KeyError::Timeout(_))),
            "{err:?}"
        );
        assert!(
            !still_locked(root.path()),
            "nothing is written for an existing database"
        );
    }

    /// A database from before keyring scopes opens with its old shared key, which is
    /// copied to the folder's own entry and left in place for any other folder (#298).
    #[tokio::test]
    async fn an_old_style_key_moves_to_the_folders_own_entry_and_stays() {
        let root = tempfile::tempdir().unwrap();
        let store = MemorySecretStore::new();
        let dir = account_dir(root.path(), &account());
        std::fs::create_dir_all(&dir).unwrap();
        let key = DbKey::random().unwrap();
        let db = AppDb::open(&dir.join(APP_DB_FILE), &key).await.unwrap();
        db.close().await;
        let legacy = SecretName::legacy_app_db(Server::Staging, &account());
        store.set(&legacy, key.as_bytes()).await.unwrap();

        let (db, _) = open_app_db(
            &store,
            Server::Staging,
            root.path(),
            &account(),
            None,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .unwrap();
        db.close().await;
        let scope = KeyringScope::read(root.path()).unwrap().unwrap();
        let own = SecretName::app_db(Server::Staging, &scope, &account());
        assert_eq!(
            store.get(&own).await.unwrap().unwrap().as_slice(),
            key.as_bytes()
        );
        assert_eq!(
            store.get(&legacy).await.unwrap().unwrap().as_slice(),
            key.as_bytes()
        );
    }

    /// A new database never takes over an old-style entry (another folder's, maybe): it
    /// gets a key of its own, and the old entry stays as it was.
    #[tokio::test]
    async fn a_new_database_never_reuses_an_old_style_key() {
        let root = tempfile::tempdir().unwrap();
        let store = MemorySecretStore::new();
        let legacy = SecretName::legacy_app_db(Server::Staging, &account());
        store.set(&legacy, &[9; 32]).await.unwrap();
        let (db, key) = open_app_db(
            &store,
            Server::Staging,
            root.path(),
            &account(),
            None,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .unwrap();
        db.close().await;
        assert_ne!(
            key.as_bytes(),
            DbKey::from_slice(&[9; 32])
                .unwrap()
                .presage_store_key()
                .as_bytes()
        );
        let scope = KeyringScope::read(root.path()).unwrap().unwrap();
        let own = SecretName::app_db(Server::Staging, &scope, &account());
        assert_ne!(store.get(&own).await.unwrap().unwrap().as_slice(), [9; 32]);
        assert_eq!(
            store.get(&legacy).await.unwrap().unwrap().as_slice(),
            [9; 32]
        );
    }

    /// An old-style entry that doesn't open the database (another folder's key) is not
    /// copied: the account reports its key missing, and nothing is written.
    #[tokio::test]
    async fn an_old_style_key_that_does_not_open_the_database_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let store = MemorySecretStore::new();
        let dir = account_dir(root.path(), &account());
        std::fs::create_dir_all(&dir).unwrap();
        let db = AppDb::open(&dir.join(APP_DB_FILE), &DbKey::random().unwrap())
            .await
            .unwrap();
        db.close().await;
        let legacy = SecretName::legacy_app_db(Server::Staging, &account());
        store.set(&legacy, &[9; 32]).await.unwrap();
        let err = open_app_db(
            &store,
            Server::Staging,
            root.path(),
            &account(),
            None,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, OpenError::Key(KeyError::Missing(_))),
            "{err:?}"
        );
        let scope = KeyringScope::read(root.path()).unwrap().unwrap();
        let own = SecretName::app_db(Server::Staging, &scope, &account());
        assert!(store.get(&own).await.unwrap().is_none());
        assert_eq!(
            store.get(&legacy).await.unwrap().unwrap().as_slice(),
            [9; 32]
        );
    }
}
