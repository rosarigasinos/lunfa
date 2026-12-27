//! Making Signal on-device backups from Lunfa (#45, `research/backup-creation.md`): the
//! same three files Signal writes (`src/backup.rs`), so Signal for Android or iOS can
//! restore one when it is installed again.
//!
//! - `main`: Backups.proto frames from the app database, gzipped, padded to libsignal's
//!   buckets and encrypted as an import reads them (`src/archive.rs`), with keys from
//!   the account's backup key.
//! - `metadata`: the backup id, encrypted with the metadata key.
//! - `files`: the photos and files the backup uses, each copied, encrypted, into the
//!   `files/` folder the account's backups share (`media`).
//!
//! Nothing half-made is left: everything is written into a hidden folder, read back with
//! libsignal's own validator, and only then renamed into place. The frames follow
//! libsignal `rust/message-backup/src/proto/backup.proto` and the order its validator
//! wants; the file layout follows Signal-Desktop
//! `ts/services/backups/util/localBackup.node.ts` (both AGPL-3.0-only, Signal Messenger,
//! LLC).

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use lunfa_core::backup::{BackupCreateFailure, BackupCreation};
use lunfa_core::db::{AppDb, ExportChat, ExportMessage};
use lunfa_core::{AccountId, ChatKind, MessageStatus, Update};
use presage::libsignal_service::protocol::Aci;
use prost::Message as _;
use rand::RngCore as _;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

#[cfg(test)]
use self::media::transit_only as transit_locator;
pub(crate) use self::media::{FILE_MAX_BYTES, Source};

mod media;

use super::frames::{
    self, AccountData, AccountSettings, AutoDownloadSettings, BackupInfo, Chat, ChatFolder,
    ChatItem, Contact, Empty, Frame, IncomingDetails, OutgoingDetails, Quote, Reaction, Recipient,
    SendStatus, StandardMessage, Text, chat_item, frame, recipient, send_status,
};
use super::{BACKUPS_FOLDER, EncryptedBackupId, ID_IV_BYTES, METADATA_VERSION, Metadata};
use crate::archive::ArchiveKeys;
use crate::convert::{Target, group_identifier, parse_chat};

/// A hidden folder a backup is written into before it is renamed into place.
const PARTIAL_SUFFIX: &str = ".partial";
/// A `.partial` folder older than this is left from a run that never finished (a crash
/// or power cut), and the next backup removes it. A live run never takes this long to
/// write; a younger one may be another account's or process's, so it stays.
const STALE_PARTIAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);
/// Messages read from the app database at a time.
const PAGE: usize = 500;
/// The `Backups.proto` version written.
const BACKUP_VERSION: u64 = 1;
/// The recipient id of the account itself.
const SELF_ID: u64 = 1;
/// A disappearing message that goes within this long is left out, as Signal does.
const EXPIRES_SOON_MS: u64 = 24 * 60 * 60 * 1000;
/// libsignal's longest message text.
const MAX_BODY_BYTES: usize = 128 * 1024;
/// libsignal's longest quoted text.
const MAX_QUOTE_BYTES: usize = 2 * 1024;

/// What a backup says about the account that made it. Holds keys: not logged.
pub(crate) struct Owner {
    /// The account.
    pub(crate) me: Aci,
    /// The backup key, from the account's recovery key.
    pub(crate) backup_key: Zeroizing<[u8; 32]>,
    /// The phone's media root backup key.
    pub(crate) media_root_key: Zeroizing<[u8; 32]>,
    /// Our profile key.
    pub(crate) profile_key: Zeroizing<[u8; 32]>,
    /// The account's settings, as far as Lunfa knows them; the rest are Signal's defaults.
    pub(crate) settings: Settings,
}

impl std::fmt::Debug for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Owner(..)")
    }
}

/// The account settings a backup carries that Lunfa knows (from the phone's sync).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Settings {
    pub(crate) read_receipts: bool,
    pub(crate) typing_indicators: bool,
    pub(crate) link_previews: bool,
    pub(crate) sealed_sender_indicators: bool,
    pub(crate) stories: bool,
    pub(crate) story_view_receipts: Option<bool>,
}

/// What presage's store knows that the app database doesn't: keys and numbers of people,
/// and each group's master key and state, as frames.
#[derive(Default)]
pub(crate) struct Known {
    /// By ACI: their profile key and phone number, if known.
    pub(crate) people: HashMap<Aci, Person>,
    /// By group identifier (as in the chat id): its `Group` frame, blocked or not still
    /// to be set.
    pub(crate) groups: HashMap<[u8; 32], frames::Group>,
}

/// One person's keys. Not logged.
#[derive(Default, Clone)]
pub(crate) struct Person {
    pub(crate) profile_key: Option<[u8; 32]>,
    pub(crate) e164: Option<u64>,
}

/// What [`make`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Written {
    pub(crate) snapshot: String,
    pub(crate) folder: PathBuf,
    pub(crate) chats: u64,
    pub(crate) messages: u64,
    pub(crate) skipped: u64,
    pub(crate) files: u64,
    pub(crate) files_left_out: u64,
}

/// Where a backup being made reports: as [`Update::BackupCreate`] for the UI.
pub(crate) struct Reporter {
    pub(crate) updates: mpsc::Sender<Update>,
    pub(crate) account: AccountId,
}

impl Reporter {
    /// Pushes one state. Progress is dropped when nobody keeps up; the end state waits.
    pub(crate) async fn report(&self, progress: BackupCreation) {
        let end = matches!(
            progress,
            BackupCreation::Done { .. } | BackupCreation::Failed { .. }
        );
        let update = Update::BackupCreate {
            account: self.account.clone(),
            progress,
        };
        if end {
            if self.updates.send(update).await.is_err() {
                tracing::debug!("nobody reads updates any more");
            }
        } else if self.updates.try_send(update).is_err() {
            tracing::debug!("dropped a backup progress update");
        }
    }
}

/// Why [`make`] stopped. Never holds message text or keys.
#[derive(Debug, thiserror::Error)]
pub(crate) enum MakeError {
    #[error("could not read the history: {0}")]
    Read(#[from] lunfa_core::db::DbError),
    #[error("could not write the backup: {0}")]
    Write(#[from] std::io::Error),
    #[error("libsignal's checker refused the backup: {0}")]
    Check(String),
}

impl MakeError {
    pub(crate) fn reason(&self) -> BackupCreateFailure {
        match self {
            Self::Read(_) => BackupCreateFailure::NotRead,
            Self::Write(_) => BackupCreateFailure::NotWritten,
            Self::Check(_) => BackupCreateFailure::CheckFailed,
        }
    }
}

/// Writes a backup of `db`'s history into `target`'s `SignalBackups` folder, with the
/// photos and files `source` can read, checks it, and moves it into place. `snapshot` is
/// its folder's name.
pub(crate) async fn make(
    db: &AppDb,
    owner: &Owner,
    known: &Known,
    source: &impl Source,
    target: &Path,
    snapshot: &str,
    reporter: &Reporter,
) -> Result<Written, MakeError> {
    let folder = backups_folder(target);
    tokio::fs::create_dir_all(folder.join("files")).await?;
    let done = folder.join(snapshot);
    if tokio::fs::try_exists(&done).await? {
        return Err(MakeError::Write(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "a backup of that name is already there",
        )));
    }
    sweep_stale_partials(&folder).await;
    media::sweep_stale_temps(&folder.join("files"), STALE_PARTIAL).await;
    // A random part, so two runs never share one, whatever the time.
    let partial = folder.join(format!(
        ".{snapshot}.{:016x}{PARTIAL_SUFFIX}",
        rand::rng().next_u64()
    ));
    tokio::fs::create_dir(&partial).await?;
    let mut copies = media::Copies::new(folder.join("files"), &owner.media_root_key);
    let made = write_into(db, owner, known, (source, &mut copies), &partial, reporter).await;
    let made = match made {
        Ok(counts) => match tokio::fs::rename(&partial, &done).await {
            Ok(()) => {
                sync_dir(&folder).await;
                Ok(counts)
            }
            Err(err) => Err(MakeError::from(err)),
        },
        Err(err) => Err(err),
    };
    match made {
        Ok(counts) => Ok(Written {
            snapshot: snapshot.to_owned(),
            folder,
            ..counts
        }),
        Err(err) => {
            let _ = tokio::fs::remove_dir_all(&partial).await;
            Err(err)
        }
    }
}

/// Removes `.signal-backup-….partial` folders a run that never finished left behind.
async fn sweep_stale_partials(folder: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(folder).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !(name.starts_with(&format!(".{}", super::SNAPSHOT_PREFIX))
            && name.ends_with(PARTIAL_SUFFIX))
        {
            continue;
        }
        let stale = entry
            .metadata()
            .await
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age >= STALE_PARTIAL);
        if stale {
            match tokio::fs::remove_dir_all(entry.path()).await {
                Ok(()) => tracing::info!("removed a backup an earlier run didn't finish"),
                Err(error) => tracing::warn!(%error, "could not remove an unfinished backup"),
            }
        }
    }
}

/// Makes a rename in `folder` last through a power cut, where the system allows it
/// (Windows can't open a folder as a file; NTFS logs the rename anyway).
async fn sync_dir(folder: &Path) {
    if let Ok(dir) = tokio::fs::File::open(folder).await {
        let _ = dir.sync_all().await;
    }
}

/// Refuses a folder that already holds another account's backups: a `SignalBackups`
/// folder is one account's, its shared `files/` media included, and a phone restoring
/// from it would pick between the two. Each backup's metadata says whose it is.
///
/// # Errors
///
/// `not_allowed` when one there isn't this account's (or another recovery key's).
pub(crate) async fn check_folder(
    target: &Path,
    backup_key: &[u8; 32],
    me: &Aci,
) -> Result<(), lunfa_core::BackendError> {
    let folder = backups_folder(target);
    let Ok(mut entries) = tokio::fs::read_dir(&folder).await else {
        return Ok(());
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !super::snapshot_name(&name) || !super::is_snapshot(&entry.path()).await {
            continue;
        }
        let theirs = match super::read_small(&entry.path().join("metadata")).await {
            Ok(file) => super::check_metadata(&file, backup_key, me).is_err(),
            Err(_) => true,
        };
        if theirs {
            return Err(lunfa_core::BackendError::not_allowed(
                "that folder holds Signal backups of another account, or ones this account's key doesn't open: pick another folder",
            ));
        }
    }
    Ok(())
}

/// `target` itself when it is a `SignalBackups` folder, otherwise the one inside it.
pub(crate) fn backups_folder(target: &Path) -> PathBuf {
    if target
        .file_name()
        .is_some_and(|name| name == BACKUPS_FOLDER)
    {
        target.to_path_buf()
    } else {
        target.join(BACKUPS_FOLDER)
    }
}

/// A backup folder's name for a local time, as Signal names them.
pub(crate) fn snapshot_name(now: &jiff::civil::DateTime) -> String {
    format!(
        "{}{}",
        super::SNAPSHOT_PREFIX,
        now.strftime("%Y-%m-%d-%H-%M-%S")
    )
}

async fn write_into(
    db: &AppDb,
    owner: &Owner,
    known: &Known,
    media: (&impl Source, &mut media::Copies),
    dir: &Path,
    reporter: &Reporter,
) -> Result<Written, MakeError> {
    let mut frames = Frames::new();
    let counts = build(
        db,
        owner,
        known,
        &mut frames,
        media.0,
        &mut *media.1,
        reporter,
    )
    .await?;
    let list = media.1.list();
    let compressed = frames.finish()?;
    let keys = ArchiveKeys::derive(&owner.backup_key, &owner.me, None);
    let main = dir.join("main");
    let mut iv = [0_u8; 16];
    rand::rng().fill_bytes(&mut iv);
    let (main_bytes, metadata) = tokio::task::spawn_blocking({
        let key = keys.cipher_key();
        let backup_key = Zeroizing::new(*owner.backup_key);
        let me = owner.me;
        move || {
            let mut data = compressed;
            let padded = libsignal_message_backup::padded_length(
                u32::try_from(data.len()).unwrap_or(u32::MAX),
            );
            data.resize(usize::try_from(padded).unwrap_or(data.len()), 0);
            presage::libsignal_service::attachment_cipher::encrypt_in_place(iv, *key, &mut data);
            (data, metadata_file(&backup_key, &me))
        }
    })
    .await
    .map_err(|_| MakeError::Check("the encryption task stopped".to_owned()))?;
    write_synced(&main, &main_bytes).await?;
    drop(main_bytes);
    write_synced(&dir.join("metadata"), &metadata).await?;
    write_synced(&dir.join("files"), &list).await?;

    reporter.report(BackupCreation::Checking).await;
    check(main, &keys).await?;
    Ok(counts)
}

async fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = tokio::fs::File::create(path).await?;
    tokio::io::AsyncWriteExt::write_all(&mut file, bytes).await?;
    file.sync_all().await
}

/// The `metadata` file: the backup id, AES-256-CTR encrypted under the metadata key
/// (the reverse of `check_metadata` in `src/backup.rs`).
fn metadata_file(backup_key: &[u8; 32], me: &Aci) -> Vec<u8> {
    let mut iv = [0_u8; ID_IV_BYTES];
    rand::rng().fill_bytes(&mut iv);
    let key = presage::libsignal_service::libsignal_account_keys::BackupKey(*backup_key);
    let id = key.derive_backup_id(me);
    let metadata_key = Zeroizing::new(key.derive_local_backup_metadata_key());
    let stream = super::id_keystream(&metadata_key, &iv);
    let encrypted_id = stream.iter().zip(id.0).map(|(k, b)| k ^ b).collect();
    Metadata {
        version: METADATA_VERSION,
        backup_id: Some(EncryptedBackupId {
            iv: iv.to_vec(),
            encrypted_id,
        }),
    }
    .encode_to_vec()
}

/// Reads `main` back with libsignal's validator, as a phone would before restoring it.
async fn check(main: PathBuf, keys: &ArchiveKeys) -> Result<(), MakeError> {
    let both = keys.cipher_key();
    let (aes, hmac) = both.split_at(32);
    let mut key = libsignal_message_backup::key::MessageBackupKey {
        hmac_key: [0; 32],
        aes_key: [0; 32],
    };
    key.hmac_key.copy_from_slice(hmac);
    key.aes_key.copy_from_slice(aes);
    let checked = tokio::task::spawn_blocking(move || {
        let checked = futures::executor::block_on(async {
            let factory = libsignal_message_backup::frame::FileReaderFactory { path: &main };
            let reader = libsignal_message_backup::BackupReader::new_encrypted_compressed(
                &key,
                factory,
                libsignal_message_backup::backup::Purpose::RemoteBackup,
            )
            .await
            .map_err(|err| err.to_string())?;
            reader
                .validate_all()
                .await
                .result
                .map_err(|err| err.to_string())
        });
        key.hmac_key.fill(0);
        key.aes_key.fill(0);
        checked
    })
    .await
    .map_err(|_| MakeError::Check("the check stopped".to_owned()))?;
    checked.map_err(MakeError::Check)
}

/// The gzipped frame stream being written. Text passes through it: never logged.
struct Frames {
    gzip: flate2::write::GzEncoder<Vec<u8>>,
}

impl Frames {
    fn new() -> Self {
        Self {
            gzip: flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default()),
        }
    }

    fn info(&mut self, info: &BackupInfo) -> std::io::Result<()> {
        self.gzip.write_all(&info.encode_length_delimited_to_vec())
    }

    fn push(&mut self, item: frame::Item) -> std::io::Result<()> {
        let frame = Frame { item: Some(item) };
        self.gzip.write_all(&frame.encode_length_delimited_to_vec())
    }

    fn finish(self) -> std::io::Result<Vec<u8>> {
        self.gzip.finish()
    }
}

/// The frames of `db`'s history, into `out`, in the order libsignal's validator wants:
/// the account, the recipients, the chats, the messages by time, the "All chats" folder.
async fn build(
    db: &AppDb,
    owner: &Owner,
    known: &Known,
    out: &mut Frames,
    source: &impl Source,
    copies: &mut media::Copies,
    reporter: &Reporter,
) -> Result<Written, MakeError> {
    out.info(&BackupInfo {
        version: BACKUP_VERSION,
        backup_time_ms: now_ms(),
        media_root_backup_key: owner.media_root_key.to_vec(),
        current_app_version: app_version(),
        first_app_version: app_version(),
    })?;
    out.push(frame::Item::Account(account_data(owner)))?;

    let chats = db.export_chats().await?;
    let mut names: HashMap<String, String> = db.export_recipients().await?.into_iter().collect();
    let mut people: Vec<String> = db.export_people().await?;
    people.extend(
        chats
            .iter()
            .filter(|c| c.kind == ChatKind::Direct)
            .map(|c| c.id.as_str().to_owned()),
    );
    let blocked: HashMap<&str, (bool, bool)> = chats
        .iter()
        .map(|c| (c.id.as_str(), (c.blocked, c.accepted)))
        .collect();

    // Recipients: ourselves, then every person with an ACI, then the groups.
    out.push(frame::Item::Recipient(Recipient {
        id: SELF_ID,
        destination: Some(recipient::Destination::SelfRecipient(Empty {})),
    }))?;
    let mut ids = Ids::new(owner.me);
    people.sort();
    people.dedup();
    for person in &people {
        let Some(aci) = aci_of(person) else { continue };
        if aci == owner.me || ids.people.contains_key(&aci) {
            continue;
        }
        let id = ids.next();
        ids.people.insert(aci, id);
        let keys = known.people.get(&aci).cloned().unwrap_or_default();
        let (is_blocked, accepted) = blocked
            .get(person.as_str())
            .copied()
            .unwrap_or((false, true));
        out.push(frame::Item::Recipient(Recipient {
            id,
            destination: Some(recipient::Destination::Contact(Contact {
                aci: Some(aci.service_id_binary()),
                e164: keys.e164,
                blocked: is_blocked,
                registered: Some(Empty {}),
                profile_key: keys.profile_key.map(|k| k.to_vec()),
                profile_sharing: accepted && !is_blocked,
                profile_given_name: names.remove(person).filter(|n| !n.is_empty()),
            })),
        }))?;
    }

    // Chats, each after its recipient.
    let mut chat_ids: HashMap<&str, (u64, Option<u64>)> = HashMap::new();
    for (chat, n) in chats.iter().zip(1_u64..) {
        let Some(to) = chat_recipient(chat, known, &mut ids, out)? else {
            continue;
        };
        out.push(frame::Item::Chat(chat_frame(chat, n, to)))?;
        let other = (chat.kind == ChatKind::Direct).then_some(to);
        chat_ids.insert(chat.id.as_str(), (n, other));
    }

    // Messages, by time sent, a page at a time.
    let order = db.export_order().await?;
    let total = u64::try_from(order.len()).unwrap_or(u64::MAX);
    let mut counts = Written {
        snapshot: String::new(),
        folder: PathBuf::new(),
        chats: u64::try_from(chat_ids.len()).unwrap_or(u64::MAX),
        messages: 0,
        skipped: 0,
        files: 0,
        files_left_out: 0,
    };
    let now = now_ms();
    let mut done = 0_u64;
    for page in order.chunks(PAGE) {
        reporter
            .report(BackupCreation::Writing {
                done_messages: done,
                total_messages: total,
            })
            .await;
        for (message, n) in db.export_messages(page).await?.into_iter().zip(0_u64..) {
            let Some(&(chat, other)) = chat_ids.get(message.chat.as_str()) else {
                counts.skipped += 1;
                continue;
            };
            let Some(mut item) = chat_item(&message, chat, other, &ids, now) else {
                counts.skipped += 1;
                continue;
            };
            if let Some(chat_item::Item::StandardMessage(standard)) = &mut item.item {
                for file in &message.files {
                    let (attachment, copied) = copies.attachment(source, &message, file).await?;
                    if !copied {
                        counts.files_left_out += 1;
                    }
                    standard.attachments.push(attachment);
                }
                if !message.files.is_empty() {
                    // Reading files can take a while: say how far it got.
                    reporter
                        .report(BackupCreation::Writing {
                            done_messages: done.saturating_add(n),
                            total_messages: total,
                        })
                        .await;
                }
            }
            out.push(frame::Item::ChatItem(item))?;
            counts.messages += 1;
        }
        done = done.saturating_add(u64::try_from(page.len()).unwrap_or(u64::MAX));
        tokio::task::yield_now().await;
    }
    reporter
        .report(BackupCreation::Writing {
            done_messages: total,
            total_messages: total,
        })
        .await;

    let mut folder_id = vec![0_u8; 16];
    rand::rng().fill_bytes(&mut folder_id);
    out.push(frame::Item::ChatFolder(ChatFolder {
        show_muted_chats: true,
        include_all_individual_chats: true,
        include_all_group_chats: true,
        folder_type: 1,
        id: folder_id,
    }))?;
    counts.files = copies.len();
    Ok(counts)
}

/// The recipient ids given out so far.
struct Ids {
    last: u64,
    people: BTreeMap<Aci, u64>,
}

impl Ids {
    fn new(me: Aci) -> Self {
        Self {
            last: SELF_ID,
            people: BTreeMap::from([(me, SELF_ID)]),
        }
    }

    fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// A recipient id's number in the backup, if it has one.
    fn of(&self, recipient: &str) -> Option<u64> {
        self.people.get(&aci_of(recipient)?).copied()
    }
}

/// The ACI in a recipient or chat id `aci:<uuid>`.
fn aci_of(id: &str) -> Option<Aci> {
    match parse_chat(&lunfa_core::ChatId::try_from(id).ok()?)? {
        Target::Direct(presage::libsignal_service::protocol::ServiceId::Aci(aci)) => Some(aci),
        _ => None,
    }
}

/// The recipient a chat is with, writing a group's frame first. `None` for a chat a
/// backup can't hold: with a phone-number-only person, or a group whose key isn't known.
fn chat_recipient(
    chat: &ExportChat,
    known: &Known,
    ids: &mut Ids,
    out: &mut Frames,
) -> std::io::Result<Option<u64>> {
    Ok(match parse_chat(&chat.id) {
        Some(Target::NoteToSelf) => Some(SELF_ID),
        Some(Target::Direct(_)) => ids.of(chat.id.as_str()),
        Some(Target::Group(identifier)) => match known.groups.get(&identifier) {
            Some(group) => {
                let id = ids.next();
                let mut group = group.clone();
                group.blocked = chat.blocked;
                out.push(frame::Item::Recipient(Recipient {
                    id,
                    destination: Some(recipient::Destination::Group(group)),
                }))?;
                Some(id)
            }
            None => None,
        },
        None => None,
    })
}

fn chat_frame(chat: &ExportChat, id: u64, recipient_id: u64) -> Chat {
    let timer_ms = chat.expire_timer_s.map(|s| u64::from(s) * 1000);
    Chat {
        id,
        recipient_id,
        expiration_timer_ms: timer_ms,
        // libsignal refuses a timer without a version; Signal's first version is 1.
        expire_timer_version: if timer_ms.is_some() {
            chat.expire_timer_version.max(1)
        } else {
            chat.expire_timer_version
        },
        mute_until_ms: chat
            .muted_until_ms
            .map(|ms| ms.min(u64::try_from(i64::MAX).unwrap_or(u64::MAX))),
    }
}

/// One message as a `ChatItem`, or `None` when a backup from Lunfa leaves it out.
fn chat_item(
    message: &ExportMessage,
    chat: u64,
    other: Option<u64>,
    ids: &Ids,
    now: u64,
) -> Option<ChatItem> {
    if message.kind != "text" || message.view_once {
        return None;
    }
    let (expires_in_ms, expire_start_date) = match message.expire_timer_s {
        None => (None, None),
        Some(timer_s) => {
            let timer_ms = u64::from(timer_s) * 1000;
            let start = message.expires_at_ms.map(|at| at.saturating_sub(timer_ms));
            let goes_at = message
                .expires_at_ms
                .unwrap_or(now.saturating_add(timer_ms));
            if goes_at <= now.saturating_add(EXPIRES_SOON_MS) {
                return None;
            }
            (Some(timer_ms), start)
        }
    };
    let author_id = if message.from_me {
        SELF_ID
    } else {
        ids.of(&message.author)?
    };
    let direction = if message.from_me {
        let delivery = match message.status {
            Some(MessageStatus::Sending) => send_status::Delivery::Pending(Empty {}),
            Some(MessageStatus::Delivered) => send_status::Delivery::Delivered(Empty {}),
            Some(MessageStatus::Read) => send_status::Delivery::Read(Empty {}),
            Some(MessageStatus::Failed) => send_status::Delivery::Failed(Empty {}),
            Some(MessageStatus::Sent) | None => send_status::Delivery::Sent(Empty {}),
        };
        chat_item::Direction::Outgoing(OutgoingDetails {
            send_status: other
                .map(|recipient_id| SendStatus {
                    recipient_id,
                    timestamp: message.sent_at_ms,
                    delivery: Some(delivery),
                })
                .into_iter()
                .collect(),
            date_received: message.received_at_ms,
        })
    } else {
        chat_item::Direction::Incoming(IncomingDetails {
            date_received: message.received_at_ms,
            read: message.read,
        })
    };
    let item = if message.deleted {
        chat_item::Item::RemoteDeletedMessage(Empty {})
    } else {
        standard_message(message, ids)?
    };
    Some(ChatItem {
        chat_id: chat,
        author_id,
        date_sent: message.sent_at_ms,
        expire_start_date,
        expires_in_ms,
        direction: Some(direction),
        item: Some(item),
    })
}

fn standard_message(message: &ExportMessage, ids: &Ids) -> Option<chat_item::Item> {
    // Its photos and files are added by `build`, which reads them.
    let body = message.body.as_deref().filter(|b| !b.is_empty());
    if body.is_none() && message.files.is_empty() {
        return None;
    }
    if body.is_some_and(|b| b.len() > MAX_BODY_BYTES) {
        return None;
    }
    let body_ranges = message
        .mentions
        .iter()
        .filter_map(|m| {
            Some(frames::BodyRange {
                start: m.start,
                length: m.length,
                mention_aci: Some(aci_of(&m.recipient)?.service_id_binary()),
            })
        })
        .collect();
    let quote = message.quote.as_ref().and_then(|q| {
        let text = q
            .text
            .as_deref()
            .map(|t| truncate(t, MAX_QUOTE_BYTES))
            .filter(|t| !t.is_empty());
        if text.is_none() && !q.has_attachments {
            return None;
        }
        Some(Quote {
            target_sent_timestamp: Some(q.sent_at_ms),
            author_id: ids.of(&q.author)?,
            text: text.map(|body| Text {
                body: body.to_owned(),
                body_ranges: Vec::new(),
            }),
            attachments: if q.has_attachments {
                vec![Empty {}]
            } else {
                Vec::new()
            },
            r#type: 1,
        })
    });
    let reactions = message
        .reactions
        .iter()
        .filter(|r| !r.emoji.is_empty())
        .filter_map(|r| {
            Some(Reaction {
                emoji: r.emoji.clone(),
                author_id: ids.of(&r.author)?,
                sent_timestamp: r.sent_at_ms,
                sort_order: r.sent_at_ms,
            })
        })
        .collect();
    Some(chat_item::Item::StandardMessage(StandardMessage {
        quote,
        text: body.map(|body| Text {
            body: body.to_owned(),
            body_ranges,
        }),
        attachments: Vec::new(),
        reactions,
    }))
}

/// At most `max` bytes of `text`, cut at a character boundary.
fn truncate(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

fn account_data(owner: &Owner) -> AccountData {
    let s = owner.settings;
    AccountData {
        profile_key: owner.profile_key.to_vec(),
        given_name: String::new(),
        family_name: String::new(),
        account_settings: Some(AccountSettings {
            read_receipts: s.read_receipts,
            sealed_sender_indicators: s.sealed_sender_indicators,
            typing_indicators: s.typing_indicators,
            link_previews: s.link_previews,
            stories_disabled: !s.stories,
            story_view_receipts_enabled: s.story_view_receipts,
            // Nobody: the safe choice when the phone's isn't known.
            phone_number_sharing_mode: 2,
            default_sent_media_quality: 1,
            // Signal for Android's defaults.
            auto_download_settings: Some(AutoDownloadSettings {
                images: 3,
                audio: 3,
                video: 2,
                documents: 2,
            }),
            app_theme: 1,
            calls_use_less_data_setting: 1,
            unread_badge_type: 1,
        }),
    }
}

fn app_version() -> String {
    format!("Lunfa {}", env!("CARGO_PKG_VERSION"))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// A group's frame from presage's copy of its state.
pub(crate) fn group_frame(
    master_key: [u8; 32],
    group: &presage::model::groups::Group,
) -> ([u8; 32], frames::Group) {
    use frames::group_attribute_blob::Content;
    use frames::{
        AccessControl, GroupAttributeBlob, GroupSnapshot, Member, MemberPendingAdminApproval,
        MemberPendingProfileKey,
    };
    use presage::libsignal_service::groups_v2::{AccessRequired, Role};
    let access = |a: &AccessRequired| match a {
        AccessRequired::Any => 1,
        AccessRequired::Member => 2,
        AccessRequired::Administrator => 3,
        AccessRequired::Unsatisfiable => 4,
        AccessRequired::Unknown => 0,
    };
    let role = |r: &Role| match r {
        Role::Administrator => 2,
        _ => 1,
    };
    let blob = |content| {
        Some(GroupAttributeBlob {
            content: Some(content),
        })
    };
    let snapshot = GroupSnapshot {
        title: blob(Content::Title(group.title.clone())),
        description: group
            .description
            .clone()
            .filter(|d| !d.is_empty())
            .and_then(|d| blob(Content::DescriptionText(d))),
        disappearing_messages_timer: group
            .disappearing_messages_timer
            .as_ref()
            .filter(|t| t.duration > 0)
            .and_then(|t| blob(Content::DisappearingMessagesDuration(t.duration))),
        access_control: group.access_control.as_ref().map(|a| AccessControl {
            attributes: access(&a.attributes),
            members: access(&a.members),
            add_from_invite_link: access(&a.add_from_invite_link),
            member_label: access(&a.member_label),
        }),
        version: group.revision,
        members: group
            .members
            .iter()
            .map(|m| Member {
                user_id: m.aci.service_id_binary(),
                role: role(&m.role),
                joined_at_version: m.joined_at_revision,
                label_emoji: String::new(),
                label_string: String::new(),
            })
            .collect(),
        members_pending_profile_key: group
            .pending_members
            .iter()
            .map(|m| MemberPendingProfileKey {
                member: Some(Member {
                    user_id: pending_id(m),
                    role: role(&m.role),
                    joined_at_version: 0,
                    label_emoji: String::new(),
                    label_string: String::new(),
                }),
                added_by_user_id: m.added_by_aci.service_id_binary(),
                timestamp: m.timestamp,
            })
            .collect(),
        members_pending_admin_approval: group
            .requesting_members
            .iter()
            .map(|m| MemberPendingAdminApproval {
                user_id: m.aci.service_id_binary(),
                timestamp: m.timestamp,
            })
            .collect(),
        invite_link_password: group.invite_link_password.clone(),
        announcements_only: false,
    };
    (
        group_identifier(master_key),
        frames::Group {
            master_key: master_key.to_vec(),
            whitelisted: true,
            snapshot: Some(snapshot),
            blocked: false,
        },
    )
}

/// An invited member's id: an ACI, or a PNI for someone invited by phone number.
fn pending_id(member: &presage::model::groups::PendingMember) -> Vec<u8> {
    use presage::libsignal_service::protocol::{Pni, ServiceId};
    let id: ServiceId = match member.service_id_type {
        presage::model::ServiceIdType::PhoneNumberIdentity => Pni::from(member.uuid).into(),
        presage::model::ServiceIdType::AccountIdentity => Aci::from(member.uuid).into(),
    };
    id.service_id_binary()
}

#[cfg(test)]
mod tests;
