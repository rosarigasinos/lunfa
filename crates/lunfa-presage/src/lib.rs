//! Lunfa's Signal backend: [`lunfa_core::Backend`] on [presage].
//!
//! This is the only crate that knows presage (`cargo xtask layers` enforces it). The
//! core drives a [`PresageBackend`] on its own thread inside a tokio `LocalSet`, because
//! presage's futures are `!Send`; faro does the same (`crates/faro-presage`, its D30/D39).
//!
//! Receiving starts by itself once an account is linked: the first time the core asks
//! for an update ([`Backend::next_update`]), a task on the core's `LocalSet` opens the
//! connection and keeps it open (`src/receive.rs`). Text messages come out as
//! [`Update::MessageAdded`] plus [`Update::ChatUpdated`]; chat ids are described in
//! `src/convert.rs`.
//!
//! Where things are: `src/accounts.rs` (slots, stores, linking), `src/live.rs` (loaded
//! accounts and their receive loops), `src/timeline.rs` (chat list and messages),
//! `src/send.rs`, `src/mark_read.rs`, `src/attachments.rs` (attachments' bytes),
//! `src/tasks.rs` (history transfer and app database mirror tasks). This file holds
//! [`PresageBackend`] and its [`Backend`] impl, which hands each command to those files.
//!
//! M0 scope, and what is not done yet:
//! - Several accounts per server (#27), one directory each (`acc-1`, `acc-2`, …): each
//!   has its own presage store, read marks, app database and receive loop, and they all
//!   push into one update queue, each update naming its account.
//! - Out: text only. In: texts with their quotes and mentions, stickers (emoji only), story
//!   replies and group changes (#32). Sending to groups, delivery receipts, reactions,
//!   edits, deletes and attachments come later.
//! - Attachments of messages in the app database (Link & Sync history, #166) load on
//!   demand from Signal's CDN (`src/attachments.rs`), decrypted in memory only.
//! - Read state: Lunfa keeps a read mark per chat in its own small file
//!   (`src/marks.rs`) until the app database lands (M1). Marking a chat read tells our
//!   other devices, and sends read receipts if the account's Signal setting allows them;
//!   our devices' read syncs move the marks too.
//! - The account store is encrypted with SQLCipher, with a key derived from the
//!   account's app database key (`src/store_file.rs`, #28). A store is plain for the run
//!   it was linked in (its key is made right after) and is encrypted at the next start;
//!   stores made before 23/12/2026 are encrypted the same way. Until Nico says
//!   otherwise, [`PresageBackend::link_device`] still refuses production servers.
//! - presage sends its own user agent (`presage-rs-<version>`); Lunfa's own needs a
//!   patch (`SPEC.md`, D2).
//! - Link & Sync (`src/transfer.rs`, `src/archive.rs`): with
//!   [`PresageBackend::with_history_transfer`], linking asks the phone for message
//!   history, then downloads and decrypts the archive and imports it into the account's
//!   app database (D5).

mod accounts;
mod archive;
mod attachments;
mod backup;
mod calls;
mod changes;
mod contacts;
mod convert;
mod delivery_issue;
mod expire;
mod groups;
mod history;
mod identity;
mod import;
mod live;
mod mark_read;
mod marks;
mod media_key;
mod mirror;
mod mutes;
mod outbox;
mod phones;
mod receipts;
mod receive;
mod relink;
mod requests;
mod send;
mod send_files;
mod settings_sync;
mod store_file;
mod tasks;
mod timeline;
mod timers;
mod transfer;
mod typing;
mod video_stream;
mod view_once;
mod wake;

pub use accounts::{ACCOUNT_SLOT, MAX_ACCOUNTS, STORE_FILE};
pub use archive::{ArchiveError, ArchiveSummary};
pub use import::ImportReport;
pub use marks::MARKS_FILE;
pub use tasks::BACKFILL_MARKER;

/// When this process first made a backend, in Unix milliseconds: sends from before it
/// belong to an earlier run.
pub(crate) fn started_ms() -> u64 {
    static STARTED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *STARTED.get_or_init(|| now_ms().unwrap_or(0))
}
pub use transfer::{HistoryReport, HistoryTransfer};

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use lunfa_core::db::AppDb;
use lunfa_core::{
    AccountId, AccountSummary, AttachmentBytes, AttachmentId, AttachmentVariant, Backend,
    BackendError, CatchUp, ChatId, ChatSummary, ConnectionState, Message, MessageId, MessagePage,
    NewerPage, Server, Update,
};
use presage::Manager;
use presage_store_sqlite::SqliteStore;
use tokio::sync::{Mutex, mpsc, watch};

use crate::accounts::slot_number;
use crate::live::{Handle, Live};
use crate::tasks::Transfer;

/// A linked account's presage manager.
type Registered = Manager<SqliteStore, presage::manager::Registered>;

/// How many updates may wait for the core before the receive loop waits.
const UPDATE_QUEUE: usize = 1024;

// Only here for its vendored-OpenSSL feature on Windows (see Cargo.toml).
#[cfg(windows)]
use libsqlite3_sys as _;

/// The presage backend for one Signal server.
///
/// Must be driven inside a tokio `LocalSet` (as the core does): receiving runs as a
/// local task.
#[derive(Debug)]
pub struct PresageBackend {
    server: Server,
    server_dir: PathBuf,
    /// Each linked account, once loaded; its receive loop runs while it is here.
    live: RefCell<HashMap<AccountId, Live>>,
    /// Whether every linked account has been loaded and is receiving.
    all_started: std::cell::Cell<bool>,
    /// Linked accounts that could not load when the rest did (an encrypted store whose
    /// key the core hasn't handed over: its app database didn't open). Tried again once
    /// the key comes ([`PresageBackend::start_all`]).
    not_started: RefCell<HashSet<AccountId>>,
    /// The receive loop's end of the update queue (cloned into each loop).
    updates_tx: mpsc::Sender<Update>,
    /// The core's end. A tokio mutex, so [`Backend::next_update`] stays cancellation
    /// safe: dropping a waiting `recv` loses nothing.
    updates_rx: Mutex<mpsc::Receiver<Update>>,
    /// Where to report a Link & Sync transfer; `None` means linking does not ask for
    /// history.
    history: Option<std::sync::mpsc::Sender<HistoryReport>>,
    /// Running history transfers, stopped if the backend goes away first.
    transfers: RefCell<Vec<Transfer>>,
    /// Accounts whose history transfer this run started, or whose app database was
    /// checked for one to resume ([`Self::resume_transfer`]).
    history_checked: RefCell<HashSet<AccountId>>,
    /// Each account's app database, once the core opens it ([`Backend::attach_app_db`]).
    /// Watches, so a transfer that started first can wait for it.
    app_dbs: RefCell<HashMap<AccountId, watch::Sender<Option<AppDb>>>>,
    /// Each account's presage store key, once the core has read it
    /// ([`Backend::attach_store_key`]); until then an encrypted store can't open.
    store_keys: RefCell<HashMap<AccountId, std::sync::Arc<lunfa_core::db::DbKey>>>,
    /// Accounts linked in this run. Their stores stay plain until the next start: the
    /// link's manager and history transfer may still hold them open.
    linked_this_run: RefCell<HashSet<AccountId>>,
    /// The slot a link is filling now, so a cancelled one can be cleaned up (#213).
    linking_now: RefCell<Option<accounts::Linking>>,
    /// When we last told each chat we were typing ([`typing`]).
    typing_sent: typing::TypingSent,
    /// Per account, keeps the app database in step ([`mirror`]) once it and the account
    /// are both open: a task that copies presage's store, then saves each update queued
    /// here. Stopped if the backend goes away first.
    mirrors: RefCell<HashMap<AccountId, (mpsc::UnboundedSender<mirror::Job>, Transfer)>>,
    /// Per account, the mirror's end of the receive loop's side queue, until the mirror
    /// starts.
    sides: RefCell<HashMap<AccountId, mpsc::Receiver<mirror::Side>>>,
    /// Attachments already fetched this run, decrypted, in memory only.
    attachment_cache: RefCell<attachments::Cache>,
    /// Backup imports (#45), one per account at most; stopped if the backend goes away
    /// first.
    backup_imports: RefCell<HashMap<AccountId, tasks::BackupTask>>,
    /// Backups being made (#45), one per account at most; stopped if the backend goes
    /// away first.
    backup_creates: RefCell<HashMap<AccountId, Transfer>>,
    /// Texts kept as they were asked for, waiting their turn to go (crate::outbox).
    held: RefCell<Vec<outbox::Held>>,
    /// The last time a text of ours was stamped with: each gets a later one, so two sent
    /// in the same millisecond don't share an id.
    last_stamp: std::cell::Cell<u64>,
}

impl PresageBackend {
    /// The account slots left by a link that stopped without cleaning up (Lunfa quit
    /// halfway, or a failed link's files could not be removed): not accounts, and the
    /// next link reuses them. `--diagnose` says so instead of checking their keys and
    /// stores. Told by the files only: a marker left by a link that had just finished
    /// counts too, until the next start opens the store and clears it.
    #[must_use]
    pub fn unfinished_links(&self) -> Vec<AccountId> {
        self.slots()
            .unwrap_or_default()
            .into_iter()
            .filter(|account| {
                // A slot that holds an app database had an account: its key is checked,
                // store or not (the keyring may have been switched under it).
                self.linking_marker(account).exists()
                    || (!self.store_path(account).exists()
                        && !lunfa_core::storage::account_dir(&self.server_dir, account)
                            .join(lunfa_core::db::APP_DB_FILE)
                            .exists())
            })
            .collect()
    }

    /// A backend for `server` keeping its data in `server_dir`, which must come from
    /// [`lunfa_core::storage::open_server_dir`] for the same server. Touches nothing until
    /// a command needs it.
    #[must_use]
    pub fn new(server: Server, server_dir: PathBuf) -> Self {
        let _ = started_ms();
        let (updates_tx, updates_rx) = mpsc::channel(UPDATE_QUEUE);
        Self {
            server,
            server_dir,
            live: RefCell::new(HashMap::new()),
            all_started: std::cell::Cell::new(false),
            not_started: RefCell::new(HashSet::new()),
            updates_tx,
            updates_rx: Mutex::new(updates_rx),
            history: None,
            transfers: RefCell::new(Vec::new()),
            history_checked: RefCell::new(HashSet::new()),
            app_dbs: RefCell::new(HashMap::new()),
            store_keys: RefCell::new(HashMap::new()),
            linked_this_run: RefCell::new(HashSet::new()),
            linking_now: RefCell::new(None),
            typing_sent: RefCell::default(),
            mirrors: RefCell::new(HashMap::new()),
            sides: RefCell::new(HashMap::new()),
            attachment_cache: RefCell::new(attachments::Cache::default()),
            backup_imports: RefCell::new(HashMap::new()),
            backup_creates: RefCell::new(HashMap::new()),
            held: RefCell::new(Vec::new()),
            last_stamp: std::cell::Cell::new(0),
        }
    }

    /// Makes [`Backend::link_device`] ask the phone for message history (Link & Sync).
    ///
    /// Once linked, the backend waits for the phone's archive, downloads it, decrypts
    /// it and imports it into the account's app database on the core's `LocalSet`, then
    /// sends one [`HistoryReport`] to `report`: counts only. The account is linked
    /// whatever the transfer's outcome. Keep the core running until the report
    /// arrives: stopping it stops the transfer.
    #[must_use]
    pub fn with_history_transfer(mut self, report: std::sync::mpsc::Sender<HistoryReport>) -> Self {
        self.history = Some(report);
        self
    }
}

impl Backend for PresageBackend {
    fn name(&self) -> &'static str {
        "presage"
    }

    fn server(&self) -> Option<Server> {
        Some(self.server)
    }

    async fn accounts(&self) -> Result<Vec<AccountSummary>, BackendError> {
        Box::pin(self.list_accounts()).await
    }

    async fn link_slot(&self) -> Option<AccountId> {
        if self.server == Server::Production {
            return None;
        }
        Box::pin(self.free_slot()).await.ok()
    }

    async fn link_device(
        &self,
        device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        Box::pin(self.link(device_name, history, on_url)).await
    }

    fn production_link(&self) -> Option<bool> {
        self.production_link_on()
    }

    async fn set_production_link(&self, on: bool) -> Result<(), BackendError> {
        self.set_production_link_on(on)
    }

    async fn relink_device(
        &self,
        account: &AccountId,
        device_name: &str,
        history: bool,
        on_url: &mut dyn FnMut(String),
    ) -> Result<AccountSummary, BackendError> {
        Box::pin(self.relink(account, device_name, history, on_url)).await
    }

    async fn link_abandoned(&self) -> Option<AccountSummary> {
        Box::pin(self.forget_link()).await
    }

    async fn chats(&self, account: &AccountId) -> Result<Vec<ChatSummary>, BackendError> {
        Box::pin(self.chat_list(account)).await
    }

    async fn messages(
        &self,
        account: &AccountId,
        chat: &ChatId,
        before: Option<&MessageId>,
        limit: u32,
    ) -> Result<MessagePage, BackendError> {
        Box::pin(self.message_page(account, chat, before, limit)).await
    }

    async fn messages_from(
        &self,
        account: &AccountId,
        chat: &ChatId,
        from: &MessageId,
        limit: u32,
    ) -> Result<NewerPage, BackendError> {
        Box::pin(self.message_page_from(account, chat, from, limit)).await
    }

    async fn hold_text(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
        mentions: &[lunfa_core::OutgoingMention],
    ) {
        Box::pin(self.hold(account, chat, text, quote, mentions)).await;
    }

    async fn hold_files(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        files: &[lunfa_core::HeldFile],
        quote: Option<&MessageId>,
    ) {
        Box::pin(PresageBackend::hold_files(
            self, account, chat, text, files, quote,
        ))
        .await;
    }

    async fn unhold_files(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
    ) {
        Box::pin(PresageBackend::unhold_files(
            self, account, chat, text, quote,
        ))
        .await;
    }

    async fn send_text(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
    ) -> Result<Message, BackendError> {
        Box::pin(self.send(account, chat, text, &[])).await
    }

    async fn send_reply(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: &MessageId,
    ) -> Result<Message, BackendError> {
        Box::pin(PresageBackend::send_reply(
            self,
            account,
            chat,
            text,
            quote,
            &[],
        ))
        .await
    }

    async fn group_members(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<Vec<lunfa_core::GroupMember>, BackendError> {
        Box::pin(self.list_group_members(account, chat)).await
    }

    async fn contacts(
        &self,
        account: &AccountId,
    ) -> Result<Vec<lunfa_core::Contact>, BackendError> {
        Box::pin(self.contact_list(account)).await
    }

    async fn open_direct_chat(
        &self,
        account: &AccountId,
        recipient: &ChatId,
    ) -> Result<ChatSummary, BackendError> {
        Box::pin(self.open_chat(account, recipient)).await
    }

    async fn send_with_mentions(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        quote: Option<&MessageId>,
        mentions: &[lunfa_core::OutgoingMention],
    ) -> Result<Message, BackendError> {
        match quote {
            Some(quote) => {
                Box::pin(PresageBackend::send_reply(
                    self, account, chat, text, quote, mentions,
                ))
                .await
            }
            None => Box::pin(self.send(account, chat, text, mentions)).await,
        }
    }

    async fn send_files(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: &str,
        files: Vec<lunfa_core::OutgoingFile>,
        quote: Option<&MessageId>,
    ) -> Result<Message, BackendError> {
        Box::pin(PresageBackend::send_files(
            self, account, chat, text, files, quote, false,
        ))
        .await
    }

    async fn send_view_once(
        &self,
        account: &AccountId,
        chat: &ChatId,
        file: lunfa_core::OutgoingFile,
        quote: Option<&MessageId>,
    ) -> Result<Message, BackendError> {
        Box::pin(PresageBackend::send_files(
            self,
            account,
            chat,
            "",
            vec![file],
            quote,
            true,
        ))
        .await
    }

    async fn open_view_once(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
    ) -> Result<AttachmentBytes, BackendError> {
        Box::pin(PresageBackend::open_view_once(self, account, chat, message)).await
    }

    async fn react(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        emoji: &str,
        remove: bool,
    ) -> Result<Message, BackendError> {
        Box::pin(self.send_reaction(account, chat, message, emoji, remove)).await
    }

    async fn delete_message(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        for_everyone: bool,
    ) -> Result<(), BackendError> {
        Box::pin(self.send_delete(account, chat, message, for_everyone)).await
    }

    async fn edit_text(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        text: &str,
    ) -> Result<Message, BackendError> {
        Box::pin(self.send_edit(account, chat, message, text, &[])).await
    }

    async fn edit_with_mentions(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        text: &str,
        mentions: &[lunfa_core::chat::OutgoingMention],
    ) -> Result<Message, BackendError> {
        Box::pin(self.send_edit(account, chat, message, text, mentions)).await
    }

    async fn retry_send(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
    ) -> Result<Message, BackendError> {
        Box::pin(self.retry(account, chat, message)).await
    }

    async fn contact_phones(
        &self,
        account: &AccountId,
    ) -> Result<Vec<(ChatId, String)>, BackendError> {
        Box::pin(self.phones(account)).await
    }

    async fn set_typing(
        &self,
        account: &AccountId,
        chat: &ChatId,
        typing: bool,
    ) -> Result<(), BackendError> {
        Box::pin(self.send_typing(account, chat, typing)).await
    }

    async fn set_chat_timer(
        &self,
        account: &AccountId,
        chat: &ChatId,
        seconds: Option<u32>,
    ) -> Result<(), BackendError> {
        Box::pin(self.send_chat_timer(account, chat, seconds)).await
    }

    async fn closed_to_sends(&self, account: &AccountId, chat: &ChatId) -> Option<&'static str> {
        Box::pin(self.closed_chat(account, chat)).await
    }

    async fn read_receipts(
        &self,
        account: &AccountId,
    ) -> Result<lunfa_core::ReadReceipts, BackendError> {
        Box::pin(self.receipt_list(account)).await
    }

    async fn set_read_receipts(
        &self,
        account: &AccountId,
        chat: &ChatId,
        on: bool,
    ) -> Result<(), BackendError> {
        Box::pin(self.set_receipt_person(account, chat, on)).await
    }

    async fn safety_number(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<lunfa_core::SafetyNumber, BackendError> {
        Box::pin(self.safety_number_of(account, chat)).await
    }

    async fn held_people(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<Vec<lunfa_core::safety::HeldPerson>, BackendError> {
        Box::pin(self.held_people_of(account, chat)).await
    }

    async fn accept_safety_number(
        &self,
        account: &AccountId,
        chat: &ChatId,
    ) -> Result<(), BackendError> {
        Box::pin(self.accept_safety_number_of(account, chat)).await
    }

    async fn respond_to_chat(
        &self,
        account: &AccountId,
        chat: &ChatId,
        response: lunfa_core::ChatResponse,
    ) -> Result<(), BackendError> {
        Box::pin(self.answer_chat(account, chat, response)).await
    }

    async fn set_draft(
        &self,
        account: &AccountId,
        chat: &ChatId,
        text: Option<&str>,
    ) -> Result<(), BackendError> {
        Box::pin(self.save_draft(account, chat, text)).await
    }

    async fn set_scroll_anchor(
        &self,
        account: &AccountId,
        chat: &ChatId,
        anchor: Option<(&MessageId, i32)>,
    ) -> Result<(), BackendError> {
        Box::pin(self.save_scroll_anchor(account, chat, anchor)).await
    }

    async fn mark_read(
        &self,
        account: &AccountId,
        chat: &ChatId,
        up_to: &MessageId,
    ) -> Result<(), BackendError> {
        Box::pin(self.mark_chat_read(account, chat, up_to)).await
    }

    async fn load_attachment(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
        variant: AttachmentVariant,
    ) -> Result<AttachmentBytes, BackendError> {
        Box::pin(self.attachment_bytes(account, chat, message, attachment, variant)).await
    }

    async fn load_video(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<AttachmentBytes, BackendError> {
        Box::pin(self.video_bytes(account, chat, message, attachment)).await
    }

    async fn stream_video(
        &self,
        account: &AccountId,
        chat: &ChatId,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<Option<lunfa_core::StreamedVideo>, BackendError> {
        Box::pin(self.video_stream(account, chat, message, attachment)).await
    }

    async fn forget_messages(&self, account: &AccountId, messages: &[(ChatId, MessageId)]) {
        Box::pin(self.forget_expired(account, messages)).await;
    }

    async fn import_backup(
        &self,
        account: &AccountId,
        folder: &std::path::Path,
        key: &lunfa_core::backup::RecoveryKey,
        media: lunfa_core::backup::BackupMedia,
    ) -> Result<lunfa_core::backup::BackupFound, BackendError> {
        Box::pin(self.start_backup_import(account, folder, key, media)).await
    }

    async fn inspect_backup(
        &self,
        folder: &std::path::Path,
    ) -> Result<lunfa_core::backup::BackupInspected, BackendError> {
        backup::inspect(folder).await
    }

    async fn cancel_backup_import(&self, account: &AccountId) -> Result<bool, BackendError> {
        Box::pin(self.cancel_backup(account)).await
    }

    async fn create_backup(
        &self,
        account: &AccountId,
        folder: &std::path::Path,
    ) -> Result<(), BackendError> {
        Box::pin(self.start_backup_create(account, folder)).await
    }

    async fn connection_state(&self, account: &AccountId) -> Result<ConnectionState, BackendError> {
        let live = self.linked(account).await?;
        let state = *live.connection.borrow();
        Ok(state)
    }

    async fn reconnect(&self, account: Option<&AccountId>) -> Result<(), BackendError> {
        let live = self.live.borrow();
        match account {
            Some(account) => {
                let one = live.get(account).ok_or_else(|| {
                    BackendError::not_found(format!("{account} is not receiving"))
                })?;
                one.handle.bell.notify_one();
            }
            None => {
                for one in live.values() {
                    one.handle.bell.notify_one();
                }
            }
        }
        tracing::info!(accounts = live.len(), "asked to reconnect");
        Ok(())
    }

    async fn next_update(&self) -> Update {
        if let Err(err) = self.start_all().await {
            tracing::warn!(error = %err, "could not start receiving");
        }
        let live: Vec<(AccountId, Handle)> = self
            .live
            .borrow()
            .iter()
            .map(|(id, live)| (id.clone(), live.handle.clone()))
            .collect();
        for (account, handle) in &live {
            self.start_mirror(account, handle);
            self.resume_transfer(account, handle);
        }
        drop(live);
        let mut updates = self.updates_rx.lock().await;
        let update = match updates.recv().await {
            Some(update) => update,
            // Never: this backend holds a sender. Nothing more will come.
            None => std::future::pending().await,
        };
        // Queued, not awaited: nothing may await between taking the update and returning
        // it, or a command arriving would lose it (cancellation safety).
        match &update {
            Update::MessageAdded { account, .. }
            | Update::MessageUpdated { account, .. }
            | Update::ChatUpdated { account, .. } => {
                let account = account.clone();
                self.queue_mirror(&account, mirror::Job::Update(update.clone()));
            }
            // Nothing the app database keeps (an import writes it itself, a removed
            // message is already gone from it, and upload progress is only shown).
            Update::ConnectionState { .. }
            | Update::HistoryImport { .. }
            | Update::BackupImport { .. }
            | Update::BackupCreate { .. }
            | Update::AccountUpdated { .. }
            | Update::MessageRemoved { .. }
            | Update::ChatRemoved { .. }
            | Update::Typing { .. }
            | Update::UploadProgress { .. } => {}
        }
        update
    }

    /// Follows the receive loops' connection states, the slowest account first:
    /// `connecting` (and `offline` between attempts) is connecting, `catching_up` is
    /// draining, `connected` is drained. Startup is drained once every linked account is.
    /// With no account linked there is nothing to catch up with: drained. Cancellation
    /// safe: it only reads watches.
    async fn catch_up(&self, seen: Option<CatchUp>) -> Result<CatchUp, BackendError> {
        Box::pin(self.catch_up_all(seen)).await
    }

    async fn close(&self) {
        // Stop every task first, so none holds a connection, then close the pools.
        let transfers = std::mem::take(&mut *self.transfers.borrow_mut());
        for transfer in transfers {
            transfer.stop().await;
        }
        let mirrors = std::mem::take(&mut *self.mirrors.borrow_mut());
        for (_, (_, task)) in mirrors {
            task.stop().await;
        }
        let live = std::mem::take(&mut *self.live.borrow_mut());
        for (_, mut live) in live {
            live.task.abort();
            let _ = (&mut live.task).await;
            live.handle.marks.close().await;
            if let Err(err) = presage::store::Store::close(live.handle.manager.store()).await {
                tracing::warn!(error = %err, "could not close the presage store");
            }
        }
        tracing::debug!("presage backend closed");
    }

    fn attach_store_key(&self, account: &AccountId, key: lunfa_core::db::DbKey) {
        if slot_number(account).is_some() {
            self.store_keys
                .borrow_mut()
                .insert(account.clone(), std::sync::Arc::new(key));
        }
    }

    fn diagnose(&self) -> Vec<lunfa_core::diagnose::Check> {
        let slots = match self.slots() {
            Ok(slots) => slots,
            Err(err) => {
                return vec![lunfa_core::diagnose::Check::fail(
                    "account stores",
                    err.to_string(),
                )];
            }
        };
        let unfinished = self.unfinished_links();
        let mut checks: Vec<lunfa_core::diagnose::Check> = slots
            .iter()
            .filter(|account| !unfinished.contains(account))
            .filter_map(|account| {
                store_file::check(
                    format!("account {account} store"),
                    &self.store_path(account),
                )
            })
            .collect();
        for account in &unfinished {
            checks.push(lunfa_core::diagnose::Check::ok(
                format!("account {account}"),
                "a link that never finished, not an account: the next link reuses it (if \
                 Lunfa stopped just as a link finished, the next start finds the account)",
            ));
        }
        checks
    }

    fn attach_app_db(&self, account: &AccountId, db: AppDb) {
        if slot_number(account).is_some() {
            self.app_db_watch(account).send_replace(Some(db));
        }
    }
}

pub(crate) fn now_ms() -> Result<u64, BackendError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_millis()).ok())
        .ok_or_else(|| BackendError::new("the system clock is before 1970"))
}

#[cfg(test)]
mod tests;
