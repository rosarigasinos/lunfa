//! Secrets in the OS keyring: today, each account's app database key ([`app_db_key`]).
//!
//! `SPEC.md`, "Storage and secrets" and "Startup"; `research/rust-qt-signal-stack.md`,
//! section 5; #28.
//!
//! - **Where:** [`OsSecretStore`]: on Linux `oo7`, which uses the Secret portal inside
//!   Flatpak and Secret Service on the host; on macOS the Keychain and on Windows the
//!   Credential Manager, through `keyring-core`. Tests use [`MemorySecretStore`].
//! - **Never hang.** Every call goes through a timeout: [`QUICK`], or [`PROMPT`] where the
//!   user may be asked to unlock or to confirm. Every supported platform can ask on each
//!   read or write (KeePassXC's "Confirm when passwords are retrieved by clients", the
//!   Keychain, Credential Manager), so today every real read and write gets [`PROMPT`]. Flare hangs forever at startup when KeePassXC exposes no
//!   group to Secret Service, because its keyring calls have none (`CLAUDE.md`). A timed-out
//!   call on macOS or Windows may leave a blocked thread behind; the app carries on.
//! - **Fail closed.** If the database exists but its key is gone, [`app_db_key`] fails with
//!   [`KeyError::Missing`]; it never makes a new key, which would hide the old data behind
//!   an error and invite deleting it.
//! - **Logs and errors never hold a secret**, only the secret's name.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use zeroize::Zeroizing;

use crate::db::DbKey;
use crate::diagnose::Check;
use crate::ids::AccountId;
use crate::server::Server;

/// The keyring "service" Lunfa's secrets are filed under. Deliberately not the app id,
/// which is still open (`SPEC.md`, D3): renaming it later would orphan every stored key.
pub const SERVICE: &str = "lunfa";
/// The limit for a keyring call that should not need the user.
pub const QUICK: Duration = Duration::from_secs(5);
/// The limit for a keyring call that may show an unlock prompt.
pub const PROMPT: Duration = Duration::from_secs(60);

/// The name of one secret in the keyring, such as `staging/3f9c…/acc-1/app-db`. Never
/// holds a phone number: account ids are Lunfa's own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecretName(String);

impl SecretName {
    /// The key of `account`'s app database on `server`, in the data folder `scope`
    /// stands for. Two data folders that both have an `acc-1` never share an entry.
    #[must_use]
    pub fn app_db(server: Server, scope: &KeyringScope, account: &AccountId) -> Self {
        Self(format!("{server}/{}/{account}/app-db", scope.id))
    }

    /// The name keys had before [`KeyringScope`] (until 27/12/2026): the same for every
    /// data folder. Read only, to move a folder's key to its own name; never written or
    /// removed, since another data folder may still be using it.
    #[must_use]
    pub fn legacy_app_db(server: Server, account: &AccountId) -> Self {
        Self(format!("{server}/{account}/app-db"))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SecretName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A keyring that failed. The text comes from the platform and names no secret value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// There is no keyring to use: no Secret Service, no portal, no access.
    #[error("no keyring is available: {0}")]
    Unavailable(String),
    /// The keyring answered with an error.
    #[error("the keyring failed: {0}")]
    Failed(String),
}

/// Where secrets are kept. Calls may block on the user; use them through [`app_db_key`]
/// and friends, which add the timeouts.
pub trait SecretStore: Send + Sync + fmt::Debug {
    /// True if reading or writing a secret may itself show a prompt (KeePassXC's access
    /// confirmation, Keychain, Credential Manager), so it gets [`PROMPT`] rather than
    /// [`QUICK`].
    fn prompts_on_access(&self) -> bool;

    /// Opens and unlocks the keyring. May show an unlock prompt.
    fn unlock(&self) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// Checks to run before trusting the keyring, for `--diagnose`: on Linux, that
    /// something provides Secret Service and exposes a default collection. Quick, never
    /// prompts. None by default.
    fn preflight(&self) -> impl Future<Output = Vec<Check>> + Send {
        std::future::ready(Vec::new())
    }

    /// Whether the keyring is locked right now, waiting for the user: `None` when the
    /// store can't tell (the default). Never prompts. On Linux it reads the default
    /// collection's `Locked` property, uncached, so it needs no signal from the keyring.
    fn is_locked(&self) -> impl Future<Output = Result<Option<bool>, StoreError>> + Send {
        std::future::ready(Ok(None))
    }

    /// The secret called `name`, or `None` if there is none.
    fn get(
        &self,
        name: &SecretName,
    ) -> impl Future<Output = Result<Option<Zeroizing<Vec<u8>>>, StoreError>> + Send;

    /// Stores `secret` as `name`, replacing any secret of that name.
    fn set(
        &self,
        name: &SecretName,
        secret: &[u8],
    ) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// Removes the secret called `name`; nothing to remove is fine. The default can't
    /// remove anything, so turning the app lock on fails rather than leave a copy of a
    /// key behind.
    fn delete(&self, name: &SecretName) -> impl Future<Output = Result<(), StoreError>> + Send {
        let _ = name;
        std::future::ready(Err(StoreError::Failed(
            "this keyring can't remove entries".to_owned(),
        )))
    }
}

/// The file in a server directory that holds its [`KeyringScope`].
pub const KEYRING_SCOPE_FILE: &str = "keyring-scope";

/// A random id for one data folder's server directory, part of each keyring entry's
/// name ([`SecretName::app_db`]). Without it, a test folder (`LUNFA_DATA_DIR`) and the
/// real one shared `staging/acc-1/app-db`, and cleaning up one deleted the other's key
/// (#298, live staging test).
///
/// Kept in [`KEYRING_SCOPE_FILE`]: the id, the directory's path, and the id it had
/// before, if any. A folder found at another path (copied, or moved) gets a new id,
/// so a copy never shares the original's entries; its keys are copied over from the
/// old id's entries as each database opens ([`KeyringScope::previous`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyringScope {
    id: String,
    previous: Option<String>,
    /// Where the folder was when it had `previous`, if known.
    previous_path: Option<String>,
}

impl KeyringScope {
    /// The scope of `server_dir`, made the first time, and made anew when the folder is
    /// not where the file says (a copy, or a move).
    ///
    /// # Errors
    ///
    /// [`crate::storage::StorageError::Io`] if the file can't be read or written, or
    /// holds something that is not a scope; a damaged file is never replaced.
    pub fn open(server_dir: &std::path::Path) -> Result<Self, crate::storage::StorageError> {
        let here = canonical(server_dir);
        let found = read_scope_file(server_dir)?;
        match (&found, &here) {
            (Some((scope, Some(path))), Some(here)) if path == here => return Ok(scope.clone()),
            // Written before the path was kept (or where it can't be known): the same
            // folder, now with its path, so a later copy is told apart.
            (Some((scope, None)), here) => {
                if here.is_some() {
                    write_scope_file(server_dir, scope, here.as_deref(), true)?;
                }
                return Ok(scope.clone());
            }
            (Some((scope, Some(_))), None) => return Ok(scope.clone()),
            _ => {}
        }
        let scope = Self {
            id: random_id(server_dir)?,
            previous_path: found.as_ref().and_then(|(_, path)| path.clone()),
            previous: found.map(|(scope, _)| scope.id),
        };
        let replace = scope.previous.is_some();
        write_scope_file(server_dir, &scope, here.as_deref(), replace)?;
        Ok(read_scope_file(server_dir)?.map_or(scope, |(kept, _)| kept))
    }

    /// The scope of `server_dir` as its file says, or `None` if it has none yet. Writes
    /// nothing (for `--diagnose` and cleanup).
    ///
    /// # Errors
    ///
    /// [`crate::storage::StorageError::Io`] if the file can't be read or isn't a scope.
    pub fn read(
        server_dir: &std::path::Path,
    ) -> Result<Option<Self>, crate::storage::StorageError> {
        Ok(read_scope_file(server_dir)?.map(|(scope, _)| scope))
    }

    /// The scope this folder had before it was copied or moved, whose entries still hold
    /// its keys until they are copied to this scope.
    #[must_use]
    pub fn previous(&self) -> Option<Self> {
        self.previous.clone().map(|id| Self {
            id,
            previous: None,
            previous_path: None,
        })
    }

    /// Whether the folder this one was copied or moved from is gone: its old path no
    /// longer holds a scope file with the previous id. Then the previous scope's entries
    /// belong to nobody else. `false` when that can't be told.
    #[must_use]
    pub fn previous_is_gone(&self) -> bool {
        let (Some(id), Some(path)) = (&self.previous, &self.previous_path) else {
            return false;
        };
        match read_scope_file(std::path::Path::new(path)) {
            Ok(Some((there, _))) => there.id != *id,
            Ok(None) => true,
            Err(_) => false,
        }
    }

    /// A fixed scope, for tests.
    #[doc(hidden)]
    #[must_use]
    pub fn for_tests(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            previous: None,
            previous_path: None,
        }
    }
}

/// The folder's canonical path, as one line of text. `None` when it can't be known or
/// written as one line (a newline in it): such a folder isn't told apart from copies.
fn canonical(dir: &std::path::Path) -> Option<String> {
    std::fs::canonicalize(dir)
        .ok()
        .and_then(|path| path.to_str().map(str::to_owned))
        .filter(|path| !path.contains(['\n', '\r']))
}

fn is_scope_id(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn random_id(server_dir: &std::path::Path) -> Result<String, crate::storage::StorageError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|err| crate::storage::StorageError::Io {
        path: server_dir.join(KEYRING_SCOPE_FILE),
        source: std::io::Error::other(err.to_string()),
    })?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The scope file's scope and the path it was written for (`None` if it names none).
fn read_scope_file(
    server_dir: &std::path::Path,
) -> Result<Option<(KeyringScope, Option<String>)>, crate::storage::StorageError> {
    let path = server_dir.join(KEYRING_SCOPE_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(crate::storage::StorageError::Io { path, source }),
    };
    let mut lines = text.lines();
    let id = lines.next().unwrap_or_default().trim();
    let dir = lines
        .next()
        .map(str::to_owned)
        .filter(|dir| !dir.is_empty());
    let previous = lines.next().map(str::trim).filter(|id| !id.is_empty());
    let previous_path = lines
        .next()
        .map(str::to_owned)
        .filter(|path| !path.is_empty());
    if !is_scope_id(id) || previous.is_some_and(|id| !is_scope_id(id)) {
        return Err(crate::storage::StorageError::Io {
            path,
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, "not a keyring scope"),
        });
    }
    let scope = KeyringScope {
        id: id.to_owned(),
        previous: previous.map(str::to_owned),
        previous_path,
    };
    Ok(Some((scope, dir)))
}

/// Writes the scope file: to a temporary file first, so a crash never leaves half of
/// one. A new folder's file (`replace` false) is put in place without replacing one
/// another process wrote meanwhile; a copied folder's file, or one gaining its path,
/// replaces the one there (a copy's old id stays in `previous`).
fn write_scope_file(
    server_dir: &std::path::Path,
    scope: &KeyringScope,
    here: Option<&str>,
    replace: bool,
) -> Result<(), crate::storage::StorageError> {
    use std::io::Write as _;
    let path = server_dir.join(KEYRING_SCOPE_FILE);
    let io = |source| crate::storage::StorageError::Io {
        path: path.clone(),
        source,
    };
    let text = format!(
        "{}\n{}\n{}\n{}\n",
        scope.id,
        here.unwrap_or_default(),
        scope.previous.as_deref().unwrap_or_default(),
        scope.previous_path.as_deref().unwrap_or_default()
    );
    let partial = server_dir.join(format!("{KEYRING_SCOPE_FILE}.new"));
    let _stale = std::fs::remove_file(&partial);
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&partial)
            .map_err(io)?;
        file.write_all(text.as_bytes()).map_err(io)?;
        file.sync_all().map_err(io)?;
    }
    let placed = if replace {
        std::fs::rename(&partial, &path)
    } else {
        match std::fs::hard_link(&partial, &path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            // No hard links here (exFAT, some FUSE mounts): write the file in place,
            // still never over one that exists.
            Err(_) => std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .and_then(|mut file| {
                    file.write_all(text.as_bytes())?;
                    file.sync_all()
                })
                .or_else(|err| {
                    if err.kind() == std::io::ErrorKind::AlreadyExists {
                        Ok(())
                    } else {
                        Err(err)
                    }
                }),
        }
    };
    let _gone = std::fs::remove_file(&partial);
    placed.map_err(io)
}

/// Failure to get a database key. Never contains the key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum KeyError {
    /// The keyring did not answer in time.
    #[error("the keyring did not answer within {} s", .0.as_secs())]
    Timeout(Duration),
    /// The keyring failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The database exists but its key is not in the keyring. Lunfa does not make a new
    /// key over existing data.
    #[error("the database exists but the keyring has no key for it ({0})")]
    Missing(SecretName),
    /// The keyring holds something under this name that is not a 32-byte key.
    #[error("the keyring's entry {0} is not a database key")]
    NotAKey(SecretName),
    /// The keyring accepted a new key but did not give it back.
    #[error("the keyring did not keep the new key {0}")]
    NotKept(SecretName),
    /// The OS gave no random bytes for a new key.
    #[error("the system gave no random bytes for a new key")]
    NoRandomness,
}

/// Runs a keyring call with a time limit.
async fn timed<T>(
    limit: Duration,
    call: impl Future<Output = Result<T, StoreError>>,
) -> Result<T, KeyError> {
    match tokio::time::timeout(limit, call).await {
        Ok(result) => Ok(result?),
        Err(_) => Err(KeyError::Timeout(limit)),
    }
}

/// The app database key called `name`, made and stored if it does not exist yet.
///
/// `db_exists` says whether the database file is already on disk: if it is, a missing
/// key is an error, never a new key.
///
/// # Errors
///
/// [`KeyError`]: the keyring timed out or failed, the key is missing for an existing
/// database, the entry is not a key, or the keyring did not keep a new key.
pub async fn app_db_key(
    store: &impl SecretStore,
    name: &SecretName,
    db_exists: bool,
) -> Result<DbKey, KeyError> {
    let access = if store.prompts_on_access() {
        PROMPT
    } else {
        QUICK
    };
    timed(PROMPT, store.unlock()).await?;
    if let Some(bytes) = timed(access, store.get(name)).await? {
        return DbKey::from_slice(&bytes).ok_or_else(|| KeyError::NotAKey(name.clone()));
    }
    if db_exists {
        return Err(KeyError::Missing(name.clone()));
    }
    let key = DbKey::random().map_err(|_| KeyError::NoRandomness)?;
    timed(access, store.set(name, key.as_bytes())).await?;
    // Some stores accept a write and drop it (a locked or read-only collection). Read it
    // back, so a database is never created with a key that is not kept.
    match timed(access, store.get(name)).await? {
        Some(kept) if kept.as_slice() == key.as_bytes() => Ok(key),
        _ => Err(KeyError::NotKept(name.clone())),
    }
}

/// The app database key called `name`, or `None` if the keyring has none. Makes
/// nothing.
///
/// # Errors
///
/// [`KeyError`]: the keyring timed out or failed, or the entry is not a key.
pub async fn read_app_db_key(
    store: &impl SecretStore,
    name: &SecretName,
) -> Result<Option<DbKey>, KeyError> {
    timed(PROMPT, store.unlock()).await?;
    match timed(access_limit(store), store.get(name)).await? {
        Some(bytes) => DbKey::from_slice(&bytes)
            .map(Some)
            .ok_or_else(|| KeyError::NotAKey(name.clone())),
        None => Ok(None),
    }
}

/// Opens and unlocks the keyring, within [`PROMPT`].
///
/// # Errors
///
/// [`KeyError::Timeout`] or [`KeyError::Store`].
pub async fn unlock(store: &impl SecretStore) -> Result<(), KeyError> {
    timed(PROMPT, store.unlock()).await
}

/// Whether the keyring is locked, waiting for the user, within [`QUICK`]: `None` when the
/// store can't tell, fails or doesn't answer. Never prompts.
pub async fn keyring_locked(store: &impl SecretStore) -> Option<bool> {
    timed(QUICK, store.is_locked()).await.ok().flatten()
}

/// Whether the keyring holds a usable database key called `name`. Makes nothing. For
/// `--diagnose`; reading may show the keyring's confirmation prompt.
///
/// # Errors
///
/// [`KeyError::Timeout`] or [`KeyError::Store`] if the keyring fails, and
/// [`KeyError::NotAKey`] if the entry is not a 32-byte key.
pub async fn has_app_db_key(store: &impl SecretStore, name: &SecretName) -> Result<bool, KeyError> {
    let access = if store.prompts_on_access() {
        PROMPT
    } else {
        QUICK
    };
    unlock(store).await?;
    match timed(access, store.get(name)).await? {
        Some(bytes) if DbKey::from_slice(&bytes).is_some() => Ok(true),
        Some(_) => Err(KeyError::NotAKey(name.clone())),
        None => Ok(false),
    }
}

/// The time limit for reading or writing a secret in `store`.
fn access_limit(store: &impl SecretStore) -> Duration {
    if store.prompts_on_access() {
        PROMPT
    } else {
        QUICK
    }
}

/// Stores `key` as `name` and reads it back, for turning the app lock off.
///
/// # Errors
///
/// [`KeyError::Timeout`] or [`KeyError::Store`] if the keyring fails, and
/// [`KeyError::NotKept`] if it doesn't give the key back.
pub async fn put_app_db_key(
    store: &impl SecretStore,
    name: &SecretName,
    key: &DbKey,
) -> Result<(), KeyError> {
    let access = access_limit(store);
    unlock(store).await?;
    timed(access, store.set(name, key.as_bytes())).await?;
    match timed(access, store.get(name)).await? {
        Some(kept) if kept.as_slice() == key.as_bytes() => Ok(()),
        _ => Err(KeyError::NotKept(name.clone())),
    }
}

/// Removes the key called `name` and checks it is gone, for turning the app lock on.
///
/// # Errors
///
/// [`KeyError::Timeout`] or [`KeyError::Store`] if the keyring fails or still holds it.
pub async fn remove_app_db_key(
    store: &impl SecretStore,
    name: &SecretName,
) -> Result<(), KeyError> {
    let access = access_limit(store);
    unlock(store).await?;
    timed(access, store.delete(name)).await?;
    match timed(access, store.get(name)).await? {
        None => Ok(()),
        Some(_) => Err(KeyError::Store(StoreError::Failed(format!(
            "the keyring still holds {name} after removing it"
        )))),
    }
}

/// The OS keyring for this platform.
#[derive(Debug, Default)]
pub struct OsSecretStore {
    inner: os::Store,
}

impl OsSecretStore {
    /// A store that connects to the keyring on first use.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for OsSecretStore {
    fn prompts_on_access(&self) -> bool {
        os::PROMPTS_ON_ACCESS
    }

    fn unlock(&self) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.unlock()
    }

    fn preflight(&self) -> impl Future<Output = Vec<Check>> + Send {
        os::preflight()
    }

    #[cfg(target_os = "linux")]
    fn is_locked(&self) -> impl Future<Output = Result<Option<bool>, StoreError>> + Send {
        self.inner.is_locked()
    }

    fn get(
        &self,
        name: &SecretName,
    ) -> impl Future<Output = Result<Option<Zeroizing<Vec<u8>>>, StoreError>> + Send {
        self.inner.get(name)
    }

    fn set(
        &self,
        name: &SecretName,
        secret: &[u8],
    ) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.set(name, secret)
    }

    fn delete(&self, name: &SecretName) -> impl Future<Output = Result<(), StoreError>> + Send {
        self.inner.delete(name)
    }
}

/// Linux: oo7 (Secret portal in Flatpak, Secret Service on the host).
#[cfg(target_os = "linux")]
mod os {
    use std::collections::HashMap;

    use tokio::sync::OnceCell;
    use zeroize::Zeroizing;

    use super::{Check, QUICK, SERVICE, SecretName, StoreError};

    /// Secret Service unlocks a whole collection up front, but KeePassXC can still show a
    /// confirmation dialog on every read or write ("Confirm when passwords are retrieved
    /// by clients"). A 5 s limit would time out while that dialog is up (#72 review).
    pub(super) const PROMPTS_ON_ACCESS: bool = true;

    #[derive(Debug, Default)]
    pub(super) struct Store {
        keyring: OnceCell<oo7::Keyring>,
    }

    /// Inside Flatpak the Secret portal keeps the keys, so there is no Secret Service to
    /// check. On the host: something must own `org.freedesktop.secrets` and expose a
    /// default collection. KeePassXC with no group exposed has none, and that is the case
    /// that makes Flare hang at "Preparing to receive messages".
    pub(super) async fn preflight() -> Vec<Check> {
        const NAME: &str = "secret service";
        if oo7::ashpd::is_sandboxed() {
            return vec![Check::ok(
                NAME,
                "inside Flatpak: keys go through the Secret portal",
            )];
        }
        let service = match tokio::time::timeout(QUICK, oo7::dbus::Service::new()).await {
            Ok(Ok(service)) => service,
            Ok(Err(err)) => {
                return vec![Check::fail(
                    NAME,
                    format!(
                        "nothing provides org.freedesktop.secrets on the session bus ({err}). \
                         Start a keyring: GNOME Keyring, KWallet, or KeePassXC with Secret \
                         Service integration turned on"
                    ),
                )];
            }
            Err(_) => {
                return vec![Check::fail(
                    NAME,
                    format!(
                        "org.freedesktop.secrets did not answer within {} s",
                        QUICK.as_secs()
                    ),
                )];
            }
        };
        let mut checks = vec![Check::ok(NAME, "org.freedesktop.secrets answers")];
        let alias = tokio::time::timeout(
            QUICK,
            service.with_alias(oo7::dbus::Service::DEFAULT_COLLECTION),
        )
        .await;
        checks.push(match alias {
            Ok(Ok(Some(_))) => Check::ok("default collection", "exposed"),
            Ok(Ok(None)) => Check::fail(
                "default collection",
                "the keyring has no default collection, so Lunfa would wait on it. In GNOME \
                 Keyring (Passwords and Keys, Seahorse): make a keyring and set it as the \
                 default. In KeePassXC: Tools > Settings > Secret Service Integration, turn \
                 it on; then Database > Database Settings > Secret Service Integration, \
                 expose a group",
            ),
            Ok(Err(err)) => {
                Check::fail("default collection", format!("could not ask for it: {err}"))
            }
            Err(_) => Check::fail(
                "default collection",
                format!("no answer within {} s", QUICK.as_secs()),
            ),
        });
        checks
    }

    fn failed(err: oo7::Error) -> StoreError {
        StoreError::Failed(err.to_string())
    }

    fn attributes(name: &SecretName) -> HashMap<&'static str, String> {
        HashMap::from([
            ("application", SERVICE.to_owned()),
            ("lunfa-secret", name.as_str().to_owned()),
        ])
    }

    impl Store {
        async fn keyring(&self) -> Result<&oo7::Keyring, StoreError> {
            self.keyring
                .get_or_try_init(oo7::Keyring::new)
                .await
                .map_err(|err| StoreError::Unavailable(err.to_string()))
        }

        pub(super) async fn unlock(&self) -> Result<(), StoreError> {
            self.keyring().await?.unlock().await.map_err(failed)
        }

        /// Inside Flatpak the Secret portal has no lock the user unlocks.
        pub(super) async fn is_locked(&self) -> Result<Option<bool>, StoreError> {
            if oo7::ashpd::is_sandboxed() {
                return Ok(None);
            }
            self.keyring()
                .await?
                .is_locked()
                .await
                .map(Some)
                .map_err(failed)
        }

        pub(super) async fn get(
            &self,
            name: &SecretName,
        ) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
            let items = self
                .keyring()
                .await?
                .search_items(&attributes(name))
                .await
                .map_err(failed)?;
            let Some(item) = items.first() else {
                return Ok(None);
            };
            let secret = item.secret().await.map_err(failed)?;
            Ok(Some(Zeroizing::new(secret.as_bytes().to_vec())))
        }

        pub(super) async fn set(&self, name: &SecretName, secret: &[u8]) -> Result<(), StoreError> {
            self.keyring()
                .await?
                .create_item(
                    &format!("Lunfa: {name}"),
                    &attributes(name),
                    oo7::Secret::blob(secret),
                    true,
                )
                .await
                .map_err(failed)
        }

        pub(super) async fn delete(&self, name: &SecretName) -> Result<(), StoreError> {
            self.keyring()
                .await?
                .delete(&attributes(name))
                .await
                .map_err(failed)
        }
    }
}

/// macOS and Windows: keyring-core with the platform's native store. Its calls block, so
/// they run on tokio's blocking pool.
#[cfg(any(target_os = "macos", windows))]
mod os {
    use std::sync::Arc;

    use keyring_core::{CredentialStore, Entry, Error};
    use zeroize::Zeroizing;

    use super::{SERVICE, SecretName, StoreError};

    /// The Keychain and Credential Manager may ask the user on any access.
    pub(super) const PROMPTS_ON_ACCESS: bool = true;

    /// Nothing to check before using the Keychain or Credential Manager.
    pub(super) async fn preflight() -> Vec<super::Check> {
        Vec::new()
    }

    #[derive(Debug, Default)]
    pub(super) struct Store;

    fn native() -> Result<Arc<CredentialStore>, StoreError> {
        #[cfg(target_os = "macos")]
        let store = apple_native_keyring_store::keychain::Store::new();
        #[cfg(windows)]
        let store = windows_native_keyring_store::Store::new();
        store
            .map(|store| store as Arc<CredentialStore>)
            .map_err(|err| StoreError::Unavailable(describe(&err)))
    }

    /// Error text without the data some variants carry (which can be secret bytes).
    fn describe(err: &Error) -> String {
        match err {
            Error::PlatformFailure(source) | Error::NoStorageAccess(source) => source.to_string(),
            Error::NoEntry => "no such entry".to_owned(),
            Error::BadEncoding(_) | Error::BadDataFormat(..) => "unreadable entry".to_owned(),
            _ => "unexpected keyring error".to_owned(),
        }
    }

    fn entry(name: &SecretName) -> Result<Entry, StoreError> {
        Entry::new_in_store(&native()?, SERVICE, name.as_str())
            .map_err(|err| StoreError::Failed(describe(&err)))
    }

    async fn blocking<T: Send + 'static>(
        call: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        tokio::task::spawn_blocking(call)
            .await
            .map_err(|_| StoreError::Failed("the keyring call stopped".to_owned()))?
    }

    impl Store {
        /// These stores unlock on access, so there is nothing to do up front except check
        /// that the store exists.
        pub(super) async fn unlock(&self) -> Result<(), StoreError> {
            blocking(|| native().map(|_| ())).await
        }

        pub(super) async fn get(
            &self,
            name: &SecretName,
        ) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
            let name = name.clone();
            blocking(move || match entry(&name)?.get_secret() {
                Ok(secret) => Ok(Some(Zeroizing::new(secret))),
                Err(Error::NoEntry) => Ok(None),
                Err(Error::NoStorageAccess(source)) => {
                    Err(StoreError::Unavailable(source.to_string()))
                }
                Err(err) => Err(StoreError::Failed(describe(&err))),
            })
            .await
        }

        pub(super) async fn set(&self, name: &SecretName, secret: &[u8]) -> Result<(), StoreError> {
            let name = name.clone();
            let secret = Zeroizing::new(secret.to_vec());
            blocking(move || {
                entry(&name)?
                    .set_secret(&secret)
                    .map_err(|err| StoreError::Failed(describe(&err)))
            })
            .await
        }

        pub(super) async fn delete(&self, name: &SecretName) -> Result<(), StoreError> {
            let name = name.clone();
            blocking(move || match entry(&name)?.delete_credential() {
                Ok(()) | Err(Error::NoEntry) => Ok(()),
                Err(err) => Err(StoreError::Failed(describe(&err))),
            })
            .await
        }
    }
}

/// Other platforms have no supported keyring yet.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod os {
    use zeroize::Zeroizing;

    use super::{SecretName, StoreError};

    pub(super) const PROMPTS_ON_ACCESS: bool = false;

    /// No keyring to check.
    pub(super) async fn preflight() -> Vec<super::Check> {
        Vec::new()
    }

    #[derive(Debug, Default)]
    pub(super) struct Store;

    fn none() -> StoreError {
        StoreError::Unavailable("no supported keyring on this platform".to_owned())
    }

    impl Store {
        pub(super) async fn unlock(&self) -> Result<(), StoreError> {
            Err(none())
        }

        pub(super) async fn get(
            &self,
            _name: &SecretName,
        ) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
            Err(none())
        }

        pub(super) async fn set(
            &self,
            _name: &SecretName,
            _secret: &[u8],
        ) -> Result<(), StoreError> {
            Err(none())
        }

        pub(super) async fn delete(&self, _name: &SecretName) -> Result<(), StoreError> {
            Err(none())
        }
    }
}

/// A keyring in memory, for tests and the demo backend. Forgets everything on drop.
#[derive(Debug, Default)]
pub struct MemorySecretStore {
    secrets: std::sync::Mutex<std::collections::HashMap<SecretName, Zeroizing<Vec<u8>>>>,
}

impl MemorySecretStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn secrets(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<SecretName, Zeroizing<Vec<u8>>>> {
        self.secrets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl SecretStore for MemorySecretStore {
    fn prompts_on_access(&self) -> bool {
        false
    }

    async fn unlock(&self) -> Result<(), StoreError> {
        Ok(())
    }

    async fn get(&self, name: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
        Ok(self.secrets().get(name).cloned())
    }

    async fn set(&self, name: &SecretName, secret: &[u8]) -> Result<(), StoreError> {
        self.secrets()
            .insert(name.clone(), Zeroizing::new(secret.to_vec()));
        Ok(())
    }

    async fn delete(&self, name: &SecretName) -> Result<(), StoreError> {
        self.secrets().remove(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> KeyringScope {
        KeyringScope::for_tests("0123456789abcdef0123456789abcdef")
    }

    fn name() -> SecretName {
        SecretName::app_db(
            Server::Staging,
            &scope(),
            &AccountId::try_from("acc-1").unwrap(),
        )
    }

    #[test]
    fn names_say_server_data_folder_account_and_purpose() {
        assert_eq!(
            name().as_str(),
            "staging/0123456789abcdef0123456789abcdef/acc-1/app-db"
        );
        let legacy =
            SecretName::legacy_app_db(Server::Staging, &AccountId::try_from("acc-1").unwrap());
        assert_eq!(legacy.as_str(), "staging/acc-1/app-db");
    }

    #[test]
    fn each_data_folder_gets_its_own_scope_once() {
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        let first = KeyringScope::open(one.path()).unwrap();
        assert_eq!(KeyringScope::open(one.path()).unwrap(), first);
        assert_eq!(KeyringScope::read(one.path()).unwrap(), Some(first.clone()));
        assert_ne!(KeyringScope::open(two.path()).unwrap(), first);
        assert!(
            !one.path()
                .join(format!("{KEYRING_SCOPE_FILE}.new"))
                .exists()
        );
        // Never made by a read.
        let three = tempfile::tempdir().unwrap();
        assert_eq!(KeyringScope::read(three.path()).unwrap(), None);
        assert!(!three.path().join(KEYRING_SCOPE_FILE).exists());
        // A damaged file is an error, never replaced by a new scope.
        std::fs::write(three.path().join(KEYRING_SCOPE_FILE), "nope\n").unwrap();
        assert!(KeyringScope::open(three.path()).is_err());
    }

    #[tokio::test]
    async fn a_new_account_gets_a_new_key_that_is_kept() {
        let store = MemorySecretStore::new();
        let first = app_db_key(&store, &name(), false).await.unwrap();
        let again = app_db_key(&store, &name(), true).await.unwrap();
        assert_eq!(first.as_bytes(), again.as_bytes());
        assert_ne!(first.as_bytes(), [0u8; 32]);
    }

    #[tokio::test]
    async fn accounts_get_different_keys() {
        let store = MemorySecretStore::new();
        let other = SecretName::app_db(
            Server::Staging,
            &scope(),
            &AccountId::try_from("acc-2").unwrap(),
        );
        let a = app_db_key(&store, &name(), false).await.unwrap();
        let b = app_db_key(&store, &other, false).await.unwrap();
        assert_ne!(a.as_bytes(), b.as_bytes());
    }

    #[tokio::test]
    async fn an_existing_database_without_a_key_is_refused_and_nothing_is_stored() {
        let store = MemorySecretStore::new();
        let err = app_db_key(&store, &name(), true).await.unwrap_err();
        assert_eq!(err, KeyError::Missing(name()));
        assert!(store.get(&name()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn an_entry_that_is_not_a_key_is_refused_and_kept() {
        let store = MemorySecretStore::new();
        store.set(&name(), b"too short").await.unwrap();
        let err = app_db_key(&store, &name(), false).await.unwrap_err();
        assert_eq!(err, KeyError::NotAKey(name()));
        assert_eq!(
            store.get(&name()).await.unwrap().unwrap().as_slice(),
            b"too short"
        );
    }

    /// Answers nothing, ever: the KeePassXC case that hangs Flare.
    #[derive(Debug)]
    struct Silent;

    impl SecretStore for Silent {
        fn prompts_on_access(&self) -> bool {
            false
        }
        async fn unlock(&self) -> Result<(), StoreError> {
            std::future::pending().await
        }
        async fn get(&self, _: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
            std::future::pending().await
        }
        async fn set(&self, _: &SecretName, _: &[u8]) -> Result<(), StoreError> {
            std::future::pending().await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_keyring_that_never_answers_times_out_instead_of_hanging() {
        let err = app_db_key(&Silent, &name(), false).await.unwrap_err();
        assert_eq!(err, KeyError::Timeout(PROMPT));
    }

    /// Unlocks, then never answers a read.
    #[derive(Debug)]
    struct SilentAfterUnlock(bool);

    impl SecretStore for SilentAfterUnlock {
        fn prompts_on_access(&self) -> bool {
            self.0
        }
        async fn unlock(&self) -> Result<(), StoreError> {
            Ok(())
        }
        async fn get(&self, _: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
            std::future::pending().await
        }
        async fn set(&self, _: &SecretName, _: &[u8]) -> Result<(), StoreError> {
            std::future::pending().await
        }
    }

    #[test]
    fn the_os_keyring_gets_the_prompt_limit_on_every_supported_platform() {
        // Linux included: KeePassXC can ask to confirm each access (#72 review, point 1).
        let supported = cfg!(any(target_os = "linux", target_os = "macos", windows));
        assert_eq!(OsSecretStore::new().prompts_on_access(), supported);
    }

    #[tokio::test(start_paused = true)]
    async fn reads_get_the_short_limit_unless_the_store_prompts_on_access() {
        let quick = app_db_key(&SilentAfterUnlock(false), &name(), false).await;
        assert_eq!(quick.unwrap_err(), KeyError::Timeout(QUICK));
        let prompt = app_db_key(&SilentAfterUnlock(true), &name(), false).await;
        assert_eq!(prompt.unwrap_err(), KeyError::Timeout(PROMPT));
    }

    #[tokio::test(start_paused = true)]
    async fn the_diagnose_key_check_also_waits_for_a_prompting_keyring() {
        // `--diagnose` reads the key like startup does, so KeePassXC's confirm dialog
        // gets the prompt limit there too, not the short one.
        let quick = has_app_db_key(&SilentAfterUnlock(false), &name()).await;
        assert_eq!(quick.unwrap_err(), KeyError::Timeout(QUICK));
        let prompt = has_app_db_key(&SilentAfterUnlock(true), &name()).await;
        assert_eq!(prompt.unwrap_err(), KeyError::Timeout(PROMPT));
    }

    /// Accepts writes and drops them, like a read-only collection.
    #[derive(Debug)]
    struct Forgetful;

    impl SecretStore for Forgetful {
        fn prompts_on_access(&self) -> bool {
            false
        }
        async fn unlock(&self) -> Result<(), StoreError> {
            Ok(())
        }
        async fn get(&self, _: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
            Ok(None)
        }
        async fn set(&self, _: &SecretName, _: &[u8]) -> Result<(), StoreError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_new_key_the_keyring_drops_is_an_error_not_a_key() {
        let err = app_db_key(&Forgetful, &name(), false).await.unwrap_err();
        assert_eq!(err, KeyError::NotKept(name()));
    }

    #[tokio::test]
    async fn keyring_failures_come_through_and_errors_hold_no_key() {
        #[derive(Debug)]
        struct Broken;
        impl SecretStore for Broken {
            fn prompts_on_access(&self) -> bool {
                false
            }
            async fn unlock(&self) -> Result<(), StoreError> {
                Err(StoreError::Unavailable("no Secret Service".to_owned()))
            }
            async fn get(&self, _: &SecretName) -> Result<Option<Zeroizing<Vec<u8>>>, StoreError> {
                Ok(None)
            }
            async fn set(&self, _: &SecretName, _: &[u8]) -> Result<(), StoreError> {
                Ok(())
            }
        }
        let err = app_db_key(&Broken, &name(), false).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "no keyring is available: no Secret Service"
        );
    }
}
