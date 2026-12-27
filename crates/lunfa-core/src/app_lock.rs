//! The app lock (`SPEC.md`, "Storage and secrets"; #44): the passphrase fallback's key
//! files, turned on by choice.
//!
//! Turning it on moves every account's database key out of the keyring into
//! [`WRAPPED_KEY_FILE`], protected by the passphrase ([`crate::passphrase`]), and deletes
//! the keyring entry, so a stolen disk or a logged-in session without the passphrase opens
//! nothing. At every start [`crate::startup::open_app_db`] then asks for the passphrase.
//! A forgotten passphrase means linking again: there is no other copy of the key.
//!
//! While Lunfa runs, locking covers the window only; the databases stay open.
//!
//! Each change is all or none across accounts, as far as files allow:
//! - **On:** every key is wrapped into `key.wrapped.next` and read back; only then are
//!   they renamed into place and the directories synced, and only then are the keyring
//!   entries removed (each one tried, and each checked gone).
//! - **Change:** every key file is opened with the old passphrase, rewrapped aside and
//!   read back, then renamed.
//! - **Off:** every key file is opened, every key stored in the keyring and read back,
//!   and only then are the key files removed.
//!
//! A crash or failure between renames can leave a mix. Startup handles each account by
//! what is on disk and names the account a passphrase doesn't open, and the same command
//! again finishes the job: turning it on again (with the same passphrase) wraps the
//! accounts still in the keyring and removes leftover keyring entries; changing again
//! skips the accounts already on the new passphrase; turning it off again picks up the
//! key files left.

use std::path::{Path, PathBuf};

use crate::ids::AccountId;
use crate::passphrase::{
    Passphrase, PassphraseError, WRAPPED_KEY_FILE, read_wrapped_key, write_key_file,
};
use crate::secrets::{
    KeyError, SecretName, SecretStore, app_db_key, put_app_db_key, remove_app_db_key,
};
use crate::server::Server;
use crate::storage::account_dir;

/// The rewrapped key file, before it replaces [`WRAPPED_KEY_FILE`].
const NEXT: &str = "key.wrapped.next";

/// Why an app lock change did not happen. Never holds a key or a passphrase.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LockError {
    /// Turning it on while it is on, or changing or turning off while it is off.
    #[error("{0}")]
    NotAllowed(&'static str),
    /// The key files: a wrong passphrase, a bad new one, or the disk.
    #[error(transparent)]
    Passphrase(#[from] PassphraseError),
    /// The keyring.
    #[error(transparent)]
    Keyring(#[from] KeyError),
    /// The lock is on, but some keyring entries could not be removed.
    #[error(
        "the app lock is on, but the keyring still holds a copy of the key for {}; turning \
         the lock on again with the same passphrase tries again",
        left_text(.0)
    )]
    LeftInKeyring(Vec<(AccountId, KeyError)>),
    /// The change was made for some accounts only.
    #[error("the app lock changed for some accounts only: {0}")]
    Partly(String),
    /// The lock is on, but old shared keyring entries ([`SecretName::legacy_app_db`])
    /// still hold these accounts' keys, and removing them wasn't asked for.
    #[error(
        "the app lock is on, but the keyring still holds an old copy of the key for {} \
         under the name every Lunfa data folder shared before 27/12/2026, so the lock is \
         not complete. Turn it on again with remove_old_key_copies to remove it; any \
         other copy of this data folder made before then stops opening",
        .0.iter().map(AccountId::as_str).collect::<Vec<_>>().join(", ")
    )]
    OldKeyCopies(Vec<AccountId>),
    /// The lock is on, but this folder is a copy of one that still exists, and that
    /// folder's keyring entry holds the same key: it can't be removed from here.
    #[error(
        "the app lock is on, but this data folder is a copy of another one that is still \
         there, and the keyring entry of that folder holds the same key for {}: turn the \
         app lock on in that folder too, or delete it, to complete the lock",
        .0.iter().map(AccountId::as_str).collect::<Vec<_>>().join(", ")
    )]
    OriginalHoldsKey(Vec<AccountId>),
    /// The data folder's keyring scope could not be read or made.
    #[error(transparent)]
    Storage(#[from] crate::storage::StorageError),
}

fn left_text(left: &[(AccountId, KeyError)]) -> String {
    left.iter()
        .map(|(id, err)| format!("{id} ({err})"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// An older keyring entry that holds an account's key ([`Accounts::old_key_copies`]).
struct OldCopy {
    account: AccountId,
    name: SecretName,
    /// Nobody else can be using it.
    removable: bool,
}

fn ids_of(copies: &[OldCopy]) -> Vec<AccountId> {
    let mut ids: Vec<AccountId> = Vec::new();
    for copy in copies {
        if !ids.contains(&copy.account) {
            ids.push(copy.account.clone());
        }
    }
    ids
}

/// Where the accounts live and which keyring holds their keys.
pub(crate) struct Accounts<'a, S> {
    pub(crate) store: &'a S,
    pub(crate) server: Server,
    pub(crate) server_dir: &'a Path,
    pub(crate) ids: Vec<AccountId>,
}

impl<S: SecretStore> Accounts<'_, S> {
    /// The keyring entry of `account` in this data folder. Every keyring write and
    /// removal here goes through it, so the lock never touches another folder's keys,
    /// nor an old-style entry ([`SecretName::legacy_app_db`]) another folder may use.
    fn key_name(&self, account: &AccountId) -> Result<SecretName, LockError> {
        let scope = crate::secrets::KeyringScope::open(self.server_dir)?;
        Ok(SecretName::app_db(self.server, &scope, account))
    }

    fn file(&self, account: &AccountId, name: &str) -> PathBuf {
        account_dir(self.server_dir, account).join(name)
    }

    /// Whether the lock is on: any account's key is in a key file.
    pub(crate) fn enabled(&self) -> bool {
        self.ids
            .iter()
            .any(|id| self.file(id, WRAPPED_KEY_FILE).exists())
    }

    /// Checks `passphrase` against the first key file (unlocking the window).
    pub(crate) async fn check(&self, passphrase: &Passphrase) -> Result<(), LockError> {
        for id in &self.ids {
            if self.file(id, WRAPPED_KEY_FILE).exists() {
                read_wrapped_key(&account_dir(self.server_dir, id), passphrase.clone()).await?;
                return Ok(());
            }
        }
        Err(LockError::NotAllowed("the app lock is off"))
    }

    /// Turns the lock on with `passphrase`, or finishes turning it on: accounts that
    /// already have a key file must open with `passphrase`, the others are wrapped, and
    /// every keyring entry is removed. On with nothing left to do, it changes nothing.
    pub(crate) async fn enable(
        &self,
        passphrase: &Passphrase,
        remove_old_key_copies: bool,
    ) -> Result<(), LockError> {
        crate::passphrase::check_new(passphrase)?;
        let (wrapped, keyring): (Vec<&AccountId>, Vec<&AccountId>) = self
            .ids
            .iter()
            .partition(|id| self.file(id, WRAPPED_KEY_FILE).exists());
        if let Some(id) = wrapped.first() {
            read_wrapped_key(&account_dir(self.server_dir, id), passphrase.clone()).await?;
        }
        let mut written = Vec::new();
        let made = async {
            for id in &keyring {
                let key = app_db_key(self.store, &self.key_name(id)?, true).await?;
                let next = self.file(id, NEXT);
                written.push(next.clone());
                self.wrap_aside(&next, &key, passphrase).await?;
            }
            Ok::<(), LockError>(())
        };
        if let Err(err) = made.await {
            remove_all(&written);
            return Err(err);
        }
        self.put_in_place(&keyring)?;
        // Every account now opens from its key file: remove every keyring copy, the
        // ones a half-done earlier try left too.
        let mut left = Vec::new();
        for id in &self.ids {
            let removed = match self.key_name(id) {
                Ok(name) => remove_app_db_key(self.store, &name).await,
                Err(err) => Err(KeyError::Store(crate::secrets::StoreError::Failed(
                    err.to_string(),
                ))),
            };
            if let Err(err) = removed {
                left.push((id.clone(), err));
            }
        }
        if !left.is_empty() {
            return Err(LockError::LeftInKeyring(left));
        }
        // Older entries holding these keys: removed only when asked, because a folder
        // made beside this one before 27/12/2026 may share the same key. The entry this
        // folder had before it was moved goes too, but only once the old folder is gone:
        // while it is there, that entry is its key.
        let old = self.old_key_copies(passphrase).await?;
        if old.is_empty() {
            return Ok(());
        }
        if !remove_old_key_copies {
            return Err(LockError::OldKeyCopies(ids_of(&old)));
        }
        let mut kept = Vec::new();
        for copy in old {
            if !copy.removable {
                kept.push(copy);
                continue;
            }
            if let Err(err) = remove_app_db_key(self.store, &copy.name).await {
                left.push((copy.account.clone(), err));
            }
        }
        if !left.is_empty() {
            Err(LockError::LeftInKeyring(left))
        } else if kept.is_empty() {
            Ok(())
        } else {
            Err(LockError::OriginalHoldsKey(ids_of(&kept)))
        }
    }

    /// Whether an older keyring entry still holds one of the accounts' keys, so the lock
    /// is not complete ([`Self::old_key_copies`]). `false` while the lock is off.
    pub(crate) async fn has_old_key_copies(&self, passphrase: &Passphrase) -> bool {
        if !self.enabled() {
            return false;
        }
        match self.old_key_copies(passphrase).await {
            Ok(old) => !old.is_empty(),
            Err(err) => {
                tracing::warn!(error = %err, "could not look for old key copies");
                false
            }
        }
    }

    /// The older keyring entries that hold an account's key, read from its key file
    /// with `passphrase`: the old shared name, and the name this folder had before it
    /// was copied or moved. An entry with another key (another folder's) is not
    /// counted, and never removed.
    async fn old_key_copies(&self, passphrase: &Passphrase) -> Result<Vec<OldCopy>, LockError> {
        let scope = crate::secrets::KeyringScope::open(self.server_dir)?;
        let previous = scope.previous();
        let previous_gone = scope.previous_is_gone();
        let mut old = Vec::new();
        for id in &self.ids {
            let mut names = vec![(SecretName::legacy_app_db(self.server, id), true)];
            if let Some(previous) = &previous {
                names.push((SecretName::app_db(self.server, previous, id), previous_gone));
            }
            let mut key = None;
            for (name, removable) in names {
                let Some(copy) = crate::secrets::read_app_db_key(self.store, &name)
                    .await
                    .ok()
                    .flatten()
                else {
                    continue;
                };
                if key.is_none() {
                    key = Some(
                        read_wrapped_key(&account_dir(self.server_dir, id), passphrase.clone())
                            .await?,
                    );
                }
                if key
                    .as_ref()
                    .is_some_and(|key| copy.as_bytes() == key.as_bytes())
                {
                    old.push(OldCopy {
                        account: id.clone(),
                        name,
                        removable,
                    });
                }
            }
        }
        Ok(old)
    }

    /// Wraps `key` into `path` and reads it back.
    async fn wrap_aside(
        &self,
        path: &Path,
        key: &crate::db::DbKey,
        passphrase: &Passphrase,
    ) -> Result<(), LockError> {
        let copy = crate::db::DbKey::from_slice(key.as_bytes())
            .ok_or(PassphraseError::BadFile("the key has the wrong length"))?;
        write_key_file(path, copy, passphrase.clone()).await?;
        let bytes = std::fs::read(path).map_err(|source| PassphraseError::Io {
            path: path.to_owned(),
            source,
        })?;
        let passphrase = passphrase.clone();
        let back =
            tokio::task::spawn_blocking(move || crate::passphrase::unwrap(&bytes, &passphrase))
                .await
                .map_err(|_| PassphraseError::Interrupted)??;
        if back.as_bytes() != key.as_bytes() {
            return Err(LockError::Passphrase(PassphraseError::BadFile(
                "the new key file did not give the key back",
            )));
        }
        Ok(())
    }

    /// Rewraps every key file from `old` to `new`. A key file that opens only with `new`
    /// was changed by an earlier try that stopped partway, and is left as it is.
    pub(crate) async fn change(&self, old: &Passphrase, new: &Passphrase) -> Result<(), LockError> {
        if !self.enabled() {
            return Err(LockError::NotAllowed("the app lock is off"));
        }
        crate::passphrase::check_new(new)?;
        let mut keys = Vec::new();
        for id in &self.ids {
            if !self.file(id, WRAPPED_KEY_FILE).exists() {
                continue;
            }
            let dir = account_dir(self.server_dir, id);
            match read_wrapped_key(&dir, old.clone()).await {
                Ok(key) => keys.push((id.clone(), key)),
                Err(PassphraseError::WrongPassphrase) => {
                    // Already on the new one? Otherwise the old passphrase is wrong.
                    read_wrapped_key(&dir, new.clone())
                        .await
                        .map_err(|_| PassphraseError::WrongPassphrase)?;
                }
                Err(err) => return Err(err.into()),
            }
        }
        let mut written = Vec::new();
        for (id, key) in &keys {
            let next = self.file(id, NEXT);
            written.push(next.clone());
            if let Err(err) = self.wrap_aside(&next, key, new).await {
                remove_all(&written);
                return Err(err);
            }
        }
        let ids: Vec<&AccountId> = keys.iter().map(|(id, _)| id).collect();
        self.put_in_place(&ids)
    }

    /// Turns the lock off: the keys go back into the keyring.
    pub(crate) async fn disable(&self, passphrase: &Passphrase) -> Result<(), LockError> {
        if !self.enabled() {
            return Err(LockError::NotAllowed("the app lock is off"));
        }
        let keys = self.open_all(passphrase).await?;
        let mut stored = Vec::new();
        for (id, key) in &keys {
            let name = self.key_name(id)?;
            if let Err(err) = put_app_db_key(self.store, &name, key).await {
                // Nothing changed: the key files still hold every key.
                for name in &stored {
                    let _ = remove_app_db_key(self.store, name).await;
                }
                return Err(err.into());
            }
            stored.push(name);
        }
        let mut failed = Vec::new();
        for (id, _) in &keys {
            let path = self.file(id, WRAPPED_KEY_FILE);
            if let Err(err) = std::fs::remove_file(&path) {
                failed.push(format!("{id}: {err}"));
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(LockError::Partly(failed.join("; ")))
        }
    }

    /// Every account's key, from its key file. An account with none (one linked while the
    /// lock was off and never wrapped) is skipped.
    async fn open_all(
        &self,
        passphrase: &Passphrase,
    ) -> Result<Vec<(AccountId, crate::db::DbKey)>, LockError> {
        let mut keys = Vec::new();
        for id in &self.ids {
            if !self.file(id, WRAPPED_KEY_FILE).exists() {
                continue;
            }
            let key =
                read_wrapped_key(&account_dir(self.server_dir, id), passphrase.clone()).await?;
            keys.push((id.clone(), key));
        }
        Ok(keys)
    }

    /// Renames the `key.wrapped.next` this call wrote for each of `ids` over its key
    /// file. Only those: a `key.wrapped.next` an earlier try left behind may be wrapped
    /// with another passphrase, and must never replace a key file.
    fn put_in_place(&self, ids: &[&AccountId]) -> Result<(), LockError> {
        let mut failed = Vec::new();
        let mut done = 0;
        for &id in ids {
            let next = self.file(id, NEXT);
            match std::fs::rename(&next, self.file(id, WRAPPED_KEY_FILE)) {
                Ok(()) => {
                    done += 1;
                    sync_dir(&account_dir(self.server_dir, id));
                }
                Err(err) => failed.push(format!("{id}: {err}")),
            }
        }
        match (failed.is_empty(), done) {
            (true, _) => Ok(()),
            // Nothing moved: as if it never started.
            (false, 0) => {
                let nexts: Vec<_> = ids.iter().map(|id| self.file(id, NEXT)).collect();
                remove_all(&nexts);
                Err(LockError::Passphrase(PassphraseError::BadFile(
                    "the key files could not be put in place",
                )))
            }
            (false, _) => Err(LockError::Partly(failed.join("; "))),
        }
    }
}

/// The app lock without accounts on disk (the demo and fake backends): the passphrase
/// in memory, so the UI's lock screen can be tried without Signal.
#[derive(Debug, Default)]
pub(crate) struct MemoryLock(Option<Passphrase>);

impl MemoryLock {
    pub(crate) fn enabled(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn check(&self, passphrase: &Passphrase) -> Result<(), LockError> {
        match &self.0 {
            None => Err(LockError::NotAllowed("the app lock is off")),
            Some(kept) if kept == passphrase => Ok(()),
            Some(_) => Err(PassphraseError::WrongPassphrase.into()),
        }
    }

    pub(crate) fn enable(&mut self, passphrase: &Passphrase) -> Result<(), LockError> {
        crate::passphrase::check_new(passphrase)?;
        if self.enabled() {
            return self.check(passphrase);
        }
        self.0 = Some(passphrase.clone());
        Ok(())
    }

    pub(crate) fn change(&mut self, old: &Passphrase, new: &Passphrase) -> Result<(), LockError> {
        self.check(old)?;
        crate::passphrase::check_new(new)?;
        self.0 = Some(new.clone());
        Ok(())
    }

    pub(crate) fn disable(&mut self, passphrase: &Passphrase) -> Result<(), LockError> {
        self.check(passphrase)?;
        self.0 = None;
        Ok(())
    }
}

/// Makes a rename in `dir` durable before the keyring copy goes. Unix only: Windows
/// can't open a directory as a file, and its renames are journaled by NTFS.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Err(err) = std::fs::File::open(dir).and_then(|dir| dir.sync_all()) {
        tracing::warn!(error = %err, "could not sync the account directory");
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn remove_all(paths: &[PathBuf]) {
    for path in paths {
        if let Err(err) = std::fs::remove_file(path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = %err, "could not remove a half-made key file");
        }
    }
}

#[cfg(test)]
mod tests;
