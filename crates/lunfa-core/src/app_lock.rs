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
//! - **On:** every key is wrapped into `key.wrapped.next` and read back first; only then
//!   are they renamed into place, and only then are the keyring entries removed.
//! - **Change:** every key file is opened with the old passphrase, rewrapped aside, then
//!   renamed.
//! - **Off:** every key file is opened, every key stored in the keyring and read back,
//!   and only then are the key files removed.
//!
//! A crash between renames can leave some accounts on and some off; startup handles each
//! account by what is on disk, and turning the lock on or off again finishes the job.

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
    /// The change was made, but a keyring entry could not be removed.
    #[error(
        "the app lock is on, but the keyring still holds a copy of the key for {0} ({1}); \
         remove the entry by hand, or turn the lock off and on again"
    )]
    LeftInKeyring(AccountId, KeyError),
    /// The change was made for some accounts only.
    #[error("the app lock changed for some accounts only: {0}")]
    Partly(String),
}

/// Where the accounts live and which keyring holds their keys.
pub(crate) struct Accounts<'a, S> {
    pub(crate) store: &'a S,
    pub(crate) server: Server,
    pub(crate) server_dir: &'a Path,
    pub(crate) ids: Vec<AccountId>,
}

impl<S: SecretStore> Accounts<'_, S> {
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

    /// Turns the lock on with `passphrase`.
    pub(crate) async fn enable(&self, passphrase: &Passphrase) -> Result<(), LockError> {
        if self.enabled() {
            return Err(LockError::NotAllowed("the app lock is already on"));
        }
        let mut written = Vec::new();
        let wrapped = async {
            for id in &self.ids {
                let key =
                    app_db_key(self.store, &SecretName::app_db(self.server, id), true).await?;
                let next = self.file(id, NEXT);
                written.push(next.clone());
                let copy = crate::db::DbKey::from_slice(key.as_bytes())
                    .ok_or(PassphraseError::BadFile("the key has the wrong length"))?;
                write_key_file(&next, copy, passphrase.clone()).await?;
                // Read back before the keyring copy goes.
                let bytes = std::fs::read(&next).map_err(|source| PassphraseError::Io {
                    path: next.clone(),
                    source,
                })?;
                let passphrase = passphrase.clone();
                let back = tokio::task::spawn_blocking(move || {
                    crate::passphrase::unwrap(&bytes, &passphrase)
                })
                .await
                .map_err(|_| PassphraseError::Interrupted)??;
                if back.as_bytes() != key.as_bytes() {
                    return Err(LockError::Passphrase(PassphraseError::BadFile(
                        "the new key file did not give the key back",
                    )));
                }
            }
            Ok(())
        };
        if let Err(err) = wrapped.await {
            remove_all(&written);
            return Err(err);
        }
        self.put_in_place()?;
        for id in &self.ids {
            if let Err(err) =
                remove_app_db_key(self.store, &SecretName::app_db(self.server, id)).await
            {
                return Err(LockError::LeftInKeyring(id.clone(), err));
            }
        }
        Ok(())
    }

    /// Rewraps every key file from `old` to `new`.
    pub(crate) async fn change(&self, old: &Passphrase, new: &Passphrase) -> Result<(), LockError> {
        if !self.enabled() {
            return Err(LockError::NotAllowed("the app lock is off"));
        }
        let keys = self.open_all(old).await?;
        let mut written = Vec::new();
        for (id, key) in keys {
            let next = self.file(&id, NEXT);
            written.push(next.clone());
            if let Err(err) = write_key_file(&next, key, new.clone()).await {
                remove_all(&written);
                return Err(err.into());
            }
        }
        self.put_in_place()
    }

    /// Turns the lock off: the keys go back into the keyring.
    pub(crate) async fn disable(&self, passphrase: &Passphrase) -> Result<(), LockError> {
        if !self.enabled() {
            return Err(LockError::NotAllowed("the app lock is off"));
        }
        let keys = self.open_all(passphrase).await?;
        let mut stored = Vec::new();
        for (id, key) in &keys {
            let name = SecretName::app_db(self.server, id);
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

    /// Renames every `key.wrapped.next` over its key file.
    fn put_in_place(&self) -> Result<(), LockError> {
        let mut failed = Vec::new();
        let mut done = 0;
        for id in &self.ids {
            let next = self.file(id, NEXT);
            if !next.exists() {
                continue;
            }
            match std::fs::rename(&next, self.file(id, WRAPPED_KEY_FILE)) {
                Ok(()) => done += 1,
                Err(err) => failed.push(format!("{id}: {err}")),
            }
        }
        match (failed.is_empty(), done) {
            (true, _) => Ok(()),
            // Nothing moved: as if it never started.
            (false, 0) => {
                let nexts: Vec<_> = self.ids.iter().map(|id| self.file(id, NEXT)).collect();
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
        if self.enabled() {
            return Err(LockError::NotAllowed("the app lock is already on"));
        }
        crate::passphrase::check_new(passphrase)?;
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
