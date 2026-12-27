//! The background tasks beside each account's receive loop: the Link & Sync history
//! transfer (`src/transfer.rs`) and the mirror that keeps the app database in step
//! (`src/mirror.rs`).

use std::path::PathBuf;

use lunfa_core::db::AppDb;
use lunfa_core::{AccountId, Update};
use presage::libsignal_service::protocol::Aci;
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

use crate::backup::write;
use crate::live::Handle;
use crate::transfer::{self, HistoryReport, HistoryTransfer};
use crate::{PresageBackend, Registered, backup, mirror};

/// Written in the account directory once presage's store has been copied into the app
/// database in full; after that, startup copies only what's new.
pub const BACKFILL_MARKER: &str = "app-db-backfilled";
/// In an account directory: the timers of disappearing messages saved before Lunfa kept
/// them are filled in (#38, [`crate::expire::repair_timers`]).
pub(crate) const TIMERS_MARKER: &str = "app-db-timers";

/// A history transfer running on the core's `LocalSet`; aborted when dropped.
#[derive(Debug)]
pub(crate) struct Transfer(tokio::task::JoinHandle<()>);

impl Drop for Transfer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A backup import's task, and the flag that ends its decryption pass, which runs off
/// the core's thread where aborting the task can't reach it. Dropping it stops both.
#[derive(Debug)]
pub(crate) struct BackupTask {
    task: Transfer,
    stop: StopOnDrop,
}

/// Sets its flag when dropped.
#[derive(Debug)]
struct StopOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

impl BackupTask {
    /// Whether the import has ended.
    pub(crate) fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Stops the import and waits until its task is gone.
    pub(crate) async fn stop(self) {
        let Self { task, stop } = self;
        drop(stop);
        task.stop().await;
    }
}

impl Transfer {
    /// Whether the task has ended.
    pub(crate) fn is_finished(&self) -> bool {
        self.0.is_finished()
    }

    /// Aborts the task and waits until it is gone, so whatever it held (database
    /// connections) is dropped.
    pub(crate) async fn stop(mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl PresageBackend {
    /// [`lunfa_core::Backend::import_backup`]: finds the backup and checks the key, then
    /// imports it in a task beside the receive loop.
    pub(crate) async fn start_backup_import(
        &self,
        account: &AccountId,
        folder: &std::path::Path,
        key: &lunfa_core::backup::RecoveryKey,
        media: lunfa_core::backup::BackupMedia,
    ) -> Result<lunfa_core::backup::BackupFound, lunfa_core::BackendError> {
        if self
            .backup_imports
            .borrow()
            .get(account)
            .is_some_and(|running| !running.is_finished())
        {
            return Err(lunfa_core::BackendError::not_allowed(
                "a backup import is already running for this account",
            ));
        }
        let me = self.linked(account).await?.me;
        let Some(db) = self.app_db_watch(account).borrow().clone() else {
            return Err(lunfa_core::BackendError::new(
                "the account's database isn't open yet: try again in a moment",
            ));
        };
        let found = backup::find(folder, key, &me, media).await?;
        let answer = found.found.clone();
        tracing::info!(snapshot = %answer.snapshot, "importing a Signal backup");
        let progress = backup::Progress {
            updates: self.updates_tx.clone(),
            account: account.clone(),
        };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let task = tokio::task::spawn_local(backup::run(
            found,
            me,
            db,
            progress,
            std::sync::Arc::clone(&stop),
        ));
        self.backup_imports.borrow_mut().insert(
            account.clone(),
            BackupTask {
                task: Transfer(task),
                stop: StopOnDrop(stop),
            },
        );
        Ok(answer)
    }

    /// [`lunfa_core::Backend::create_backup`]: gathers what a backup needs from
    /// presage's store, then makes it in a task beside the receive loop.
    pub(crate) async fn start_backup_create(
        &self,
        account: &AccountId,
        folder: &std::path::Path,
    ) -> Result<(), lunfa_core::BackendError> {
        use presage::store::{ContentsStore as _, StateStore as _};
        if self
            .backup_creates
            .borrow()
            .get(account)
            .is_some_and(|running| !running.is_finished())
        {
            return Err(lunfa_core::BackendError::not_allowed(
                "a backup is already being made for this account",
            ));
        }
        let live = self.linked(account).await?;
        let Some(db) = self.app_db_watch(account).borrow().clone() else {
            return Err(lunfa_core::BackendError::new(
                "the account's database isn't open yet: try again in a moment",
            ));
        };
        let failed = |what: &'static str| {
            move |err: presage_store_sqlite::SqliteStoreError| {
                tracing::warn!(%account, error = %err, "could not read {what} for a backup");
                lunfa_core::BackendError::new(format!("could not read {what}"))
            }
        };
        let Some(pool) = live
            .store()
            .fetch_account_entropy_pool()
            .await
            .map_err(failed("the account's keys"))?
        else {
            return Err(lunfa_core::BackendError::not_allowed(
                "Lunfa doesn't have this account's recovery key yet: open Signal on the phone, wait a minute and try again",
            ));
        };
        let backup_key = Zeroizing::new(
            presage::libsignal_service::libsignal_account_keys::BackupKey::derive_from_account_entropy_pool(&pool).0,
        );
        write::check_folder(folder, &backup_key, &live.me).await?;
        let settings = live.manager.settings();
        let owner = write::Owner {
            me: live.me,
            backup_key,
            media_root_key: Zeroizing::new([0; 32]),
            profile_key: Zeroizing::new(live.manager.registration_data().profile_key().get_bytes()),
            settings: write::Settings {
                read_receipts: settings.read_receipts,
                typing_indicators: settings.typing_indicators,
                link_previews: settings.link_previews,
                sealed_sender_indicators: settings.unidentified_delivery_indicators,
                stories: settings.stories,
                story_view_receipts: settings.story_view_receipts,
            },
        };
        let mut known = write::Known::default();
        for contact in live
            .store()
            .contacts()
            .await
            .map_err(failed("contacts"))?
            .filter_map(Result::ok)
        {
            let person = write::Person {
                profile_key: <[u8; 32]>::try_from(contact.profile_key.as_slice()).ok(),
                e164: contact
                    .phone_number
                    .and_then(|p| p.to_string().strip_prefix('+')?.parse().ok()),
            };
            known.people.insert(Aci::from(contact.uuid), person);
        }
        for (master_key, group) in live
            .store()
            .groups()
            .await
            .map_err(failed("groups"))?
            .filter_map(Result::ok)
        {
            for member in &group.members {
                let person = known.people.entry(member.aci).or_default();
                person
                    .profile_key
                    .get_or_insert(member.profile_key.get_bytes());
            }
            let (identifier, frame) = write::group_frame(master_key, &group);
            known.groups.insert(identifier, frame);
        }
        let now = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
        let snapshot = write::snapshot_name(&now.datetime());
        let reporter = write::Reporter {
            updates: self.updates_tx.clone(),
            account: account.clone(),
        };
        tracing::info!(%account, %snapshot, "making a Signal backup");
        let task = tokio::task::spawn_local(make_backup(
            live,
            db,
            owner,
            known,
            folder.to_path_buf(),
            snapshot,
            reporter,
        ));
        self.backup_creates
            .borrow_mut()
            .insert(account.clone(), Transfer(task));
        Ok(())
    }

    /// [`lunfa_core::Backend::cancel_backup_import`]: stops the account's backup import
    /// task. It saves in batches, one transaction each: the batch it was filling (up to
    /// 500 messages) is taken back, every earlier one stays, and importing again fills
    /// in the rest. A decryption pass already running off the core's thread stops
    /// at its next chunk.
    pub(crate) async fn cancel_backup(
        &self,
        account: &AccountId,
    ) -> Result<bool, lunfa_core::BackendError> {
        if crate::accounts::slot_number(account).is_none() {
            return Err(lunfa_core::BackendError::not_found(format!(
                "no account {account}"
            )));
        }
        let running = self.backup_imports.borrow_mut().remove(account);
        let Some(running) = running else {
            return Ok(false);
        };
        let stopped = !running.is_finished();
        running.stop().await;
        if stopped {
            tracing::info!(%account, "cancelled a backup import");
        }
        Ok(stopped)
    }

    /// Pushes the end state of a transfer that ended before it started.
    pub(crate) fn push_history_end(&self, account: AccountId, ended: &HistoryReport) {
        let progress = transfer::end_state(ended, None);
        if self
            .updates_tx
            .try_send(Update::HistoryImport { account, progress })
            .is_err()
        {
            tracing::warn!("the update queue is full: the history import's end not pushed");
        }
    }

    /// Starts the history transfer the phone offered when linking `manager`, or reports
    /// that it offered none.
    pub(crate) fn start_transfer(
        &self,
        account: &AccountId,
        manager: &Registered,
        report: Option<std::sync::mpsc::Sender<HistoryReport>>,
    ) {
        // This run owns the account's transfer: no resume of an older one.
        self.history_checked.borrow_mut().insert(account.clone());
        let pending = match transfer::Pending::from_linked(manager, self.archive_path(account)) {
            Ok(Some(pending)) => pending,
            Ok(None) => {
                tracing::info!("the phone did not offer message history");
                let ended = Ok(HistoryTransfer::NotOffered);
                self.push_history_end(account.clone(), &ended);
                send_report(report.as_ref(), ended);
                return;
            }
            Err(err) => {
                let ended = Err(err);
                self.push_history_end(account.clone(), &ended);
                send_report(report.as_ref(), ended);
                return;
            }
        };
        let app_db = self.app_db_watch(account).subscribe();
        let progress = transfer::Progress::new(self.updates_tx.clone(), account.clone());
        let task = tokio::task::spawn_local(async move {
            send_report(
                report.as_ref(),
                Box::pin(pending.run(app_db, &progress)).await,
            );
        });
        self.transfers.borrow_mut().push(Transfer(task));
    }

    /// Where `account`'s downloaded history archive is kept until its import commits.
    pub(crate) fn archive_path(&self, account: &AccountId) -> PathBuf {
        lunfa_core::storage::account_dir(&self.server_dir, account).join(transfer::ARCHIVE_FILE)
    }

    /// Resumes a history transfer an earlier run kept in `account`'s app database (a
    /// quit or crash before its import committed), once the database and the account
    /// are both open, and only once per run.
    pub(crate) fn resume_transfer(&self, account: &AccountId, live: &Handle) {
        if self.history_checked.borrow().contains(account) {
            return;
        }
        let watch = self.app_db_watch(account);
        let Some(db) = watch.borrow().clone() else {
            return;
        };
        self.history_checked.borrow_mut().insert(account.clone());
        let manager = live.manager.clone();
        let archive_path = self.archive_path(account);
        let app_db = watch.subscribe();
        let progress = transfer::Progress::new(self.updates_tx.clone(), account.clone());
        let report = self.history.clone();
        let task = tokio::task::spawn_local(async move {
            let kept = match db.pending_history().await {
                Ok(Some(kept)) => kept,
                Ok(None) => return,
                Err(err) => {
                    tracing::warn!(error = %err, "could not read a kept history transfer");
                    return;
                }
            };
            tracing::info!(?kept, "resuming the history transfer");
            let pending = match transfer::Pending::resume(&manager, kept, archive_path) {
                Ok(pending) => pending,
                Err(err) => {
                    tracing::warn!(error = %err, "could not resume the history transfer");
                    return;
                }
            };
            drop(manager);
            let ended = Box::pin(pending.run(app_db, &progress)).await;
            send_report(report.as_ref(), ended);
        });
        self.transfers.borrow_mut().push(Transfer(task));
    }

    /// Starts the task that keeps the app database in step, once it and the account are
    /// both open, and only once per run.
    pub(crate) fn start_mirror(&self, account: &AccountId, live: &Handle) {
        if self.mirrors.borrow().contains_key(account) {
            return;
        }
        let Some(db) = self.app_db_watch(account).borrow().clone() else {
            return;
        };
        let marker =
            lunfa_core::storage::account_dir(&self.server_dir, account).join(BACKFILL_MARKER);
        let Some(side) = self.sides.borrow_mut().remove(account) else {
            return;
        };
        let (jobs_tx, jobs) = mpsc::unbounded_channel();
        let task = tokio::task::spawn_local(mirror::run(
            live.clone(),
            db,
            marker,
            jobs,
            side,
            self.updates_tx.clone(),
            account.clone(),
        ));
        self.mirrors
            .borrow_mut()
            .insert(account.clone(), (jobs_tx, Transfer(task)));
    }

    /// The watch holding `account`'s app database, made empty the first time.
    pub(crate) fn app_db_watch(&self, account: &AccountId) -> watch::Sender<Option<AppDb>> {
        self.app_dbs
            .borrow_mut()
            .entry(account.clone())
            .or_insert_with(|| watch::Sender::new(None))
            .clone()
    }

    /// The app database, once it holds everything presage's store does: attached, and
    /// one full copy finished ([`BACKFILL_MARKER`]). Until then the chat list and
    /// timeline read presage's store, so nothing disappears while the first copy runs.
    pub(crate) fn readable_db(&self, account: &AccountId) -> Option<AppDb> {
        let db = self.app_dbs.borrow().get(account)?.borrow().clone()?;
        let marker =
            lunfa_core::storage::account_dir(&self.server_dir, account).join(BACKFILL_MARKER);
        marker.exists().then_some(db)
    }

    /// Hands a job to `account`'s mirror task, if it runs. Never waits.
    pub(crate) fn queue_mirror(&self, account: &AccountId, job: mirror::Job) {
        if let Some((jobs, _)) = self.mirrors.borrow().get(account) {
            // Fails only once the task is gone; the next backfill copies what's missed.
            let _ = jobs.send(job);
        }
    }
}

/// Sends a transfer report; nobody waiting for it is not an error.
/// Hands a transfer's end to whoever waits for it (`lunfa-cli link --history`), if anyone.
/// The UI learns it from [`lunfa_core::Update::HistoryImport`] either way.
fn send_report(report: Option<&std::sync::mpsc::Sender<HistoryReport>>, outcome: HistoryReport) {
    let Some(report) = report else {
        return;
    };
    if report.send(outcome).is_err() {
        tracing::info!("a history transfer ended with nobody waiting for its report");
    }
}

/// Makes one backup ([`PresageBackend::start_backup_create`]): the phone's media key
/// first (asked for when it isn't known), then the backup, then one end state.
async fn make_backup(
    live: Handle,
    db: AppDb,
    mut owner: write::Owner,
    known: write::Known,
    folder: PathBuf,
    snapshot: String,
    reporter: write::Reporter,
) {
    use lunfa_core::backup::{BackupCreateFailure, BackupCreation, MEDIA_KEY_WAIT_SECS};
    let key = match db.media_root_key().await {
        Ok(Some(key)) => Some(key),
        _ => {
            reporter.report(BackupCreation::WaitingForPhone).await;
            if let Err(err) = crate::media_key::request(&live).await {
                tracing::warn!(error = %err, "could not ask the phone for its media key");
            }
            crate::media_key::wait_for(&db, std::time::Duration::from_secs(MEDIA_KEY_WAIT_SECS))
                .await
        }
    };
    let Some(key) = key else {
        tracing::info!("the phone didn't send its media key; no backup made");
        let reason = BackupCreateFailure::NoMediaKey;
        reporter.report(BackupCreation::Failed { reason }).await;
        return;
    };
    owner.media_root_key = key;
    let source = crate::attachments::ForBackup {
        db: db.clone(),
        servers: live.manager.registration_data().signal_servers,
    };
    let made = write::make(&db, &owner, &known, &source, &folder, &snapshot, &reporter).await;
    let end = match made {
        Ok(written) => {
            tracing::info!(
                chats = written.chats,
                messages = written.messages,
                skipped = written.skipped,
                files = written.files,
                files_left_out = written.files_left_out,
                "made a Signal backup"
            );
            BackupCreation::Done {
                snapshot: written.snapshot,
                folder: written.folder.display().to_string(),
                chats: written.chats,
                messages: written.messages,
                skipped: written.skipped,
                files: written.files,
                files_left_out: written.files_left_out,
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "could not make a Signal backup");
            BackupCreation::Failed {
                reason: err.reason(),
            }
        }
    };
    reporter.report(end).await;
}
