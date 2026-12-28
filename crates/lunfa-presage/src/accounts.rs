//! Accounts on one server: their slots (`acc-1`, `acc-2`, …), presage stores and links.

use std::path::{Path, PathBuf};

use futures::channel::oneshot;
use lunfa_core::db::DbKey;
use lunfa_core::{AccountId, AccountSummary, BackendError, Server};
use presage::Manager;
use presage::libsignal_service::configuration::SignalServers;
use presage::model::identity::OnNewIdentity;
use presage::store::{ContentsStore as _, StateStore};
use presage_store_sqlite::SqliteStore;
use sqlx::sqlite::SqliteConnectOptions;

use crate::store_file::{self, State, StoreFile};
use crate::{PresageBackend, transfer};

/// Changed identity keys are trusted when receiving, but a send that meets one stops
/// before anything is encrypted (presage fork patch 5; [`crate::identity`]).
const TRUST: OnNewIdentity = OnNewIdentity::TrustReceivingOnly;

/// The first account slot. Each new link takes the next free one: `acc-2`, `acc-3`, …
pub const ACCOUNT_SLOT: &str = "acc-1";
/// What every account slot's name starts with.
const SLOT_PREFIX: &str = "acc-";
/// The most accounts one server directory holds.
pub const MAX_ACCOUNTS: u32 = 16;
/// The account store's file inside an account directory.
pub const STORE_FILE: &str = "presage.sqlite";
/// In an account directory while a link into it is under way: its store, created
/// before the phone answered, isn't an account until the link finishes. A store found
/// with it is left over from a link that never finished, and goes at the next link.
const LINKING_MARKER: &str = "linking";
/// In the production server directory once its owner turned on linking a real account
/// ([`lunfa_core::Command::SetProductionLink`]). Off until then.
pub(crate) const PRODUCTION_LINK_FILE: &str = "allow-production-link";

/// A link that failed at least this long after its code was shown ran out unscanned
/// (staging drops a code after about 90 s): a new code follows. One that fails sooner,
/// or for any other reason, is a real failure, and is answered.
const CODE_RAN_OUT_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// The link under way (#213), so a cancel can tell what to remove.
#[derive(Debug)]
pub(crate) struct Linking {
    /// The slot it fills.
    pub(crate) account: AccountId,
    /// The phone has linked it: from then on it is an account, kept even if cancelled.
    pub(crate) linked: bool,
    /// Linking an unlinked account again (#50): a cancel removes only the new store.
    pub(crate) relink: bool,
    /// A relink's phone proved to be the same account: a cancel from then on finishes
    /// putting the new store in place, so the account isn't left half swapped.
    pub(crate) same_account: bool,
}

impl PresageBackend {
    /// Whether a production account may link: a release build whose owner turned the
    /// switch on. `None` off production and in debug builds, which have no switch.
    pub(crate) fn production_link_on(&self) -> Option<bool> {
        (self.server == Server::Production && !cfg!(debug_assertions))
            .then(|| self.server_dir.join(PRODUCTION_LINK_FILE).exists())
    }

    /// [`lunfa_core::Backend::set_production_link`].
    pub(crate) fn set_production_link_on(&self, on: bool) -> Result<(), BackendError> {
        if self.production_link_on().is_none() {
            return Err(BackendError::not_allowed(
                "only release builds on Signal's production servers link real accounts; \
                 test and agent runs stay on staging",
            ));
        }
        let file = self.server_dir.join(PRODUCTION_LINK_FILE);
        let done = if on {
            std::fs::write(&file, b"")
        } else {
            match std::fs::remove_file(&file) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        };
        done.map_err(|err| BackendError::new(format!("could not save the switch: {err}")))?;
        tracing::info!(on, "production linking switched");
        Ok(())
    }

    /// Refuses a link on production unless the switch is on, and unless its store will be
    /// encrypted from the first write (the core handed its key over first).
    pub(crate) fn check_production_link(&self, file: &StoreFile) -> Result<(), BackendError> {
        if self.server != Server::Production {
            return Ok(());
        }
        if self.production_link_on() != Some(true) {
            return Err(BackendError::not_allowed(lunfa_core::PRODUCTION_LINK_OFF));
        }
        if file.key.is_none() {
            return Err(BackendError::not_allowed(
                "a real account links only into an encrypted store, and its key isn't ready",
            ));
        }
        Ok(())
    }

    /// Every linked account, in slot order ([`lunfa_core::Backend::accounts`]).
    pub(crate) async fn list_accounts(&self) -> Result<Vec<AccountSummary>, BackendError> {
        let mut accounts = Vec::new();
        for id in self.slots()? {
            let file = self.store_file(&id);
            if self.linking(&id).await {
                continue;
            }
            store_file::recover(&file.path)?;
            match store_file::state(&file.path)? {
                State::Missing => continue,
                // Linked (a store is encrypted unregistered only during a link, under
                // the marker); its name comes once the core hands over the key and the
                // account loads.
                State::Encrypted if file.key.is_none() => {
                    accounts.push(AccountSummary {
                        id,
                        name: None,
                        problem: None,
                    });
                    continue;
                }
                State::Plain | State::Encrypted => {}
            }
            let store = Self::open_store_file(&file).await?;
            if store.is_registered().await {
                let name = own_name(&store).await;
                accounts.push(AccountSummary {
                    id,
                    name,
                    problem: None,
                });
            }
            // Closed here, not left to sqlx's worker threads (see `Backend::close`).
            if let Err(err) = presage::store::Store::close(&store).await {
                tracing::warn!(error = %err, "could not close the presage store");
            }
        }
        Ok(accounts)
    }

    /// Links a new account in the first free slot ([`lunfa_core::Backend::link_device`]).
    /// With `history`, the link asks the phone for its message history (Link & Sync).
    pub(crate) async fn link(
        &self,
        device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        // presage's link_secondary_device starts by wiping the store's registration, so
        // a new link always takes a slot with no linked account.
        let account = self.free_slot().await?;
        // With the key handed over first (Backend::link_slot), the store is encrypted
        // from its first write. Without it, it stays plain until the next start.
        let file = self.store_file(&account);
        self.check_production_link(&file)?;
        let marker = self.linking_marker(&account);
        // A link that never finished: its store holds no account (`free_slot` cleared
        // the marker of one that did), unless it can't be read, and then it stays.
        if marker.exists() && self.registered(&file).await == Some(false) {
            store_file::remove_db(&file.path);
        }
        if let Some(dir) = marker.parent() {
            std::fs::create_dir_all(dir).map_err(|err| {
                BackendError::new(format!("could not create the account directory: {err}"))
            })?;
        }
        std::fs::write(&marker, b"").map_err(|err| {
            BackendError::new(format!("could not mark the account as linking: {err}"))
        })?;
        // So a cancel (the future dropped) can remove what this link began. Kept until
        // `link` returns: a cancel after the phone linked must keep the account.
        *self.linking_now.borrow_mut() = Some(Linking {
            account: account.clone(),
            linked: false,
            relink: false,
            same_account: false,
        });
        if file.key.is_none() {
            self.linked_this_run.borrow_mut().insert(account.clone());
        }
        let linked = loop {
            let attempt = Box::pin(self.link_attempt(&file, device_name, history, on_url)).await;
            match attempt {
                (Ok(manager), _) => break Ok(manager),
                // The phone never scanned it and Signal dropped the code: show a new one,
                // as Signal Desktop does, until the link finishes or is stopped.
                (Err(err), Some(shown)) if shown.elapsed() >= CODE_RAN_OUT_AFTER => {
                    tracing::info!(%account, error = %err, "the linking code ran out; showing a new one");
                }
                (Err(err), _) => break Err(err),
            }
        };
        let result = match linked {
            Ok(manager) => {
                if let Some(now) = self.linking_now.borrow_mut().as_mut() {
                    now.linked = true;
                }
                // An account now; first, so nothing below can leave it looking unfinished.
                if let Err(err) = std::fs::remove_file(&marker) {
                    tracing::warn!(%account, error = %err, "could not clear the linking marker");
                }
                tracing::info!(%account, server = %self.server, "linked");
                if history {
                    self.start_transfer(&account, &manager, self.history.clone());
                }
                let name = new_account_name(manager.clone()).await;
                // Received from now on, like the accounts linked before it.
                drop(manager);
                if let Err(err) = self.live(&account).await {
                    tracing::warn!(%account, error = %err, "could not start receiving");
                }
                Ok(AccountSummary {
                    id: account,
                    name,
                    problem: None,
                })
            }
            Err(err) => {
                // Nothing linked: what this link began goes now, as for a cancel.
                let _kept = self.forget_link().await;
                Err(err)
            }
        };
        self.linking_now.borrow_mut().take();
        result
    }

    /// One linking code: opens the store to link into, shows the code, and waits for the
    /// phone. When it failed because nobody scanned the code ([`code_ran_out`]), also
    /// says when the code was shown, so a code that ran out can be told from a link that
    /// failed. The failed attempt's store pool can't be closed first (the #139 rule):
    /// presage's link owns it and drops it on an error. Its files are reopened by the
    /// next attempt, or removed by `forget_link`.
    async fn link_attempt(
        &self,
        file: &StoreFile,
        device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> (
        Result<crate::Registered, BackendError>,
        Option<std::time::Instant>,
    ) {
        let store = match &file.key {
            Some(key) => Self::open_new_store(&file.path, key).await,
            None => Self::open_store(&file.path).await,
        };
        let store = match store {
            Ok(store) => store,
            Err(err) => return (Err(err), None),
        };
        let (url_tx, url_rx) = oneshot::channel();
        let link = Manager::link_secondary_device(
            store,
            signal_servers(self.server),
            device_name.to_owned(),
            url_tx,
        );
        let mut shown = None;
        let show_url = async {
            // An Err here means linking failed before it had a URL; `link` reports why.
            if let Ok(url) = url_rx.await {
                let url = if history {
                    transfer::offer_history(&url)
                } else {
                    url
                };
                shown = Some(std::time::Instant::now());
                on_url(url.to_string());
            }
        };
        let (linked, ()) = futures::join!(link, show_url);
        // Only a code the phone never answered may be replaced: Signal closed the socket
        // while waiting for the phone's message. A failure after the phone scanned (its
        // registration, say) is answered, however late it comes.
        let unscanned = linked.as_ref().err().is_some_and(code_ran_out);
        (
            linked.map_err(|err| BackendError::new(format!("linking failed: {err}"))),
            shown.filter(|_| unscanned),
        )
    }

    /// Removes what a cancelled or timed-out link began ([`lunfa_core::Backend::link_abandoned`]):
    /// its store and its linking marker, so no account is left behind. The core then removes the
    /// app database it opened for the slot, its key and the slot itself.
    ///
    /// If the phone had already linked the account (the cancel came while it started
    /// receiving), nothing is removed and the account is returned: it is kept, as any
    /// link. A store that holds an account is never removed here, as in #207.
    ///
    /// The dropped link's store pool was dropped with presage's link future, which owns
    /// it, so it can't be closed here first (the #139 rule): it closes on its own, and
    /// the process doesn't exit right after a cancel.
    pub(crate) async fn forget_link(&self) -> Option<AccountSummary> {
        let now = self.linking_now.borrow_mut().take()?;
        let account = now.account;
        if now.relink && !now.linked {
            return self.forget_relink(&account, now.same_account).await;
        }
        let file = self.store_file(&account);
        if now.linked || self.registered(&file).await == Some(true) {
            // `live()` may have been dropped part way: receiving for it starts at the
            // first command for the account (`linked()` starts it lazily), and the UI
            // loads its chats right after Linked.
            tracing::info!(%account, "a stopped link had already linked: kept");
            return Some(AccountSummary {
                id: account,
                name: None,
                problem: None,
            });
        }
        self.linked_this_run.borrow_mut().remove(&account);
        // The marker goes only with the store: a store left behind keeps its marker, so
        // the next link removes it rather than taking it for a free slot.
        if store_file::remove_db(&file.path) {
            if let Err(err) = std::fs::remove_file(self.linking_marker(&account))
                && err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(%account, error = %err, "could not clear the linking marker");
            }
            tracing::info!(%account, "removed what a stopped link began");
        } else {
            tracing::warn!(%account, "a stopped link's store stays until the next link");
        }
        None
    }

    /// Every slot with an account directory, in slot order.
    pub(crate) fn slots(&self) -> Result<Vec<AccountId>, BackendError> {
        let mut slots = Vec::new();
        for n in 1..=MAX_ACCOUNTS {
            let id = slot(n)?;
            if lunfa_core::storage::account_dir(&self.server_dir, &id).exists() {
                slots.push(id);
            }
        }
        Ok(slots)
    }

    /// Whether `account`'s store exists and holds a linked account.
    pub(crate) async fn is_linked(&self, account: &AccountId) -> Result<bool, BackendError> {
        let file = self.store_file(account);
        if self.linking(account).await {
            return Ok(false);
        }
        store_file::recover(&file.path)?;
        match store_file::state(&file.path)? {
            State::Missing => return Ok(false),
            State::Encrypted if file.key.is_none() => return Ok(true),
            State::Plain | State::Encrypted => {}
        }
        let store = Self::open_store_file(&file).await?;
        let linked = store.is_registered().await;
        if let Err(err) = presage::store::Store::close(&store).await {
            tracing::warn!(error = %err, "could not close the presage store");
        }
        Ok(linked)
    }

    /// The first slot with no linked account, for a new link.
    pub(crate) async fn free_slot(&self) -> Result<AccountId, BackendError> {
        for n in 1..=MAX_ACCOUNTS {
            let id = slot(n)?;
            if !self.is_linked(&id).await? {
                return Ok(id);
            }
        }
        Err(BackendError::new(format!(
            "{} already holds {MAX_ACCOUNTS} accounts, the most Lunfa links per server",
            self.server
        )))
    }

    pub(crate) fn linking_marker(&self, account: &AccountId) -> PathBuf {
        lunfa_core::storage::account_dir(&self.server_dir, account).join(LINKING_MARKER)
    }

    /// Whether a link into `account`'s slot is under way or never finished. A marker
    /// that outlived a link that did finish (its removal failed, or Lunfa stopped right
    /// then) is cleared, once the store can be read and holds an account.
    async fn linking(&self, account: &AccountId) -> bool {
        let marker = self.linking_marker(account);
        if !marker.try_exists().unwrap_or(false) {
            return false;
        }
        if self.registered(&self.store_file(account)).await == Some(true) {
            tracing::warn!(%account, "cleared a linking marker left by a finished link");
            if let Err(err) = std::fs::remove_file(&marker) {
                tracing::warn!(%account, error = %err, "could not clear the linking marker");
            }
            return false;
        }
        true
    }

    /// Whether the store holds an account; `None` if that can't be read (no file, or
    /// encrypted with no key yet).
    async fn registered(&self, file: &StoreFile) -> Option<bool> {
        match store_file::state(&file.path).ok()? {
            State::Missing => return None,
            State::Encrypted if file.key.is_none() => return None,
            State::Plain | State::Encrypted => {}
        }
        let store = Self::open_store_file(file).await.ok()?;
        let registered = store.is_registered().await;
        if let Err(err) = presage::store::Store::close(&store).await {
            tracing::warn!(error = %err, "could not close the presage store");
        }
        Some(registered)
    }

    pub(crate) fn store_path(&self, account: &AccountId) -> PathBuf {
        lunfa_core::storage::account_dir(&self.server_dir, account).join(STORE_FILE)
    }

    /// The account's store and its key, if the core has handed it over.
    pub(crate) fn store_file(&self, account: &AccountId) -> StoreFile {
        StoreFile {
            path: self.store_path(account),
            key: self.store_keys.borrow().get(account).cloned(),
        }
    }

    /// Opens an existing store, with its key when it is encrypted.
    pub(crate) async fn open_store_file(file: &StoreFile) -> Result<SqliteStore, BackendError> {
        let options = file.options()?.foreign_keys(true);
        SqliteStore::open_with_options(options, TRUST)
            .await
            .map_err(|err| BackendError::new(format!("could not open the account store: {err}")))
    }

    /// Opens a store to link into, encrypted with `key`: created encrypted if missing,
    /// and a plain one left by an earlier try encrypted first.
    pub(crate) async fn open_new_store(
        path: &Path,
        key: &DbKey,
    ) -> Result<SqliteStore, BackendError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|err| {
                BackendError::new(format!("could not create the account directory: {err}"))
            })?;
        }
        if store_file::state(path)? == State::Plain && !store_file::encrypt(path, key).await? {
            return Err(BackendError::new(
                "could not encrypt the store an earlier link left behind",
            ));
        }
        let options = store_file::keyed(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true),
            key,
        );
        SqliteStore::open_with_options(options, TRUST)
            .await
            .map_err(|err| BackendError::new(format!("could not open the account store: {err}")))
    }

    pub(crate) async fn open_store(path: &Path) -> Result<SqliteStore, BackendError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|err| {
                BackendError::new(format!("could not create the account directory: {err}"))
            })?;
        }
        let url = store_url(path)?;
        SqliteStore::open(&url, TRUST)
            .await
            .map_err(|err| BackendError::new(format!("could not open the account store: {err}")))
    }
}

/// Account slot `n` (from 1).
pub(crate) fn slot(n: u32) -> Result<AccountId, BackendError> {
    AccountId::try_from(format!("{SLOT_PREFIX}{n}"))
        .map_err(|_| BackendError::new("bad account slot (a bug)"))
}

/// The slot number of an account id this backend makes, or `None`.
pub(crate) fn slot_number(account: &AccountId) -> Option<u32> {
    let n: u32 = account.as_str().strip_prefix(SLOT_PREFIX)?.parse().ok()?;
    let canonical = format!("{SLOT_PREFIX}{n}");
    ((1..=MAX_ACCOUNTS).contains(&n) && canonical == account.as_str()).then_some(n)
}

/// The URL presage's store expects for a database file.
pub(crate) fn store_url(path: &Path) -> Result<String, BackendError> {
    let text = path
        .to_str()
        .ok_or_else(|| BackendError::new("the data directory path is not valid UTF-8"))?;
    // sqlx reads `?` as the start of connection options.
    if text.contains('?') {
        return Err(BackendError::new(
            "the data directory path contains '?', which SQLite URLs cannot hold",
        ));
    }
    Ok(format!("sqlite://{text}"))
}

pub(crate) fn signal_servers(server: Server) -> SignalServers {
    match server {
        Server::Staging => SignalServers::Staging,
        Server::Production => SignalServers::Production,
    }
}

/// How long a new link waits for the account's own profile name before it answers.
const NEW_NAME_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A newly linked account's own profile name, fetched now so the link's answer has it:
/// the fetch that `live` starts runs in the background, and `lunfa-cli link` exits
/// before it ends. `None` if it doesn't come within [`NEW_NAME_WAIT`].
async fn new_account_name(mut manager: crate::Registered) -> Option<String> {
    match tokio::time::timeout(NEW_NAME_WAIT, Box::pin(manager.retrieve_profile())).await {
        Ok(Ok(_)) => own_name(manager.store()).await,
        Ok(Err(err)) => {
            tracing::info!(error = %err, "could not fetch the new account's profile name");
            None
        }
        Err(_) => {
            tracing::info!("the new account's profile name did not come in time");
            None
        }
    }
}

/// The profile name the account's owner set in Signal, as stored the last time it was
/// fetched (see [`PresageBackend::live`]). `None` before the first fetch, or if it is
/// empty. Never the phone number.
pub(crate) async fn own_name(store: &SqliteStore) -> Option<String> {
    let data = store.load_registration_data().await.ok().flatten()?;
    let aci = data.service_ids.aci();
    let profile = store
        .profile(aci.into(), data.profile_key())
        .await
        .ok()
        .flatten()?;
    let name = profile.name?.to_string();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// Whether `err` is how presage ends a link whose code nobody scanned: the provisioning
/// socket closed (staging closes it after about 90 s with "Timeout") before the phone's
/// message came. Read from presage's `link_secondary_device` and libsignal-service's
/// `provisioning::link_device` (the waits for `ProvisioningStep::Message`).
fn code_ran_out<S: std::error::Error>(err: &presage::Error<S>) -> bool {
    use presage::libsignal_service::provisioning::ProvisioningError;
    matches!(
        err,
        presage::Error::NoProvisioningMessageReceived
            | presage::Error::ProvisioningError(
                ProvisioningError::MissingMessage
                    | ProvisioningError::WsClosing
                    | ProvisioningError::WsError { .. }
            )
    )
}

#[cfg(test)]
mod code_tests {
    use super::code_ran_out;
    use presage::libsignal_service::provisioning::ProvisioningError;

    type Error = presage::Error<presage_store_sqlite::SqliteStoreError>;

    #[test]
    fn only_a_closed_wait_for_the_phone_gives_a_new_code() {
        for ran_out in [
            Error::NoProvisioningMessageReceived,
            Error::ProvisioningError(ProvisioningError::MissingMessage),
            Error::ProvisioningError(ProvisioningError::WsClosing),
            Error::ProvisioningError(ProvisioningError::WsError {
                reason: "closed: Timeout".to_owned(),
            }),
        ] {
            assert!(code_ran_out(&ran_out), "{ran_out}");
        }
        // After the phone scanned: answered, not hidden behind a new code.
        for failed in [
            Error::ProvisioningError(ProvisioningError::MismatchedMac),
            Error::ProvisioningError(ProvisioningError::MissingProfileKey),
            Error::LinkingError,
        ] {
            assert!(!code_ran_out(&failed), "{failed}");
        }
    }
}
