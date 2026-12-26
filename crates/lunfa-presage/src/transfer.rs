//! Link & Sync: asking the phone for message history while linking, waiting for its
//! archive, downloading it and reading it (`research/link-and-sync.md`).
//!
//! Adapted from faro (<https://github.com/harababurel/faro>,
//! `crates/faro-presage/src/link.rs` and `crates/faro-presage/src/transfer.rs` at rev
//! 80662a2, its D164; AGPL-3.0, copyright the faro contributors). The long poll follows
//! Signal Desktop's `getTransferArchive` (`ts/textsecure/WebAPI.preload.ts`, rev c1bd1e3).
//!
//! The steps:
//! 1. The QR code's `sgnl://linkdevice` URL carries `capabilities=backup5`, so the phone
//!    offers to transfer history ([`offer_history`]).
//! 2. If the user accepts, the provisioning message carries a one-time
//!    `ephemeral_backup_key`; presage hands it out as
//!    `RegistrationData::ephemeral_backup_key` and never stores it.
//! 3. The new device long-polls `GET /v1/devices/transfer_archive` until the phone has
//!    uploaded the archive to the transit CDN, or says it won't.
//! 4. It downloads the archive from the CDN and decrypts it with keys made from that
//!    one-time key and the account's ACI (`src/archive.rs`).
//!
//! 5. It imports the archive into the account's app database (`src/import.rs`).
//!
//! The transfer is kept in the app database (the one-time key, then where the archive
//! is, then the encrypted archive as [`ARCHIVE_FILE`]) until the import commits, so a
//! quit or a crash resumes it at the next start. Logs carry counts, never content,
//! numbers or keys.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::AsyncReadExt as _;
use lunfa_core::db::{AppDb, PendingHistory};
use lunfa_core::{AccountId, BackendError, HistoryImport, HistoryImportFailure, Update};
use presage::libsignal_service::configuration::{Endpoint, ServiceCredentials};
use presage::libsignal_service::prelude::PushService;
use presage::libsignal_service::protocol::Aci;
use presage::libsignal_service::push_service::HttpAuthOverride;
use presage::libsignal_service::utils::TryIntoE164 as _;
use presage::proto::AttachmentPointer;
use presage::proto::attachment_pointer::AttachmentIdentifier;
use reqwest::{Method, StatusCode};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use url::Url;
use zeroize::Zeroizing;

use crate::Registered;
use crate::archive::{self, ArchiveError, ArchiveKeys, ArchiveSummary, MAX_ARCHIVE_BYTES};
use crate::import::{self, ImportReport};

/// The link capability that makes the phone offer history (Signal Desktop's
/// `LinkedDeviceCapabilities.backup5`).
const CAPABILITY: &str = "backup5";
/// How long to wait for the phone to build and upload the archive. Signal Desktop waits
/// up to an hour; a big account takes minutes.
const UPLOAD_WAIT: Duration = Duration::from_secs(30 * 60);
/// How long the server holds each poll. Below the 65 s read timeout of libsignal-service's
/// HTTP client, so a quiet poll is never cut off.
const POLL_SECS: u64 = 55;
/// Extra time the client gives each poll to answer (Signal Desktop gives 15 s).
const POLL_LEEWAY: Duration = Duration::from_secs(15);
/// A poll answered faster than this waits [`POLL_PAUSE`] before the next one, so a
/// server that does not hold polls is not hammered.
const POLL_FAST: Duration = Duration::from_secs(1);
const POLL_PAUSE: Duration = Duration::from_secs(2);
/// How long the download may take in all.
const DOWNLOAD_WAIT: Duration = Duration::from_secs(30 * 60);
/// How long a downloaded archive waits for the account's app database to open (the
/// keyring may be asking the user to unlock it).
const APP_DB_WAIT: Duration = Duration::from_secs(5 * 60);
/// Our user agent for these requests (`SPEC.md`, rules toward Signal).
pub(crate) const USER_AGENT: &str = concat!("lunfa/", env!("CARGO_PKG_VERSION"));

/// What came of asking the phone for message history while linking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryTransfer {
    /// The archive arrived, authenticated and decrypted, and was imported into the app
    /// database: the archive's counts, then what the import saved and skipped.
    Imported(ArchiveSummary, ImportReport),
    /// The archive arrived and decrypted, but the account's app database never opened
    /// (the keyring refused, say), so nothing was imported. These are its counts.
    Read(ArchiveSummary),
    /// The phone sent no history key: the user chose not to transfer history, or the
    /// phone cannot.
    NotOffered,
    /// The phone gave up on the transfer and asked to continue without history.
    ContinueWithoutUpload,
    /// The phone asked this device to link again.
    RelinkRequested,
    /// The phone did not upload the archive within the wait.
    TimedOut,
}

/// What the backend reports once a history transfer ends.
pub type HistoryReport = Result<HistoryTransfer, BackendError>;

/// Where a transfer reports its progress: as [`Update::HistoryImport`] for the UI.
#[derive(Debug, Clone)]
pub(crate) struct Progress {
    updates: mpsc::Sender<Update>,
    account: AccountId,
}

impl Progress {
    pub(crate) fn new(updates: mpsc::Sender<Update>, account: AccountId) -> Self {
        Self { updates, account }
    }

    /// Pushes one state. Waits for room rather than dropping it: the end state must
    /// arrive.
    pub(crate) async fn report(&self, progress: HistoryImport) {
        let update = Update::HistoryImport {
            account: self.account.clone(),
            progress,
        };
        if self.updates.send(update).await.is_err() {
            tracing::debug!("nobody reads updates any more");
        }
    }
}

/// The state that ends a transfer, given how it ended and the last state reported before
/// that. An error is blamed on the step it happened in.
pub(crate) fn end_state(report: &HistoryReport, last: Option<&HistoryImport>) -> HistoryImport {
    let failed = |reason| HistoryImport::Failed { reason };
    match report {
        Ok(HistoryTransfer::Imported(_, report)) => HistoryImport::Done {
            chats: report.chats,
            messages: report
                .messages_inserted
                .saturating_add(report.messages_merged),
            skipped: report
                .skipped
                .values()
                .fold(0_u64, |sum, n| sum.saturating_add(*n)),
        },
        Ok(HistoryTransfer::Read(_)) => failed(HistoryImportFailure::NotSaved),
        Ok(HistoryTransfer::NotOffered | HistoryTransfer::ContinueWithoutUpload) => {
            HistoryImport::NoHistory
        }
        Ok(HistoryTransfer::RelinkRequested) => failed(HistoryImportFailure::PhoneRelinked),
        Ok(HistoryTransfer::TimedOut) => failed(HistoryImportFailure::PhoneTimedOut),
        Err(_) => match last {
            // Decrypting, reading or saving: the archive is at fault.
            Some(
                HistoryImport::Downloading {
                    total_bytes: Some(_),
                    ..
                }
                | HistoryImport::Importing { .. },
            ) => failed(HistoryImportFailure::Archive),
            _ => failed(HistoryImportFailure::Download),
        },
    }
}

/// Adds `backup5` to the provisioning URL's capabilities, keeping any already there.
pub(crate) fn offer_history(url: &Url) -> Url {
    let mut pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    match pairs.iter_mut().find(|(name, _)| name == "capabilities") {
        Some((_, list)) => {
            if !list.split(',').any(|capability| capability == CAPABILITY) {
                if !list.is_empty() {
                    list.push(',');
                }
                list.push_str(CAPABILITY);
            }
        }
        None => pairs.push(("capabilities".to_owned(), CAPABILITY.to_owned())),
    }
    let mut out = url.clone();
    out.query_pairs_mut().clear().extend_pairs(pairs);
    out
}

/// The encrypted archive's file in the account directory, kept from download until the
/// import commits. Still encrypted under the phone's one-time key, which only the app
/// database holds.
pub(crate) const ARCHIVE_FILE: &str = "history-archive.enc";
/// Runs of a kept transfer before it gives up: each start of Lunfa retries a transfer
/// that stopped on a network or database error.
const MAX_ATTEMPTS: u32 = 3;

/// How far a transfer got.
enum Stage {
    /// The phone offered history and has not uploaded yet.
    Offered,
    /// The phone uploaded the archive here: CDN number and key.
    Uploaded(u32, String),
    /// The encrypted archive is in [`ARCHIVE_FILE`].
    Downloaded,
}

/// Everything a transfer needs from a linked account; the manager itself stays behind.
pub(crate) struct Pending {
    push: PushService,
    aci: Aci,
    key: Zeroizing<[u8; 32]>,
    offered_at_ms: u64,
    stage: Stage,
    /// Where the encrypted archive is kept.
    archive_path: PathBuf,
    /// The app database already holds this transfer (it is a resumed one).
    kept: bool,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pending(..)")
    }
}

/// Why a transfer stopped early, and whether a later start should try again.
struct Stop {
    err: BackendError,
    retry: bool,
}

impl From<BackendError> for Stop {
    /// Network and database failures: worth another try.
    fn from(err: BackendError) -> Self {
        Self { err, retry: true }
    }
}

impl Pending {
    /// The transfer the phone offered when linking `manager`, or `None` if it offered
    /// none. `archive_path` is where the downloaded archive is kept.
    ///
    /// # Errors
    ///
    /// If the account's credentials cannot be read.
    pub(crate) fn from_linked(
        manager: &Registered,
        archive_path: PathBuf,
    ) -> Result<Option<Self>, BackendError> {
        let Some(key) = manager.registration_data().ephemeral_backup_key() else {
            return Ok(None);
        };
        let (push, aci) = connect(manager)?;
        Ok(Some(Self {
            push,
            aci,
            key: Zeroizing::new(key),
            offered_at_ms: now_ms(),
            stage: Stage::Offered,
            archive_path,
            kept: false,
        }))
    }

    /// A transfer an earlier run kept in the app database, picked up where it stopped.
    ///
    /// # Errors
    ///
    /// If the account's credentials cannot be read.
    pub(crate) fn resume(
        manager: &Registered,
        kept: PendingHistory,
        archive_path: PathBuf,
    ) -> Result<Self, BackendError> {
        let (push, aci) = connect(manager)?;
        let PendingHistory {
            key,
            offered_at_ms,
            location,
            downloaded,
            ..
        } = kept;
        let stage = stage_for(location, downloaded, &archive_path);
        Ok(Self {
            push,
            aci,
            key,
            offered_at_ms,
            stage,
            archive_path,
            kept: true,
        })
    }

    /// Waits for the archive, downloads it, reads it and imports it, reporting each step
    /// to `progress`, then the end state.
    ///
    /// Once the account's app database is open, it keeps the transfer (the key, then
    /// where the archive is, then the archive itself) until the import commits, so a
    /// quit or a crash resumes it at the next start ([`Pending::resume`]). An ending
    /// that can't get better (the phone said no, the archive doesn't decrypt) forgets
    /// it; a network or database failure keeps it for the next start, up to
    /// [`MAX_ATTEMPTS`] runs.
    pub(crate) async fn run(
        self,
        app_db: watch::Receiver<Option<AppDb>>,
        progress: &Progress,
    ) -> HistoryReport {
        let mut last = None;
        let mut keeper = Keeper {
            app_db,
            key: Zeroizing::new(*self.key),
            offered_at_ms: self.offered_at_ms,
            archive_path: self.archive_path.clone(),
            kept: self.kept,
        };
        let stopped = if self.kept {
            keeper.count_attempt().await
        } else {
            Ok(())
        };
        let outcome = match stopped {
            Ok(()) => Box::pin(self.steps(&mut keeper, progress, &mut last)).await,
            Err(stop) => Err(stop),
        };
        let retry = matches!(&outcome, Err(Stop { retry: true, .. }));
        keeper.finish(retry).await;
        let report = outcome.map_err(|stop| stop.err);
        progress.report(end_state(&report, last.as_ref())).await;
        report
    }

    /// [`Pending::run`] without the end state; `last` keeps the latest step reported.
    async fn steps(
        self,
        keeper: &mut Keeper,
        progress: &Progress,
        last: &mut Option<HistoryImport>,
    ) -> Result<HistoryTransfer, Stop> {
        let step = async |last: &mut Option<HistoryImport>, state: HistoryImport| {
            *last = Some(state);
            progress.report(state).await;
        };
        let Self {
            mut push,
            aci,
            key,
            offered_at_ms,
            stage,
            ..
        } = self;
        let (cdn, cdn_key) = match stage {
            Stage::Offered => {
                step(last, HistoryImport::WaitingForPhone).await;
                tracing::info!("waiting for the phone to upload the history archive");
                let waited = Duration::from_millis(now_ms().saturating_sub(offered_at_ms));
                let until = Instant::now() + UPLOAD_WAIT.saturating_sub(waited);
                // Keep the offer as soon as the database opens, not only once the phone
                // has uploaded: quitting while the phone works must not lose it.
                let mut early = keeper.app_db.clone();
                let keep_early = async {
                    if let Some(db) = early
                        .wait_for(Option::is_some)
                        .await
                        .ok()
                        .and_then(|db| db.clone())
                    {
                        keeper.keep_offer(&db).await;
                    }
                    std::future::pending::<()>().await;
                };
                let offer = tokio::select! {
                    offer = wait_for_archive(&push, until) => offer?,
                    () = keep_early => unreachable!("keep_early never ends"),
                };
                match offer {
                    Offer::Archive { cdn, key } => {
                        keeper.keep_location(cdn, &key).await;
                        (Some(cdn), Some(key))
                    }
                    Offer::ContinueWithoutUpload => {
                        tracing::info!("the phone continued without uploading history");
                        return Ok(HistoryTransfer::ContinueWithoutUpload);
                    }
                    Offer::RelinkRequested => {
                        tracing::info!("the phone asked to link again");
                        return Ok(HistoryTransfer::RelinkRequested);
                    }
                    Offer::TimedOut => {
                        tracing::warn!("the phone did not upload the history archive in time");
                        return Ok(HistoryTransfer::TimedOut);
                    }
                }
            }
            Stage::Uploaded(cdn, cdn_key) => (Some(cdn), Some(cdn_key)),
            Stage::Downloaded => (None, None),
        };
        step(
            last,
            HistoryImport::Downloading {
                received_bytes: 0,
                total_bytes: None,
            },
        )
        .await;
        let source = match (cdn, cdn_key) {
            (Some(cdn), Some(cdn_key)) => {
                tracing::info!(cdn, "downloading the history archive");
                let fetched = async {
                    let (total, stream) = open_download(&mut push, cdn, cdn_key).await?;
                    let report = async |received_bytes: u64| {
                        let state = HistoryImport::Downloading {
                            received_bytes,
                            total_bytes: total,
                        };
                        step(&mut *last, state).await;
                    };
                    // Straight to disk when it can be kept, so a big archive never sits
                    // in memory; in memory only when the database isn't open.
                    match keeper.archive_partial().await {
                        Some(partial) => {
                            let copied = async {
                                let mut file =
                                    tokio::fs::File::create(&partial).await.map_err(|err| {
                                        BackendError::new(format!(
                                            "could not keep the history archive: {err}"
                                        ))
                                    })?;
                                let copied = copy_capped(stream, &mut file, total, report).await?;
                                // On disk before the database notes it as downloaded:
                                // after a power cut, a kept archive that lost its bytes
                                // would fail to decrypt, and the transfer would be
                                // given up for good instead of downloaded again.
                                file.sync_all().await.map_err(|err| {
                                    BackendError::new(format!(
                                        "could not keep the history archive: {err}"
                                    ))
                                })?;
                                Ok::<u64, BackendError>(copied)
                            };
                            if let Err(err) = copied.await {
                                let _ = tokio::fs::remove_file(&partial).await;
                                return Err(err);
                            }
                            keeper.archive_saved(&partial).await?;
                            Ok(Source::File(keeper.archive_path.clone()))
                        }
                        None => {
                            let mut bytes = Vec::new();
                            copy_capped(stream, &mut bytes, total, report).await?;
                            Ok(Source::Memory(Arc::new(bytes)))
                        }
                    }
                };
                tokio::time::timeout(DOWNLOAD_WAIT, fetched)
                    .await
                    .map_err(|_| {
                        BackendError::new("downloading the history archive took too long")
                    })??
            }
            _ => {
                tracing::info!("reading the history archive kept by an earlier run");
                Source::File(keeper.archive_path.clone())
            }
        };
        let keys = Arc::new(ArchiveKeys::derive(&key, &aci, None));
        drop(key);
        let encrypted_bytes = source.len().await.map_err(|err| {
            BackendError::new(format!("could not read the kept history archive: {err}"))
        })?;
        step(
            last,
            HistoryImport::Downloading {
                received_bytes: encrypted_bytes,
                total_bytes: Some(encrypted_bytes),
            },
        )
        .await;
        // Decrypting and counting a big archive is CPU work: keep it off the core.
        let (summary_source, summary_keys) = (source.clone(), Arc::clone(&keys));
        let mut summary = tokio::task::spawn_blocking(move || {
            archive::summarize(archive::decrypt(summary_source.open()?, &summary_keys)?)
        })
        .await
        .map_err(|_| BackendError::new("reading the history archive stopped unexpectedly"))?
        .map_err(|err| Stop {
            // The same bytes and key fail the same way next time.
            err: BackendError::new(format!("could not read the history archive: {err}")),
            retry: false,
        })?;
        summary.encrypted_bytes = encrypted_bytes;
        tracing::info!(
            bytes = summary.encrypted_bytes,
            chats = summary.chats,
            items = summary.items,
            "read the history archive"
        );
        // The core opens the new account's database right after linking; it is usually
        // open long before the phone has uploaded.
        let db = match tokio::time::timeout(APP_DB_WAIT, keeper.app_db.wait_for(Option::is_some))
            .await
        {
            Ok(Ok(db)) => db.clone(),
            _ => None,
        };
        let Some(db) = db else {
            tracing::warn!("the app database is not open: history read but not imported");
            return Ok(HistoryTransfer::Read(summary));
        };
        step(last, HistoryImport::Importing { messages: 0 }).await;
        // Decrypts and decompresses again as it imports: the plain archive is never held
        // whole, and a kept archive isn't read whole either.
        let compressed = source
            .open()
            .and_then(|opened| archive::decrypt(opened, &keys))
            .map_err(|err| {
                BackendError::new(format!("could not read the history archive: {err}"))
            })?;
        let report = import::import(compressed, aci, &db, None)
            .await
            .map_err(|err| BackendError::new(format!("could not import the history: {err}")))?;
        tracing::info!(
            chats = report.chats,
            inserted = report.messages_inserted,
            merged = report.messages_merged,
            edited = report.edited,
            "imported the history archive"
        );
        Ok(HistoryTransfer::Imported(summary, report))
    }
}

/// Where the encrypted archive is read from: the kept file, or memory when it couldn't be
/// kept (the app database isn't open, say).
#[derive(Clone)]
enum Source {
    File(PathBuf),
    Memory(Arc<Vec<u8>>),
}

impl Source {
    /// Its size in bytes.
    async fn len(&self) -> std::io::Result<u64> {
        match self {
            Self::File(path) => Ok(tokio::fs::metadata(path).await?.len()),
            Self::Memory(bytes) => Ok(u64::try_from(bytes.len()).unwrap_or(u64::MAX)),
        }
    }

    /// A reader from its start.
    fn open(&self) -> Result<SourceReader, ArchiveError> {
        Ok(match self {
            Self::File(path) => {
                SourceReader::File(std::fs::File::open(path).map_err(ArchiveError::Decompress)?)
            }
            Self::Memory(bytes) => {
                SourceReader::Memory(std::io::Cursor::new(Shared(Arc::clone(bytes))))
            }
        })
    }
}

/// Bytes in memory that readers share.
struct Shared(Arc<Vec<u8>>);

impl AsRef<[u8]> for Shared {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

/// A [`Source`] being read.
enum SourceReader {
    File(std::fs::File),
    Memory(std::io::Cursor<Shared>),
}

impl std::io::Read for SourceReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::File(file) => file.read(buf),
            Self::Memory(cursor) => cursor.read(buf),
        }
    }
}

impl std::io::Seek for SourceReader {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::File(file) => file.seek(pos),
            Self::Memory(cursor) => cursor.seek(pos),
        }
    }
}

/// Keeps a transfer in the account's app database, once it is open, until it ends.
/// Failing to keep it is logged and otherwise ignored: the transfer itself goes on, and
/// only a later resume is lost.
struct Keeper {
    app_db: watch::Receiver<Option<AppDb>>,
    key: Zeroizing<[u8; 32]>,
    offered_at_ms: u64,
    archive_path: PathBuf,
    /// The database holds this transfer.
    kept: bool,
}

impl Keeper {
    /// The app database if it is open, keeping the offer in it first if it isn't yet.
    async fn db(&mut self) -> Option<AppDb> {
        let db = self.app_db.borrow().clone()?;
        self.keep_offer(&db).await;
        self.kept.then_some(db)
    }

    async fn keep_offer(&mut self, db: &AppDb) {
        if self.kept {
            return;
        }
        match db.save_history_offer(&self.key, self.offered_at_ms).await {
            Ok(()) => self.kept = true,
            Err(err) => tracing::warn!(error = %err, "could not keep the history transfer"),
        }
    }

    async fn keep_location(&mut self, cdn: u32, cdn_key: &str) {
        if let Some(db) = self.db().await
            && let Err(err) = db.set_history_location(cdn, cdn_key).await
        {
            tracing::warn!(error = %err, "could not keep where the history archive is");
        }
    }

    /// Where to download the encrypted archive, next to the database, if it can be
    /// kept; `None` when the database isn't open.
    async fn archive_partial(&mut self) -> Option<PathBuf> {
        self.db().await?;
        Some(self.archive_path.with_extension("partial"))
    }

    /// Puts a fully downloaded archive in place and notes it in the database.
    ///
    /// # Errors
    ///
    /// If the file can't be moved into place; it is removed, and the transfer tries
    /// the download again next time.
    async fn archive_saved(&mut self, partial: &Path) -> Result<(), BackendError> {
        if let Err(err) = tokio::fs::rename(partial, &self.archive_path).await {
            let _ = tokio::fs::remove_file(partial).await;
            return Err(BackendError::new(format!(
                "could not keep the history archive: {err}"
            )));
        }
        let Some(db) = self.db().await else {
            return Ok(());
        };
        if let Err(err) = db.set_history_downloaded().await {
            tracing::warn!(error = %err, "could not note the kept history archive");
        }
        Ok(())
    }

    /// Counts a resumed run; a transfer past [`MAX_ATTEMPTS`] stops for good.
    async fn count_attempt(&mut self) -> Result<(), Stop> {
        let Some(db) = self.db().await else {
            return Ok(());
        };
        match db.count_history_attempt().await {
            Ok(attempts) if attempts > MAX_ATTEMPTS => Err(Stop {
                err: BackendError::new(format!(
                    "gave up on the history transfer after {MAX_ATTEMPTS} tries"
                )),
                retry: false,
            }),
            Ok(_) => Ok(()),
            Err(err) => Err(Stop::from(BackendError::new(format!(
                "could not read the kept history transfer: {err}"
            )))),
        }
    }

    /// Forgets the transfer unless it should be tried again.
    async fn finish(self, retry: bool) {
        if retry || !self.kept {
            return;
        }
        let Some(db) = self.app_db.borrow().clone() else {
            return;
        };
        if let Err(err) = db.clear_history().await {
            tracing::warn!(error = %err, "could not forget the finished history transfer");
        }
        match tokio::fs::remove_file(&self.archive_path).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => tracing::warn!(error = %err, "could not remove the history archive"),
        }
    }
}

/// Where a kept transfer picks up.
fn stage_for(location: Option<(u32, String)>, downloaded: bool, archive: &Path) -> Stage {
    match location {
        // A file that is gone (removed by hand, say) is downloaded again.
        Some(_) if downloaded && archive.is_file() => Stage::Downloaded,
        Some((cdn, cdn_key)) => Stage::Uploaded(cdn, cdn_key),
        None => Stage::Offered,
    }
}

/// The push service and ACI for `manager`'s account.
pub(crate) fn connect(manager: &Registered) -> Result<(PushService, Aci), BackendError> {
    let data = manager.registration_data();
    let phonenumber = (&data.phone_number)
        .try_into_e164()
        .map_err(|_| BackendError::new("the account's phone number is not valid"))?;
    let mut password = device_password(data)?;
    let credentials = ServiceCredentials {
        aci: Some(data.service_ids.aci),
        pni: Some(data.service_ids.pni),
        phonenumber,
        // Moved, not copied: libsignal-service keeps it in a plain `String` we cannot
        // wipe (#58), so at least there is only that one copy.
        password: Some(std::mem::take(&mut *password)),
        device_id: data.device_id.and_then(|id| id.try_into().ok()),
    };
    let push = PushService::new(data.signal_servers, Some(credentials), USER_AGENT);
    Ok((push, data.service_ids.aci()))
}

/// Now, in ms since the Unix epoch (0 if the clock is before it).
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// What the transfer-archive endpoint said.
#[derive(PartialEq, Eq)]
enum Offer {
    /// The archive is on this CDN, under this key.
    Archive {
        cdn: u32,
        key: String,
    },
    ContinueWithoutUpload,
    RelinkRequested,
    TimedOut,
}

impl std::fmt::Debug for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The CDN key reaches the (encrypted) archive: keep it out of logs.
        match self {
            Self::Archive { cdn, .. } => write!(f, "Archive {{ cdn: {cdn}, .. }}"),
            Self::ContinueWithoutUpload => f.write_str("ContinueWithoutUpload"),
            Self::RelinkRequested => f.write_str("RelinkRequested"),
            Self::TimedOut => f.write_str("TimedOut"),
        }
    }
}

/// The endpoint's JSON: `{cdn, key}` or `{error}`.
#[derive(serde::Deserialize)]
struct ArchiveResponse {
    cdn: Option<u32>,
    key: Option<String>,
    error: Option<String>,
}

/// Reads a `200` answer from the transfer-archive endpoint.
fn parse_offer(body: &[u8]) -> Result<Offer, BackendError> {
    let response: ArchiveResponse = serde_json::from_slice(body).map_err(|_| {
        BackendError::new("the server's transfer archive answer is not the expected JSON")
    })?;
    match (response.error.as_deref(), response.cdn, response.key) {
        (Some("RELINK_REQUESTED"), _, _) => Ok(Offer::RelinkRequested),
        (Some("CONTINUE_WITHOUT_UPLOAD"), _, _) => Ok(Offer::ContinueWithoutUpload),
        (Some(other), _, _) => Err(BackendError::new(format!(
            "the phone reported a transfer error Lunfa does not know: {}",
            other.chars().take(40).collect::<String>()
        ))),
        (None, Some(cdn), Some(key)) if !key.is_empty() => Ok(Offer::Archive { cdn, key }),
        (None, _, _) => Err(BackendError::new(
            "the server's transfer archive answer has no CDN location",
        )),
    }
}

/// Long-polls `GET /v1/devices/transfer_archive` until the phone answers or `until`.
async fn wait_for_archive(push: &PushService, until: Instant) -> Result<Offer, BackendError> {
    let failed = |err: &dyn std::fmt::Display| {
        BackendError::new(format!("asking for the history archive failed: {err}"))
    };
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Offer::TimedOut);
        }
        let secs = left.as_secs().clamp(1, POLL_SECS);
        let started = Instant::now();
        let request = push
            .request(
                Method::GET,
                Endpoint::service(format!("/v1/devices/transfer_archive?timeout={secs}")),
                HttpAuthOverride::NoOverride,
            )
            .map_err(|err| failed(&err))?
            .timeout(Duration::from_secs(secs) + POLL_LEEWAY);
        let status = match request.send().await {
            Ok(response) if response.status() == StatusCode::OK => {
                let body = response.bytes().await.map_err(|err| failed(&err))?;
                return parse_offer(&body);
            }
            Ok(response) => response.status(),
            // The server held the poll longer than promised: ask again.
            Err(err) if err.is_timeout() => StatusCode::NO_CONTENT,
            Err(err) => return Err(failed(&err)),
        };
        if status != StatusCode::NO_CONTENT {
            return Err(BackendError::new(format!(
                "asking for the history archive failed: HTTP {status}"
            )));
        }
        if started.elapsed() < POLL_FAST {
            tokio::time::sleep(POLL_PAUSE).await;
        }
    }
}

/// This device's password, read from presage's registration data.
///
/// presage keeps the password crate-private but serialises it with the registration
/// data (its store saves it the same way), so read it from there. The serialised form
/// also holds the profile key and the phone number, so it goes into one buffer that is
/// sized up front (growing would leave unwiped copies behind) and wiped on drop, and
/// only the `password` field is parsed out of it. A presage patch could expose the
/// credentials instead (`research/link-and-sync.md`).
///
/// # Errors
///
/// If the data does not serialise or has no `password` string.
fn device_password(data: &impl serde::Serialize) -> Result<Zeroizing<String>, BackendError> {
    #[derive(serde::Deserialize)]
    struct Credentials {
        password: String,
    }

    let unreadable = || BackendError::new("could not read this device's credentials");
    let json = serialise_wiped(data).map_err(|_| unreadable())?;
    let Credentials { password } = serde_json::from_slice(&json).map_err(|_| unreadable())?;
    Ok(Zeroizing::new(password))
}

/// Serialises `value` as JSON into a buffer that is wiped on drop and never reallocates.
fn serialise_wiped(value: &impl serde::Serialize) -> serde_json::Result<Zeroizing<Vec<u8>>> {
    /// Counts the bytes written, so the real buffer can be sized exactly.
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut count = Count(0);
    serde_json::to_writer(&mut count, value)?;
    let mut json = Zeroizing::new(Vec::with_capacity(count.0));
    serde_json::to_writer(&mut *json, value)?;
    Ok(json)
}

/// How often, in bytes received, a download reports its progress.
const PROGRESS_EVERY: u64 = 1 << 20;

/// What a download read or write failed with.
fn download_failed(err: &dyn std::fmt::Display) -> BackendError {
    BackendError::new(format!("downloading the history archive failed: {err}"))
}

fn archive_too_large() -> BackendError {
    BackendError::new(format!(
        "the history archive is larger than {} MiB",
        MAX_ARCHIVE_BYTES >> 20
    ))
}

/// Starts downloading the archive from the transit CDN: its size, if the CDN says, and
/// its bytes as they arrive.
async fn open_download(
    push: &mut PushService,
    cdn: u32,
    key: String,
) -> Result<(Option<u64>, impl futures::AsyncRead + Unpin), BackendError> {
    let pointer = AttachmentPointer {
        cdn_number: Some(cdn),
        attachment_identifier: Some(AttachmentIdentifier::CdnKey(key)),
        ..AttachmentPointer::default()
    };
    let download = push
        .get_attachment(&pointer)
        .await
        .map_err(|err| download_failed(&err))?;
    Ok((download.content_length, download.stream))
}

/// Copies a download into `to` a piece at a time, at most [`MAX_ARCHIVE_BYTES`],
/// reporting the bytes received every [`PROGRESS_EVERY`] and at the end. Returns how
/// many it copied.
async fn copy_capped<W>(
    mut from: impl futures::AsyncRead + Unpin,
    to: &mut W,
    total: Option<u64>,
    mut progress: impl AsyncFnMut(u64),
) -> Result<u64, BackendError>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt as _;
    if total.is_some_and(|len| len > MAX_ARCHIVE_BYTES) {
        return Err(archive_too_large());
    }
    let mut buf = vec![0_u8; 64 << 10];
    let (mut received, mut reported) = (0_u64, 0_u64);
    loop {
        let read = from
            .read(&mut buf)
            .await
            .map_err(|err| download_failed(&err))?;
        if read == 0 {
            break;
        }
        received = received.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        if received > MAX_ARCHIVE_BYTES {
            return Err(archive_too_large());
        }
        let chunk = buf.get(..read).unwrap_or_default();
        to.write_all(chunk)
            .await
            .map_err(|err| download_failed(&err))?;
        if received - reported >= PROGRESS_EVERY {
            reported = received;
            progress(received).await;
        }
    }
    to.flush().await.map_err(|err| download_failed(&err))?;
    if reported != received {
        progress(received).await;
    }
    Ok(received)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "sgnl://linkdevice?uuid=abc-123&pub_key=BQ%2Bx%2Fy%3D%3D";

    fn summary() -> ArchiveSummary {
        ArchiveSummary::default()
    }

    #[test]
    fn each_ending_maps_to_one_end_state() {
        use HistoryImportFailure as F;
        let mut report = ImportReport {
            chats: 3,
            messages_inserted: 10,
            messages_merged: 2,
            ..ImportReport::default()
        };
        report.skipped.insert("sms", 4);
        report.skipped.insert("view_once", 1);
        let cases: [(HistoryReport, HistoryImport); 6] = [
            (
                Ok(HistoryTransfer::Imported(summary(), report)),
                HistoryImport::Done {
                    chats: 3,
                    messages: 12,
                    skipped: 5,
                },
            ),
            (
                Ok(HistoryTransfer::Read(summary())),
                HistoryImport::Failed {
                    reason: F::NotSaved,
                },
            ),
            (Ok(HistoryTransfer::NotOffered), HistoryImport::NoHistory),
            (
                Ok(HistoryTransfer::ContinueWithoutUpload),
                HistoryImport::NoHistory,
            ),
            (
                Ok(HistoryTransfer::RelinkRequested),
                HistoryImport::Failed {
                    reason: F::PhoneRelinked,
                },
            ),
            (
                Ok(HistoryTransfer::TimedOut),
                HistoryImport::Failed {
                    reason: F::PhoneTimedOut,
                },
            ),
        ];
        for (ended, want) in cases {
            assert_eq!(end_state(&ended, None), want, "{ended:?}");
        }
    }

    #[test]
    fn an_error_is_blamed_on_the_step_it_happened_in() {
        use HistoryImportFailure as F;
        let err: HistoryReport = Err(BackendError::new("boom"));
        let blame = |last: Option<HistoryImport>| match end_state(&err, last.as_ref()) {
            HistoryImport::Failed { reason } => reason,
            other => panic!("{other:?}"),
        };
        assert_eq!(blame(None), F::Download);
        assert_eq!(blame(Some(HistoryImport::WaitingForPhone)), F::Download);
        let downloading = |total_bytes| HistoryImport::Downloading {
            received_bytes: 0,
            total_bytes,
        };
        assert_eq!(blame(Some(downloading(None))), F::Download);
        // Downloaded: decrypting or reading failed.
        assert_eq!(blame(Some(downloading(Some(5)))), F::Archive);
        assert_eq!(
            blame(Some(HistoryImport::Importing { messages: 0 })),
            F::Archive
        );
    }

    #[test]
    fn progress_goes_out_as_updates_for_its_account() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        let account = AccountId::try_from("acc-1").unwrap();
        let progress = Progress::new(tx, account.clone());
        rt.block_on(progress.report(HistoryImport::WaitingForPhone));
        assert_eq!(
            rx.try_recv().unwrap(),
            Update::HistoryImport {
                account,
                progress: HistoryImport::WaitingForPhone,
            }
        );
    }

    #[test]
    fn the_link_url_asks_for_history_and_keeps_its_fields() {
        let url = offer_history(&Url::parse(LINK).unwrap());
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            vec![
                ("uuid".to_owned(), "abc-123".to_owned()),
                ("pub_key".to_owned(), "BQ+x/y==".to_owned()),
                ("capabilities".to_owned(), "backup5".to_owned()),
            ]
        );
        assert_eq!(url.scheme(), "sgnl");
        assert_eq!(url.host_str(), Some("linkdevice"));
    }

    #[test]
    fn existing_capabilities_are_kept_and_backup5_is_added_once() {
        let url = Url::parse(&format!("{LINK}&capabilities=nopni%2Cnopni2")).unwrap();
        let once = offer_history(&url);
        let twice = offer_history(&once);
        for url in [&once, &twice] {
            let capabilities: Vec<String> = url
                .query_pairs()
                .filter(|(name, _)| name == "capabilities")
                .map(|(_, value)| value.into_owned())
                .collect();
            assert_eq!(capabilities, vec!["nopni,nopni2,backup5".to_owned()]);
        }
    }

    #[test]
    fn the_endpoints_answers_are_read() {
        assert_eq!(
            parse_offer(br#"{"cdn":3,"key":"abcDEF_123"}"#).unwrap(),
            Offer::Archive {
                cdn: 3,
                key: "abcDEF_123".to_owned()
            }
        );
        assert_eq!(
            parse_offer(br#"{"error":"RELINK_REQUESTED"}"#).unwrap(),
            Offer::RelinkRequested
        );
        assert_eq!(
            parse_offer(br#"{"error":"CONTINUE_WITHOUT_UPLOAD"}"#).unwrap(),
            Offer::ContinueWithoutUpload
        );
        // Unknown fields from a newer server are ignored.
        assert_eq!(
            parse_offer(br#"{"cdn":2,"key":"k","extra":true}"#).unwrap(),
            Offer::Archive {
                cdn: 2,
                key: "k".to_owned()
            }
        );
    }

    #[test]
    fn bad_answers_are_errors() {
        for body in [
            &br#"{"error":"SOMETHING_NEW"}"#[..],
            br#"{"cdn":3}"#,
            br#"{"cdn":3,"key":""}"#,
            br#"{}"#,
            b"",
            b"not json",
        ] {
            assert!(
                parse_offer(body).is_err(),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn the_cdn_key_is_not_printed() {
        let offer = Offer::Archive {
            cdn: 3,
            key: "secret-cdn-key".to_owned(),
        };
        assert_eq!(format!("{offer:?}"), "Archive { cdn: 3, .. }");
    }

    /// presage's real `RegistrationData`, from fake values. Deserialised because its
    /// password field is crate-private; a presage bump that renames it fails here.
    fn registration_data(password: &str) -> presage::manager::RegistrationData {
        use presage::libsignal_service::prelude::phonenumber;

        let phone_number = phonenumber::parse(None, "+15555550100").unwrap();
        // From text, not `from_value`: presage's profile key reads a borrowed string.
        let json = serde_json::json!({
            "signal_servers": "Staging",
            "device_name": "lunfa test",
            "phone_number": phone_number,
            "uuid": "00000000-0000-4000-8000-000000000001",
            "pni": "00000000-0000-4000-8000-000000000002",
            "password": password,
            "device_id": 2,
            "registration_id": 1234,
            "profile_key": "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=",
        });
        serde_json::from_str(&json.to_string()).unwrap()
    }

    #[test]
    fn the_device_password_is_read_from_presage_registration_data() {
        let data = registration_data("not-a-real-password");
        let password = device_password(&data).unwrap();
        assert_eq!(password.as_str(), "not-a-real-password");
    }

    #[test]
    fn data_without_a_password_is_an_error_that_shows_no_data() {
        let err = device_password(&serde_json::json!({ "profile_key": "c2VjcmV0" })).unwrap_err();
        assert_eq!(err.to_string(), "could not read this device's credentials");
        let err = device_password(&serde_json::json!({ "password": 7 })).unwrap_err();
        assert_eq!(err.to_string(), "could not read this device's credentials");
    }

    #[test]
    fn the_serialised_registration_data_never_reallocates() {
        // Growing the buffer would free a partial copy without wiping it.
        let data = registration_data("not-a-real-password");
        let json = serialise_wiped(&data).unwrap();
        assert_eq!(json.capacity(), json.len());
        assert_eq!(&json[..], serde_json::to_vec(&data).unwrap());
    }

    async fn keeper_for(
        dir: &tempfile::TempDir,
        open: bool,
    ) -> (Keeper, watch::Sender<Option<AppDb>>) {
        let db = if open {
            Some(
                AppDb::open(
                    &dir.path().join(lunfa_core::db::APP_DB_FILE),
                    &lunfa_core::db::DbKey::from_bytes([4; 32]),
                )
                .await
                .unwrap(),
            )
        } else {
            None
        };
        let (tx, rx) = watch::channel(db);
        let keeper = Keeper {
            app_db: rx,
            key: Zeroizing::new([8; 32]),
            offered_at_ms: 1_000,
            archive_path: dir.path().join(ARCHIVE_FILE),
            kept: false,
        };
        (keeper, tx)
    }

    async fn close(tx: watch::Sender<Option<AppDb>>) {
        if let Some(db) = tx.send_replace(None) {
            db.close().await;
        }
    }

    /// Downloads `bytes` the way [`HistoryTransfer::steps`] does.
    async fn keep_archive(keeper: &mut Keeper, bytes: &[u8]) {
        let Some(partial) = keeper.archive_partial().await else {
            return;
        };
        let mut file = tokio::fs::File::create(&partial).await.unwrap();
        copy_capped(bytes, &mut file, None, async |_| {})
            .await
            .unwrap();
        keeper.archive_saved(&partial).await.unwrap();
    }

    #[tokio::test]
    async fn a_download_is_copied_in_pieces_and_reports_its_progress() {
        let bytes = vec![7_u8; usize::try_from(PROGRESS_EVERY * 2 + 5).unwrap()];
        let mut to = Vec::new();
        let mut seen = Vec::new();
        let copied = copy_capped(&bytes[..], &mut to, Some(9), async |n| seen.push(n))
            .await
            .unwrap();
        assert_eq!(copied, PROGRESS_EVERY * 2 + 5);
        assert_eq!(to, bytes);
        assert_eq!(
            seen,
            [PROGRESS_EVERY, PROGRESS_EVERY * 2, PROGRESS_EVERY * 2 + 5]
        );
    }

    #[tokio::test]
    async fn a_download_larger_than_the_cap_stops_before_reading() {
        let mut to = Vec::new();
        let err = copy_capped(
            &b"x"[..],
            &mut to,
            Some(MAX_ARCHIVE_BYTES + 1),
            async |_| {},
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("larger than"), "{err}");
        assert!(to.is_empty());
    }

    #[tokio::test]
    async fn a_transfer_is_kept_step_by_step_and_forgotten_once_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (mut keeper, tx) = keeper_for(&dir, true).await;
        let db = tx.borrow().clone().unwrap();

        keeper.keep_location(2, "cdn-key").await;
        let kept = db.pending_history().await.unwrap().unwrap();
        assert_eq!(*kept.key, [8; 32]);
        assert_eq!(kept.offered_at_ms, 1_000);
        assert_eq!(kept.location, Some((2, "cdn-key".to_owned())));

        keep_archive(&mut keeper, b"encrypted bytes").await;
        assert!(db.pending_history().await.unwrap().unwrap().downloaded);
        assert_eq!(
            std::fs::read(dir.path().join(ARCHIVE_FILE)).unwrap(),
            b"encrypted bytes"
        );
        assert!(
            !dir.path()
                .join(ARCHIVE_FILE)
                .with_extension("partial")
                .exists()
        );

        keeper.finish(false).await;
        assert!(db.pending_history().await.unwrap().is_none());
        assert!(!dir.path().join(ARCHIVE_FILE).exists());
        drop(db);
        close(tx).await;
    }

    #[tokio::test]
    async fn a_transfer_that_can_retry_stays_until_it_runs_out_of_tries() {
        let dir = tempfile::tempdir().unwrap();
        let (mut keeper, tx) = keeper_for(&dir, true).await;
        let db = tx.borrow().clone().unwrap();
        keeper.keep_location(2, "cdn-key").await;
        keep_archive(&mut keeper, b"x").await;
        keeper.finish(true).await;
        assert!(db.pending_history().await.unwrap().is_some());
        assert!(dir.path().join(ARCHIVE_FILE).exists());

        // The next runs resume it, until MAX_ATTEMPTS.
        for _ in 0..MAX_ATTEMPTS {
            let (mut keeper, _) = keeper_for(&dir, false).await;
            keeper.app_db = tx.subscribe();
            keeper.kept = true;
            assert!(keeper.count_attempt().await.is_ok());
        }
        let (mut keeper, _) = keeper_for(&dir, false).await;
        keeper.app_db = tx.subscribe();
        keeper.kept = true;
        let stop = keeper.count_attempt().await.err().unwrap();
        assert!(!stop.retry);
        keeper.finish(stop.retry).await;
        assert!(db.pending_history().await.unwrap().is_none());
        assert!(!dir.path().join(ARCHIVE_FILE).exists());
        drop(db);
        close(tx).await;
    }

    #[tokio::test]
    async fn without_an_open_database_nothing_is_kept_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (mut keeper, tx) = keeper_for(&dir, false).await;
        keeper.keep_location(2, "cdn-key").await;
        keep_archive(&mut keeper, b"encrypted bytes").await;
        assert!(!dir.path().join(ARCHIVE_FILE).exists());
        assert!(!keeper.kept);
        keeper.finish(false).await;
        close(tx).await;
    }

    #[test]
    fn a_kept_transfer_resumes_at_its_furthest_step() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(ARCHIVE_FILE);
        let at = |location: Option<(u32, String)>, downloaded| match stage_for(
            location, downloaded, &file,
        ) {
            Stage::Offered => "offered",
            Stage::Uploaded(..) => "uploaded",
            Stage::Downloaded => "downloaded",
        };
        let here = || Some((1, "k".to_owned()));
        assert_eq!(at(None, false), "offered");
        assert_eq!(at(here(), false), "uploaded");
        // The file went missing: download again.
        assert_eq!(at(here(), true), "uploaded");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(at(here(), true), "downloaded");
    }
}
