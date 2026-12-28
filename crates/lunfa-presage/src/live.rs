//! Loaded accounts: each one's presage manager and receive loop, and how commands find
//! them.

use lunfa_core::db::AppDb;
use lunfa_core::{
    AccountId, AccountSummary, Backend as _, BackendError, CatchUp, ChatId, ConnectionState,
    MessageId, Update,
};
use presage::Manager;
use presage::libsignal_service::protocol::Aci;
use presage::store::{ContentsStore as _, StateStore};
use presage_store_sqlite::SqliteStore;
use tokio::sync::{mpsc, watch};

use crate::accounts::{own_name, slot_number};
use crate::convert::{self, Chat, Target};
use crate::marks::{MARKS_FILE, Marks};
use crate::settings_sync;
use crate::store_file::{self, State, StoreFile};
use crate::{PresageBackend, Registered, history, mirror, receive};

/// A loaded account and its receive loop.
#[derive(Debug)]
pub(crate) struct Live {
    pub(crate) handle: Handle,
    pub(crate) task: tokio::task::JoinHandle<()>,
}

/// What commands need from a loaded account. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Handle {
    pub(crate) manager: Registered,
    pub(crate) me: Aci,
    /// `true` while connected and caught up (see [`receive::run`]).
    pub(crate) drained: watch::Receiver<bool>,
    /// The connection state the receive loop last pushed.
    pub(crate) connection: watch::Receiver<ConnectionState>,
    /// What the receive loop hands the mirror beside the updates (#32).
    pub(crate) side: mpsc::Sender<mirror::Side>,
    pub(crate) marks: Marks,
    pub(crate) store_path: StoreFile,
    /// The account's app database, once the core attaches it: where mutes are kept.
    pub(crate) app_db: watch::Receiver<Option<AppDb>>,
    /// Whether the account's privacy settings came from the phone ([`settings_sync`]).
    /// Until then no read receipt or typing message goes out.
    pub(crate) settings_known: watch::Receiver<bool>,
    /// Signal's calling server, asked whether group calls still run ([`calls`]).
    ///
    /// [`calls`]: crate::calls
    pub(crate) sfu: &'static str,
    /// Where updates for the core go, for what a command finds on its way (a safety
    /// number change, [`crate::identity`]).
    pub(crate) updates: mpsc::Sender<lunfa_core::Update>,
    /// Rung to reconnect now ([`crate::wake`]).
    pub(crate) bell: crate::wake::Bell,
    /// Taken around every send ([`Handle::encrypt_turn`]).
    pub(crate) sending: std::rc::Rc<tokio::sync::Mutex<()>>,
}

impl Handle {
    /// This account's turn to send, held across one send. Encrypting reads a session,
    /// moves its ratchet on and writes it back, awaiting the store in between: two sends
    /// at once both read the same state, use the same counter, and the recipient can't
    /// read the second ("old counter", the lost messages of the live run of 28/12). Uploads
    /// run before it, beside each other; only encrypting and handing to the server wait.
    pub(crate) async fn encrypt_turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.sending.lock().await
    }
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the manager: it holds the account's keys.
        f.debug_struct("Handle")
            .field("drained", &*self.drained.borrow())
            .field("connection", &*self.connection.borrow())
            .finish_non_exhaustive()
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl PresageBackend {
    /// Loads every linked account and starts its receive loop, the first time it's
    /// called. Cancellation safe: an account is kept only once loaded, and a later call
    /// loads the rest.
    ///
    /// An account that doesn't load (its store is encrypted and the core has no key for
    /// it, because its app database didn't open) is left behind, so the others still
    /// receive; it is tried again once its key comes (a Retry that opened it).
    pub(crate) async fn start_all(&self) -> Result<(), BackendError> {
        if !self.all_started.get() {
            for account in self.accounts().await? {
                if let Err(err) = self.live(&account.id).await {
                    tracing::warn!(account = %account.id, error = %err, "not receiving for this account");
                    self.not_started.borrow_mut().insert(account.id);
                }
            }
            self.all_started.set(true);
        }
        let keyed: Vec<AccountId> = {
            let keys = self.store_keys.borrow();
            self.not_started
                .borrow()
                .iter()
                .filter(|id| keys.contains_key(*id))
                .cloned()
                .collect()
        };
        for account in keyed {
            // Tried once per key: a store that still won't load waits for a command.
            self.not_started.borrow_mut().remove(&account);
            if let Err(err) = self.live(&account).await {
                tracing::warn!(%account, error = %err, "still not receiving for this account");
            }
        }
        Ok(())
    }

    /// A linked account, starting its receive loop the first time. `None` if it is not
    /// linked. Cancellation safe: nothing is kept until the end.
    pub(crate) async fn live(&self, account: &AccountId) -> Result<Option<Handle>, BackendError> {
        if let Some(live) = self.live.borrow().get(account) {
            return Ok(Some(live.handle.clone()));
        }
        let account = account.clone();
        let Some(file) = self.prepare_store(&account).await? else {
            return Ok(None);
        };
        let store = Self::open_store_file(&file).await?;
        if !store.is_registered().await {
            return Ok(None);
        }
        let manager = Box::pin(Manager::load_registered(store))
            .await
            .map_err(|err| BackendError::new(format!("could not load the account: {err}")))?;
        let me = manager.registration_data().service_ids.aci();
        let marks = Marks::new(
            &lunfa_core::storage::account_dir(&self.server_dir, &account).join(MARKS_FILE),
            self.app_db_watch(&account).subscribe(),
        );
        let (drained_tx, drained) = watch::channel(false);
        // `offline` until the loop starts, so its first `connecting` is pushed.
        let (connection_tx, connection) = watch::channel(ConnectionState::Offline);
        let (side, side_rx) = mpsc::channel(mirror::SIDE_QUEUE);
        let account_dir = lunfa_core::storage::account_dir(&self.server_dir, &account);
        let settings_known = settings_sync::start(&manager, &account_dir);
        self.sides.borrow_mut().insert(account.clone(), side_rx);
        let handle = Handle {
            manager,
            me,
            drained,
            connection,
            side,
            marks,
            store_path: file,
            app_db: self.app_db_watch(&account).subscribe(),
            settings_known,
            sfu: crate::calls::sfu_url(self.server),
            updates: self.updates_tx.clone(),
            bell: crate::wake::Bell::default(),
            sending: std::rc::Rc::default(),
        };
        let task = tokio::task::spawn_local(receive::run(
            handle.clone(),
            account.clone(),
            self.updates_tx.clone(),
            drained_tx,
            connection_tx,
        ));
        crate::calls::watch(handle.clone(), account.clone(), self.updates_tx.clone());
        // Our own profile name, for the account list: fetched once per run and kept in
        // presage's store, where `accounts` reads it. Not awaited: no network on startup.
        // When the name is new or changed, push it so the account list shows it live.
        let mut profile = handle.manager.clone();
        let updates = self.updates_tx.clone();
        let id = account.clone();
        tokio::task::spawn_local(async move {
            let before = own_name(profile.store()).await;
            // An encrypted store was listed with no name, before its key came: show the
            // stored one now.
            if before.is_some() {
                let _ = updates
                    .send(Update::AccountUpdated {
                        account: AccountSummary {
                            id: id.clone(),
                            name: before.clone(),
                            problem: None,
                        },
                    })
                    .await;
            }
            if let Err(err) = Box::pin(profile.retrieve_profile()).await {
                tracing::info!(error = %err, "could not fetch our own profile name");
                return;
            }
            let name = own_name(profile.store()).await;
            if name.is_some() && name != before {
                // Fails only when the backend is gone: nobody left to tell.
                let _ = updates
                    .send(Update::AccountUpdated {
                        account: AccountSummary {
                            id,
                            name,
                            problem: None,
                        },
                    })
                    .await;
            }
        });
        tracing::info!(%account, server = %self.server, "receiving");
        self.live.borrow_mut().insert(
            account,
            Live {
                handle: handle.clone(),
                task,
            },
        );
        Ok(Some(handle))
    }

    /// The account's store, ready to open: encrypted first if it is still plain and its
    /// key has come ([`store_file::encrypt`]). `None` if there is no store. Nothing may
    /// have the store open.
    ///
    /// # Errors
    ///
    /// [`BackendError`] if the store is encrypted and its key hasn't come, or can't be
    /// read. A failed encryption is logged and the store stays plain.
    pub(crate) async fn prepare_store(
        &self,
        account: &AccountId,
    ) -> Result<Option<StoreFile>, BackendError> {
        let mut file = self.store_file(account);
        store_file::recover(&file.path)?;
        match (store_file::state(&file.path)?, &file.key) {
            (State::Missing, _) => return Ok(None),
            (State::Encrypted, None) => return Err(store_file::locked()),
            // Linked in this run: the link's manager or history transfer may still have
            // it open, so it is encrypted at the next start.
            (State::Plain, Some(_)) if self.linked_this_run.borrow().contains(account) => {}
            // Made before stores were encrypted.
            (State::Plain, Some(key)) => match store_file::encrypt(&file.path, key).await {
                Ok(true) => store_file::clear_failed(&file.path),
                Ok(false) => store_file::failed(
                    &file.path,
                    "the encrypted copy did not hold the same rows as the original",
                ),
                Err(err) => {
                    tracing::warn!(%account, error = %err, "keeping the account store unencrypted");
                    store_file::failed(&file.path, &err.to_string());
                }
            },
            (State::Plain | State::Encrypted, _) => {}
        }
        // Still plain (encryption failed, or a store linked this run, whose key isn't
        // made yet): opened plain, and encrypted at a later start.
        if store_file::state(&file.path)? == State::Plain {
            file.key = None;
        }
        Ok(Some(file))
    }

    /// Checks the account is one of this backend's slots and linked, and returns it.
    pub(crate) async fn linked(&self, account: &AccountId) -> Result<Handle, BackendError> {
        if slot_number(account).is_none() {
            return Err(BackendError::not_found(format!("no account {account}")));
        }
        self.live(account)
            .await?
            .ok_or_else(|| BackendError::not_found(format!("{account} is not linked")))
    }

    /// Follows the receive loops' connection states ([`lunfa_core::Backend::catch_up`]).
    pub(crate) async fn catch_up_all(
        &self,
        seen: Option<CatchUp>,
    ) -> Result<CatchUp, BackendError> {
        self.start_all().await?;
        let mut states: Vec<watch::Receiver<ConnectionState>> = self
            .live
            .borrow()
            .values()
            .map(|live| live.handle.connection.clone())
            .collect();
        if states.is_empty() {
            return Ok(CatchUp::Drained);
        }
        loop {
            let now = states
                .iter_mut()
                .map(|state| match *state.borrow_and_update() {
                    ConnectionState::Offline | ConnectionState::Connecting => CatchUp::Connecting,
                    ConnectionState::CatchingUp => CatchUp::Draining,
                    // An unlinked account has nothing to catch up on.
                    ConnectionState::Connected | ConnectionState::Unlinked => CatchUp::Drained,
                })
                .min_by_key(|stage| match stage {
                    CatchUp::Connecting => 0,
                    CatchUp::Draining => 1,
                    CatchUp::Drained => 2,
                })
                .unwrap_or(CatchUp::Drained);
            if Some(now) != seen {
                return Ok(now);
            }
            // An unlinked account's loop has ended (#50): nothing more comes from it, and
            // its startup isn't held up for it.
            states.retain(|state| *state.borrow() != ConnectionState::Unlinked);
            if states.is_empty() {
                std::future::pending::<()>().await;
            }
            let changes = states.iter_mut().map(|state| Box::pin(state.changed()));
            let (changed, _, _) = futures::future::select_all(changes).await;
            if changed.is_err() {
                return Err(BackendError::new(
                    "Lunfa stopped receiving from Signal: this device may have been unlinked. \
                     Show log has the reason; link again to receive.",
                ));
            }
        }
    }
}

impl Handle {
    pub(crate) fn store(&self) -> &SqliteStore {
        self.manager.store()
    }

    /// The chat and the store thread behind a chat id; `not_found` if there is none.
    pub(crate) async fn resolve(
        &self,
        chat: &ChatId,
    ) -> Result<(Chat, presage::store::Thread), BackendError> {
        let no_chat = || BackendError::not_found(format!("no chat {chat}"));
        let target = convert::parse_chat(chat).ok_or_else(no_chat)?;
        let thread = match target {
            Target::Group(_) => {
                let threads = history::threads(&self.store_path).await?;
                convert::thread_of(target, self.me, history::group_keys(&threads))
            }
            _ => convert::thread_of(target, self.me, []),
        }
        .ok_or_else(no_chat)?;
        Ok((convert::chat_of_thread(&thread, self.me), thread))
    }

    /// The store time of message `id` in `thread`; `not_found` unless that text is there.
    pub(crate) async fn check_message(
        &self,
        thread: &presage::store::Thread,
        chat: &ChatId,
        id: &MessageId,
    ) -> Result<u64, BackendError> {
        let no_message = || BackendError::not_found(format!("no message {id} in {chat}"));
        let time = convert::message_time(id).ok_or_else(no_message)?;
        let stored = self
            .store()
            .message(thread, time)
            .await
            .map_err(|err| BackendError::new(format!("could not read messages: {err}")))?;
        let same = stored
            .and_then(|content| convert::text(&content, self.me))
            .and_then(|text| text.id())
            .is_some_and(|found| found == *id);
        if same { Ok(time) } else { Err(no_message()) }
    }
}
