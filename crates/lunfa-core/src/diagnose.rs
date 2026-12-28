//! `lunfa-cli --diagnose`: the startup checks without a UI (`SPEC.md`, "Startup"; #29).
//!
//! Every check has a time limit, says what it found in plain words, and changes nothing:
//! it never makes a key or a database.

use std::fmt;
use std::path::Path;

use crate::db::APP_DB_FILE;
use crate::ids::AccountId;
use crate::secrets::{
    KeyringScope, SecretName, SecretStore, has_app_db_key, keyring_locked, read_app_db_key, unlock,
};
use crate::server::Server;
use crate::storage::account_dir;

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// All good.
    Ok(String),
    /// Startup would fail or hang: what to do about it.
    Fail(String),
}

/// One check and what it found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// What was checked, such as `keyring`.
    pub name: String,
    /// What it found.
    pub outcome: Outcome,
}

impl Check {
    /// A check that passed.
    #[must_use]
    pub fn ok(name: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            outcome: Outcome::Ok(text.into()),
        }
    }

    /// A check that failed, and what to do about it.
    #[must_use]
    pub fn fail(name: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            outcome: Outcome::Fail(text.into()),
        }
    }

    /// True if the check failed.
    #[must_use]
    pub fn failed(&self) -> bool {
        matches!(self.outcome, Outcome::Fail(_))
    }
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.outcome {
            Outcome::Ok(text) => write!(f, "ok    {}: {text}", self.name),
            Outcome::Fail(text) => write!(f, "FAIL  {}: {text}", self.name),
        }
    }
}

/// The keyring checks: the platform's pre-flight (on Linux, Secret Service and its
/// default collection), then unlocking the keyring, then each account's database key.
/// Accounts are the directories in `server_dir`, which may not exist yet. Reading a key may show the keyring's
/// confirmation prompt, as at startup.
pub async fn keyring_checks(
    store: &impl SecretStore,
    server: Server,
    server_dir: &Path,
) -> Vec<Check> {
    let mut checks = store.preflight().await;
    if checks.iter().any(Check::failed) {
        // Unlocking would only wait for a keyring that isn't there.
        return checks;
    }
    match unlock(store).await {
        Ok(()) => checks.push(Check::ok("keyring", "opened and unlocked")),
        Err(err) => {
            let text = if keyring_locked(store).await == Some(true) {
                format!(
                    "the keyring is locked and was not unlocked ({err}). Unlock it in your \
                     keyring app (GNOME Keyring: Passwords and Keys; KeePassXC: open its \
                     database); Lunfa goes on by itself once it is unlocked"
                )
            } else {
                err.to_string()
            };
            checks.push(Check::fail("keyring", text));
            return checks;
        }
    }
    let accounts = match accounts_on_disk(server_dir) {
        Ok(accounts) => accounts,
        Err(err) => {
            checks.push(Check::fail(
                "accounts",
                format!("could not list {}: {err}", server_dir.display()),
            ));
            return checks;
        }
    };
    if accounts.is_empty() {
        checks.push(Check::ok("accounts", "none linked yet"));
    }
    for account in accounts {
        checks.push(account_check(store, server, server_dir, &account).await);
    }
    checks
}

async fn account_check(
    store: &impl SecretStore,
    server: Server,
    server_dir: &Path,
    account: &AccountId,
) -> Check {
    let name = format!("account {account}");
    let db = account_dir(server_dir, account).join(APP_DB_FILE);
    let exists = match db.try_exists() {
        Ok(exists) => exists,
        Err(err) => return Check::fail(name, format!("could not look at {}: {err}", db.display())),
    };
    let scope = match KeyringScope::read(server_dir) {
        Ok(scope) => scope,
        Err(err) => return Check::fail(name, err.to_string()),
    };
    if account_dir(server_dir, account)
        .join(crate::passphrase::WRAPPED_KEY_FILE)
        .exists()
    {
        return locked_check(store, server, scope.as_ref(), account, name).await;
    }
    if exists {
        return key_check(store, server, scope.as_ref(), account, &db, name).await;
    }
    let scoped = match &scope {
        Some(scope) => has_app_db_key(store, &SecretName::app_db(server, scope, account)).await,
        None => Ok(false),
    };
    match scoped {
        Err(err) => Check::fail(name, err.to_string()),
        Ok(true) => Check::ok(name, "key there; the database is made at next start"),
        Ok(false) => Check::ok(name, "no app database yet; made at next start"),
    }
}

/// An account with an app database: its key is looked for where startup looks, in the
/// same order (this folder's own entry, the one it had before it was copied or moved,
/// the old shared name), and the first one found must open the database, as it must at
/// startup. The database is only read.
async fn key_check(
    store: &impl SecretStore,
    server: Server,
    scope: Option<&KeyringScope>,
    account: &AccountId,
    db: &Path,
    name: String,
) -> Check {
    let own = scope.map_or_else(
        || SecretName::legacy_app_db(server, account),
        |scope| SecretName::app_db(server, scope, account),
    );
    let mut places = Vec::new();
    if let Some(scope) = scope {
        places.push((
            SecretName::app_db(server, scope, account),
            "app database and its key are both there, and the key opens it".to_owned(),
        ));
        if let Some(previous) = scope.previous() {
            places.push((
                SecretName::app_db(server, &previous, account),
                "app database there, its key under the name this folder had before it was \
                 copied or moved, and the key opens it; the next start copies it to this \
                 folder's own entry"
                    .to_owned(),
            ));
        }
    }
    let legacy = SecretName::legacy_app_db(server, account);
    places.push((
        legacy.clone(),
        if scope.is_some() {
            format!(
                "app database there, its key under the old shared name {legacy}, and the \
                 key opens it; the next start copies it to this data folder's own entry"
            )
        } else {
            "app database and its key are both there, and the key opens it".to_owned()
        },
    ));
    for (secret, fine) in places {
        let key = match read_app_db_key(store, &secret).await {
            Ok(Some(key)) => key,
            Ok(None) => continue,
            Err(err) => return Check::fail(name, err.to_string()),
        };
        return match crate::db::key_opens(db, &key).await {
            Ok(true) => Check::ok(name, fine),
            Ok(false) => Check::fail(
                name,
                format!(
                    "the keyring entry {secret} holds a key that does not open the app \
                     database, so startup stops at this account. Was the keyring entry \
                     replaced, or the folder restored from elsewhere? Restoring the entry \
                     opens it again; otherwise link the account again as a new one"
                ),
            ),
            // A database made but not closed yet (its pages still in its log): the key
            // is there, and can't be tried until Lunfa closes the database once.
            Err(crate::db::DbError::TooShortToCheck) => Check::ok(
                name,
                "app database and its key are both there; the key can't be tried yet, as \
                 the database's data is still in its log (it can be once Lunfa has closed \
                 it)",
            ),
            Err(err) => Check::fail(
                name,
                format!("could not check the key against the app database: {err}"),
            ),
        };
    }
    Check::fail(
        name,
        format!(
            "the app database exists but the keyring has no key {own}; Lunfa will not make \
             a new one over it. Was the keyring reset, or is another keyring database open?"
        ),
    )
}

/// An account whose key is in its passphrase-protected file (the app lock is on): the
/// lock is complete only if no older keyring entry is left that may hold the same key.
/// The entries are named, never read out.
async fn locked_check(
    store: &impl SecretStore,
    server: Server,
    scope: Option<&KeyringScope>,
    account: &AccountId,
    name: String,
) -> Check {
    let mut names = vec![SecretName::legacy_app_db(server, account)];
    if let Some(previous) = scope.and_then(KeyringScope::previous) {
        names.push(SecretName::app_db(server, &previous, account));
    }
    let mut left = Vec::new();
    for entry in names {
        match has_app_db_key(store, &entry).await {
            Ok(true) => left.push(entry.to_string()),
            Ok(false) => {}
            Err(err) => return Check::fail(name, err.to_string()),
        }
    }
    if left.is_empty() {
        Check::ok(name, "key protected by the app lock's passphrase")
    } else {
        Check::fail(
            name,
            format!(
                "the app lock is on, but the keyring still holds {}, which may be a copy of \
                 this account's key: turn the lock on again and remove old key copies",
                left.join(" and ")
            ),
        )
    }
}

/// The account directories in `server_dir`, by name. Anything else is skipped. A
/// directory that doesn't exist yet holds no accounts.
fn accounts_on_disk(server_dir: &Path) -> std::io::Result<Vec<AccountId>> {
    let mut accounts = Vec::new();
    let entries = match std::fs::read_dir(server_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(accounts),
        Err(err) => return Err(err),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        if let Some(account) = entry
            .file_name()
            .to_str()
            .and_then(|name| AccountId::try_from(name).ok())
        {
            accounts.push(account);
        }
    }
    accounts.sort();
    Ok(accounts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemorySecretStore;

    /// `account`'s keyring entry in the data folder at `server_dir`.
    fn scoped(server_dir: &Path, account: &AccountId) -> SecretName {
        let scope = KeyringScope::open(server_dir).unwrap();
        SecretName::app_db(Server::Staging, &scope, account)
    }

    #[tokio::test]
    async fn accounts_with_and_without_keys_are_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemorySecretStore::new();
        let fine = AccountId::try_from("acc-1").unwrap();
        let orphan = AccountId::try_from("acc-2").unwrap();
        let fresh = AccountId::try_from("acc-3").unwrap();
        for account in [&fine, &orphan] {
            let path = account_dir(dir.path(), account);
            std::fs::create_dir_all(&path).unwrap();
            // A real database: the check opens it with the key.
            let db = crate::db::AppDb::open(
                &path.join(APP_DB_FILE),
                &crate::db::DbKey::from_bytes([7; 32]),
            )
            .await
            .unwrap();
            db.close().await;
        }
        std::fs::create_dir_all(account_dir(dir.path(), &fresh)).unwrap();
        std::fs::write(dir.path().join("lunfa-server"), b"staging\n").unwrap();
        store
            .set(&scoped(dir.path(), &fine), &[7; 32])
            .await
            .unwrap();

        let checks = keyring_checks(&store, Server::Staging, dir.path()).await;
        let lines: Vec<String> = checks.iter().map(ToString::to_string).collect();
        let failed: Vec<&Check> = checks.iter().filter(|c| c.failed()).collect();
        assert_eq!(failed.len(), 1, "{lines:#?}");
        assert_eq!(failed[0].name, "account acc-2");
        assert!(lines.iter().any(|l| l.starts_with("ok    account acc-1")));
        assert!(lines.iter().any(|l| l.starts_with("ok    account acc-3")));
        // Nothing was made.
        let made = scoped(dir.path(), &fresh);
        assert!(store.get(&made).await.unwrap().is_none());
    }

    /// A database made but never closed has its pages in its log, and its main file is
    /// too short to try a key on (keyring matrix row 8 on macOS and Windows, 27/12): the
    /// key is there, so that is not a failure.
    #[tokio::test]
    async fn a_database_still_in_its_log_is_not_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lunfa-server"), b"staging\n").unwrap();
        let store = MemorySecretStore::new();
        let account = AccountId::try_from("acc-1").unwrap();
        let path = account_dir(dir.path(), &account);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join(APP_DB_FILE), b"").unwrap();
        store
            .set(&scoped(dir.path(), &account), &[7; 32])
            .await
            .unwrap();
        let checks = keyring_checks(&store, Server::Staging, dir.path()).await;
        let lines: Vec<String> = checks.iter().map(ToString::to_string).collect();
        assert!(checks.iter().all(|c| !c.failed()), "{lines:#?}");
        assert!(
            lines
                .iter()
                .any(|l| l
                    .starts_with("ok    account acc-1: app database and its key are both there")),
            "{lines:#?}"
        );
    }

    #[tokio::test]
    async fn a_key_that_does_not_open_its_database_fails_and_nothing_changes() {
        use crate::db::{AppDb, DbKey};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lunfa-server"), b"staging\n").unwrap();
        let store = MemorySecretStore::new();
        let (good, bad) = (
            AccountId::try_from("acc-1").unwrap(),
            AccountId::try_from("acc-2").unwrap(),
        );
        for account in [&good, &bad] {
            let path = account_dir(dir.path(), account);
            std::fs::create_dir_all(&path).unwrap();
            let db = AppDb::open(&path.join(APP_DB_FILE), &DbKey::from_bytes([4; 32]))
                .await
                .unwrap();
            db.close().await;
        }
        store
            .set(&scoped(dir.path(), &good), &[4; 32])
            .await
            .unwrap();
        // Under the old shared name, as the live run found it: a key, but not this one.
        let legacy = SecretName::legacy_app_db(Server::Staging, &bad);
        store.set(&legacy, &[5; 32]).await.unwrap();
        let before = std::fs::read(account_dir(dir.path(), &bad).join(APP_DB_FILE)).unwrap();

        let checks = keyring_checks(&store, Server::Staging, dir.path()).await;
        let lines = lines(&checks);
        let failed: Vec<&Check> = checks.iter().filter(|c| c.failed()).collect();
        assert_eq!(failed.len(), 1, "{lines:#?}");
        assert_eq!(failed[0].name, "account acc-2");
        assert!(
            failed[0].to_string().contains("does not open"),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("ok    account acc-1")),
            "{lines:#?}"
        );
        assert_eq!(
            std::fs::read(account_dir(dir.path(), &bad).join(APP_DB_FILE)).unwrap(),
            before,
            "only read"
        );
        assert!(
            store
                .get(&scoped(dir.path(), &bad))
                .await
                .unwrap()
                .is_none()
        );
        let kept = store.get(&legacy).await.unwrap().map(|k| k.to_vec());
        assert_eq!(kept, Some(vec![5; 32]), "left as it was");
    }

    #[tokio::test]
    async fn a_server_directory_not_made_yet_has_no_accounts_and_stays_unmade() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("production");
        let checks = keyring_checks(&MemorySecretStore::new(), Server::Production, &dir).await;
        let lines: Vec<String> = checks.iter().map(ToString::to_string).collect();
        assert!(!checks.iter().any(Check::failed), "{lines:#?}");
        assert!(
            lines.iter().any(|l| l == "ok    accounts: none linked yet"),
            "{lines:#?}"
        );
        assert!(!dir.exists());
    }

    /// A keyring whose pre-flight and unlock can fail, counting unlock attempts.
    #[derive(Debug, Default)]
    struct Scripted {
        preflight_fails: bool,
        unlock_fails: bool,
        /// What `is_locked` says.
        locked: Option<bool>,
        unlocks: std::sync::atomic::AtomicUsize,
        inner: MemorySecretStore,
    }

    impl SecretStore for Scripted {
        fn prompts_on_access(&self) -> bool {
            false
        }
        async fn preflight(&self) -> Vec<Check> {
            if self.preflight_fails {
                vec![Check::fail("secret service", "nothing answers")]
            } else {
                vec![Check::ok("secret service", "answers")]
            }
        }
        async fn unlock(&self) -> Result<(), crate::secrets::StoreError> {
            self.unlocks
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.unlock_fails {
                Err(crate::secrets::StoreError::Unavailable(
                    "locked for good".to_owned(),
                ))
            } else {
                Ok(())
            }
        }
        async fn is_locked(&self) -> Result<Option<bool>, crate::secrets::StoreError> {
            Ok(self.locked)
        }
        async fn get(
            &self,
            name: &SecretName,
        ) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, crate::secrets::StoreError> {
            self.inner.get(name).await
        }
        async fn set(
            &self,
            name: &SecretName,
            secret: &[u8],
        ) -> Result<(), crate::secrets::StoreError> {
            self.inner.set(name, secret).await
        }
    }

    fn lines(checks: &[Check]) -> Vec<String> {
        checks.iter().map(ToString::to_string).collect()
    }

    fn with_account(dir: &Path, account: &AccountId, db: bool) {
        let path = account_dir(dir, account);
        std::fs::create_dir_all(&path).unwrap();
        if db {
            std::fs::write(path.join(APP_DB_FILE), b"x").unwrap();
        }
    }

    #[tokio::test]
    async fn a_failed_preflight_stops_before_unlocking_a_keyring_that_isnt_there() {
        let dir = tempfile::tempdir().unwrap();
        with_account(dir.path(), &AccountId::try_from("acc-1").unwrap(), true);
        let store = Scripted {
            preflight_fails: true,
            ..Scripted::default()
        };
        let checks = keyring_checks(&store, Server::Staging, dir.path()).await;
        assert_eq!(
            lines(&checks),
            ["FAIL  secret service: nothing answers"],
            "no keyring or account lines after a failed pre-flight"
        );
        assert_eq!(store.unlocks.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_locked_keyring_is_named_in_plain_words() {
        let dir = tempfile::tempdir().unwrap();
        let store = Scripted {
            unlock_fails: true,
            locked: Some(true),
            ..Scripted::default()
        };
        let checks = keyring_checks(&store, Server::Staging, dir.path()).await;
        let last = lines(&checks).pop().unwrap();
        assert!(
            last.starts_with("FAIL  keyring: the keyring is locked and was not unlocked"),
            "{last}"
        );
        assert!(last.contains("goes on by itself"), "{last}");
    }

    #[tokio::test]
    async fn a_keyring_that_wont_unlock_is_reported_and_stops_the_checks() {
        let dir = tempfile::tempdir().unwrap();
        with_account(dir.path(), &AccountId::try_from("acc-1").unwrap(), true);
        let store = Scripted {
            unlock_fails: true,
            ..Scripted::default()
        };
        let checks = keyring_checks(&store, Server::Staging, dir.path()).await;
        assert_eq!(
            lines(&checks),
            [
                "ok    secret service: answers",
                "FAIL  keyring: no keyring is available: locked for good",
            ]
        );
    }

    #[tokio::test]
    async fn an_entry_that_is_not_a_key_fails_its_account_and_stays_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let account = AccountId::try_from("acc-1").unwrap();
        with_account(dir.path(), &account, true);
        let store = MemorySecretStore::new();
        let name = scoped(dir.path(), &account);
        store.set(&name, b"too short").await.unwrap();
        let checks = keyring_checks(&store, Server::Staging, dir.path()).await;
        let failed: Vec<String> = lines(&checks)
            .into_iter()
            .filter(|l| l.starts_with("FAIL"))
            .collect();
        assert_eq!(
            failed,
            [format!(
                "FAIL  account acc-1: the keyring's entry {name} is not a database key"
            )]
        );
        assert_eq!(
            store.get(&name).await.unwrap().unwrap().as_slice(),
            b"too short"
        );
    }

    #[tokio::test]
    async fn a_key_without_a_database_is_fine_the_database_comes_at_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let account = AccountId::try_from("acc-1").unwrap();
        with_account(dir.path(), &account, false);
        let store = MemorySecretStore::new();
        store
            .set(&scoped(dir.path(), &account), &[7; 32])
            .await
            .unwrap();
        let checks = keyring_checks(&store, Server::Staging, dir.path()).await;
        assert!(
            lines(&checks).contains(
                &"ok    account acc-1: key there; the database is made at next start".to_owned()
            ),
            "{:#?}",
            lines(&checks)
        );
        assert!(!account_dir(dir.path(), &account).join(APP_DB_FILE).exists());
    }

    #[tokio::test]
    async fn a_server_path_that_is_a_file_fails_the_accounts_check() {
        let dir = tempfile::tempdir().unwrap();
        let server_dir = dir.path().join("staging");
        std::fs::write(&server_dir, b"not a directory").unwrap();
        let checks = keyring_checks(&MemorySecretStore::new(), Server::Staging, &server_dir).await;
        let last = checks.last().unwrap();
        assert_eq!(last.name, "accounts");
        assert!(last.failed(), "{:#?}", lines(&checks));
    }

    #[test]
    fn only_account_shaped_directories_count_as_accounts() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["acc-2", "acc-1", "Not-An-Id", ".hidden"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("acc-3"), b"a file, not an account").unwrap();
        let found: Vec<String> = accounts_on_disk(dir.path())
            .unwrap()
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(found, ["acc-1", "acc-2"]);
    }
}
