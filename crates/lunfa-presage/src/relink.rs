//! Linking an account again after its phone unlinked it (#50).
//!
//! Only presage's store is replaced: the new link goes into a store of its own, beside the
//! old one, and takes its place once the phone said it is the same Signal account. The
//! app database, read marks and every other file of the account stay, so its history,
//! drafts and schedules are still there.

use std::path::PathBuf;

use futures::channel::oneshot;
use lunfa_core::{AccountId, AccountSummary, BackendError, Server};
use presage::Manager;

use crate::accounts::{Linking, STORE_FILE, signal_servers};
use crate::settings_sync::SETTINGS_SYNCED_FILE;
use crate::store_file::{self, StoreFile};
use crate::{PresageBackend, transfer};

/// The directory, inside the account's, that holds the new link's store until it
/// replaces the old one. One left by a relink that never finished goes at the next.
const RELINK_DIR: &str = "relink";

impl PresageBackend {
    /// Links `account` again ([`lunfa_core::Backend::relink_device`]).
    pub(crate) async fn relink(
        &self,
        account: &AccountId,
        device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        if self.server == Server::Production {
            return Err(BackendError::not_allowed(
                "linking to production is not allowed yet. Use --servers staging.",
            ));
        }
        // Whose account this is: the new link must be the same one.
        let old = self.linked(account).await?;
        let me = old.me;
        drop(old);

        let file = self.relink_file(account);
        let dir = self.relink_dir(account);
        if dir.exists() {
            Self::remove_relink_dir(&dir);
        }
        std::fs::create_dir_all(&dir).map_err(|err| {
            BackendError::new(format!("could not make room for the new link: {err}"))
        })?;
        *self.linking_now.borrow_mut() = Some(Linking {
            account: account.clone(),
            linked: false,
            relink: true,
            same_account: false,
        });
        let result =
            Box::pin(self.relink_into(account, &file, me, device_name, history, on_url)).await;
        self.linking_now.borrow_mut().take();
        if result.is_err() {
            Self::remove_relink_dir(&dir);
        }
        result
    }

    async fn relink_into(
        &self,
        account: &AccountId,
        file: &StoreFile,
        me: presage::libsignal_service::protocol::Aci,
        device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        let store = match &file.key {
            Some(key) => Self::open_new_store(&file.path, key).await?,
            None => Self::open_store(&file.path).await?,
        };
        let (url_tx, url_rx) = oneshot::channel();
        let link = Manager::link_secondary_device(
            store,
            signal_servers(self.server),
            device_name.to_owned(),
            url_tx,
        );
        let show_url = async {
            if let Ok(url) = url_rx.await {
                let url = if history {
                    transfer::offer_history(&url)
                } else {
                    url
                };
                on_url(url.to_string());
            }
        };
        let (linked, ()) = futures::join!(link, show_url);
        let manager = linked.map_err(|err| BackendError::new(format!("linking failed: {err}")))?;
        let close_new = async |manager: &crate::Registered| {
            presage::store::Store::close(manager.store())
                .await
                .map_err(|err| BackendError::new(format!("could not close the new link: {err}")))
        };
        if manager.registration_data().service_ids.aci() != me {
            tracing::warn!(%account, "the phone that linked is a different Signal account");
            close_new(&manager).await?;
            return Err(BackendError::not_allowed(
                "that phone is a different Signal account: link it as a new account instead, \
                 and remove this device from that phone's linked devices",
            ));
        }
        // The archive's key lives only in this link's manager (presage doesn't keep it),
        // so the transfer starts here; it needs the credentials, not the store.
        if history {
            self.start_transfer(account, &manager, self.history.clone());
        }
        close_new(&manager).await?;
        drop(manager);
        // From here on a cancel finishes the swap rather than leave it half done
        // (`forget_relink`): the phone has linked this device, the old one is dead, and
        // the new store is closed, so all of it is in its main file. A cancel before
        // this removes relink/ and the account stays unlinked.
        if let Some(now) = self.linking_now.borrow_mut().as_mut() {
            now.same_account = true;
        }
        self.put_in_place(account).await?;
        if let Some(now) = self.linking_now.borrow_mut().as_mut() {
            now.linked = true;
        }
        tracing::info!(%account, server = %self.server, "linked again");
        if let Err(err) = self.live(account).await {
            tracing::warn!(%account, error = %err, "could not start receiving");
        }
        let manager = self
            .live
            .borrow()
            .get(account)
            .map(|live| live.handle.manager.clone());
        let name = match manager {
            Some(manager) => crate::accounts::own_name(manager.store()).await,
            None => None,
        };
        Ok(AccountSummary {
            id: account.clone(),
            name,
            problem: None,
        })
    }

    /// Stops the old store and puts the new link's store in its place. Safe to run again
    /// after a cancel cut it short: each step checks what is already done.
    async fn put_in_place(&self, account: &AccountId) -> Result<(), BackendError> {
        let file = self.relink_file(account);
        let path = self.store_path(account);
        if !file.path.exists() {
            // Already in place.
            return Ok(());
        }
        // A store not closed cleanly may keep part of itself (the registration, even) in
        // its -wal: never moved without it.
        let mut wal = file.path.as_os_str().to_owned();
        wal.push("-wal");
        if std::fs::metadata(&wal).is_ok_and(|m| m.len() > 0) {
            return Err(BackendError::new(
                "the new link's store was not closed cleanly: link again",
            ));
        }
        self.stop_account(account).await?;
        // The new device hasn't heard the phone's settings yet (read receipts, typing).
        let synced =
            lunfa_core::storage::account_dir(&self.server_dir, account).join(SETTINGS_SYNCED_FILE);
        if let Err(err) = std::fs::remove_file(&synced)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%account, error = %err, "could not forget the old settings");
        }
        // The old store is closed: its -wal and -shm go, then the new one takes its
        // name in one rename, so a crash leaves one store or the other, never neither.
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            if let Err(err) = std::fs::remove_file(&side)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                return Err(BackendError::new(format!(
                    "could not replace the account store: {err}"
                )));
            }
        }
        std::fs::rename(&file.path, &path).map_err(|err| {
            BackendError::new(format!("could not replace the account store: {err}"))
        })?;
        Self::remove_relink_dir(&self.relink_dir(account));
        if file.key.is_none() {
            self.linked_this_run.borrow_mut().insert(account.clone());
        }
        Ok(())
    }

    /// Stops receiving for `account` and closes its store, so its files can be replaced.
    async fn stop_account(&self, account: &AccountId) -> Result<(), BackendError> {
        let mirror = self.mirrors.borrow_mut().remove(account);
        if let Some((_, task)) = mirror {
            task.stop().await;
        }
        self.sides.borrow_mut().remove(account);
        let live = self.live.borrow_mut().remove(account);
        if let Some(mut live) = live {
            live.task.abort();
            let _ = (&mut live.task).await;
            live.handle.marks.close().await;
            // Never renamed over while it may still be open.
            presage::store::Store::close(live.handle.manager.store())
                .await
                .map_err(|err| {
                    BackendError::new(format!("could not close the old account store: {err}"))
                })?;
        }
        Ok(())
    }

    /// After a relink was stopped ([`lunfa_core::Backend::link_abandoned`]). Before the
    /// phone proved to be the same account, only the new store goes and the account stays
    /// unlinked, as it was. After, the swap is finished and the account is returned: the
    /// phone has linked this device, and receiving starts at the next command.
    pub(crate) async fn forget_relink(
        &self,
        account: &AccountId,
        same_account: bool,
    ) -> Option<AccountSummary> {
        if same_account {
            match self.put_in_place(account).await {
                Ok(()) => {
                    tracing::info!(%account, "a stopped relink had linked: finished");
                    return Some(AccountSummary {
                        id: account.clone(),
                        name: None,
                        problem: None,
                    });
                }
                Err(err) => {
                    // The old store stays; the new one too, for the next relink to clear.
                    tracing::warn!(%account, error = %err, "could not finish a stopped relink");
                    return None;
                }
            }
        }
        Self::remove_relink_dir(&self.relink_dir(account));
        tracing::info!(%account, "removed what a stopped relink began");
        None
    }

    fn relink_dir(&self, account: &AccountId) -> PathBuf {
        lunfa_core::storage::account_dir(&self.server_dir, account).join(RELINK_DIR)
    }

    fn relink_file(&self, account: &AccountId) -> StoreFile {
        StoreFile {
            path: self.relink_dir(account).join(STORE_FILE),
            key: self.store_keys.borrow().get(account).cloned(),
        }
    }

    fn remove_relink_dir(dir: &std::path::Path) {
        store_file::remove_db(&dir.join(STORE_FILE));
        if let Err(err) = std::fs::remove_dir(dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = %err, "could not remove a stopped relink's directory");
        }
    }
}
