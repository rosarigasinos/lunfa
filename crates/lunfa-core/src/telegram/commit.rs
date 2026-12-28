//! Saving a staged Telegram import into the history (#81), and removing one again.
//!
//! - **Where messages go:** each staged chat's choice. A Signal chat gets them beside
//!   its own messages; a local choice makes a Lunfa-only chat (read-only, never sent
//!   to); skipped chats are left out.
//! - **Who wrote them:** ours are ours; in a Signal one-to-one chat the other person's
//!   are that person's; anyone else is a Telegram sender, `tg:<their Telegram id>`,
//!   with the name the export gives.
//! - **Media:** copied from the export folder into the encrypted app database, never
//!   anywhere else on disk. A path must stay inside the export folder after links are
//!   followed, name a regular file, and be at most [`TELEGRAM_MEDIA_MAX_BYTES`];
//!   anything else is skipped and counted, and its message is saved without it.
//! - **All or nothing:** messages are saved in small batches, so the app stays usable,
//!   each tagged with the import's batch. If anything fails, everything tagged so far is
//!   removed again and the import stays staged.
//! - **Read:** old history doesn't arrive unread. Each chat's read mark moves over its
//!   imported messages, but never past a Signal message not read yet.
//! - **A newer export of the same chat** brings only the messages not saved yet: ids
//!   come from the Telegram chat and message ids.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::stage::{StagedImport, StagedMessages, TelegramChoice};
use super::{TelegramChat, TelegramChatKind, TelegramMessage};
use tokio_util::sync::CancellationToken;

use crate::api::{ErrorCode, Event};
use crate::backend::{Backend, ImportedChat};
use crate::chat::{
    AttachmentId, AttachmentState, AttachmentSummary, ChatId, ChatKind, ChatSummary, Message,
    MessageExtras,
};
use crate::db::{AppDb, ChatMove, DbError, NewChat, RecipientId, RemovedImport};
use crate::ids::{AccountId, RequestId};

/// The largest photo or file an import copies, in bytes (Signal's own limit for an
/// attachment).
pub const TELEGRAM_MEDIA_MAX_BYTES: u64 = 100 * 1024 * 1024;
/// Messages saved per database transaction: the app's other reads wait while one is
/// open.
const CHUNK_MESSAGES: usize = 200;
/// Media read into memory per transaction, at most (one larger file still goes alone).
const CHUNK_MEDIA_BYTES: u64 = 64 * 1024 * 1024;
/// How often a commit pushes [`Event::TelegramCommitting`].
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

/// One Telegram import saved into the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramImportSummary {
    /// Its id, for [`Command::RemoveTelegramImport`](crate::Command::RemoveTelegramImport).
    pub batch: String,
    /// When it was saved.
    pub imported_at_ms: u64,
    /// Chats that got messages.
    pub chats: u64,
    /// Messages saved.
    pub messages: u64,
    /// Each chat it brought and where its messages are now, for
    /// [`Command::SetTelegramImportMatch`](crate::Command::SetTelegramImportMatch).
    #[serde(default)]
    pub saved_chats: Vec<TelegramSavedChat>,
}

/// One chat a saved Telegram import brought (#87).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramSavedChat {
    /// The Telegram chat's id, as text, as it was staged.
    pub key: String,
    /// Its name in Telegram.
    pub name: String,
    /// Its kind in Telegram.
    pub kind: TelegramChatKind,
    /// The chat its messages are in now: a Signal chat, or a Lunfa-only one.
    pub chat: ChatId,
    /// How many of its messages are there.
    pub messages: u64,
}

/// Staged and saved imports kept in memory, for the demo and fake backends.
#[derive(Debug, Default)]
pub(crate) struct TelegramMemory {
    /// Each account's one staged import.
    pub(crate) staged: std::collections::BTreeMap<AccountId, (StagedImport, StagedMessages)>,
    /// Each account's saved imports, oldest first.
    pub(crate) saved: std::collections::BTreeMap<AccountId, Vec<TelegramImportSummary>>,
    /// What each saved import was staged with, by batch, so a chat can be matched again:
    /// the demo builds its messages anew from it.
    pub(crate) kept: std::collections::BTreeMap<String, (StagedImport, StagedMessages)>,
}

/// What a commit did.
#[derive(Debug, Default)]
struct Counts {
    chats: Vec<ChatId>,
    messages: u64,
    media: u64,
    skipped_media: u64,
    too_large_media: u64,
    saved: Vec<TelegramSavedChat>,
}

/// Why a media file was not copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Skipped {
    /// Over [`TELEGRAM_MEDIA_MAX_BYTES`]: its real size.
    TooLarge(u64),
    /// Not in the export, missing, unreadable, not a regular file, or outside the folder.
    Missing,
}

/// Why a commit stopped.
enum Stop {
    /// Answer with this code and message.
    Refused(ErrorCode, String),
    /// The database failed.
    Db(DbError),
}

impl From<DbError> for Stop {
    fn from(err: DbError) -> Self {
        Self::Db(err)
    }
}

/// Where one staged chat's messages go.
#[derive(Debug, Clone)]
enum Target {
    /// A Signal chat the account has, as its row says.
    Signal(NewChat),
    /// A Lunfa-only chat, made if new.
    Local(NewChat),
}

impl Target {
    fn id(&self) -> &ChatId {
        match self {
            Self::Signal(chat) | Self::Local(chat) => &chat.id,
        }
    }
}

/// The Lunfa-only chat for Telegram chat `telegram_id`.
fn local_chat_id(telegram_id: i64) -> ChatId {
    ChatId::new_unchecked(&format!("tg-chat:{telegram_id}"))
}

/// What kind of Lunfa-only chat a Telegram chat becomes.
fn local_kind(kind: TelegramChatKind) -> ChatKind {
    match kind {
        TelegramChatKind::Personal | TelegramChatKind::Bot | TelegramChatKind::Saved => {
            ChatKind::Direct
        }
        TelegramChatKind::Group | TelegramChatKind::Channel => ChatKind::Group,
    }
}

/// A Telegram sender's recipient id: `tg:` and their Telegram id (`user123`,
/// `channel456`), or `tg:unknown`.
fn telegram_sender(message: &TelegramMessage) -> RecipientId {
    let id: String = message
        .sender_id
        .as_deref()
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(64)
        .collect();
    let id = if id.is_empty() {
        "unknown".to_owned()
    } else {
        id
    };
    RecipientId::try_from(format!("tg:{id}").as_str())
        .unwrap_or_else(|_| RecipientId::try_from("tg:unknown").unwrap_or_else(|_| unreachable!()))
}

/// Who wrote `message` once it lands in `target`, and the name to save for them, if
/// they are a Telegram sender.
fn author(
    message: &TelegramMessage,
    target: &Target,
    me: &RecipientId,
) -> (RecipientId, Option<String>) {
    if message.from_me {
        return (me.clone(), None);
    }
    if let Target::Signal(chat) = target
        && chat.kind == ChatKind::Direct
        && let Ok(person) = RecipientId::try_from(chat.id.as_str())
    {
        return (person, None);
    }
    let name = message
        .sender_name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Unknown".to_owned());
    (telegram_sender(message), Some(name))
}

/// The export folder, with links followed, if it can be read.
async fn export_folder(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    tokio::fs::canonicalize(path).await.ok()
}

/// A media file's bytes, if it may be copied: inside `folder` once links are followed,
/// a regular file, and not larger than [`TELEGRAM_MEDIA_MAX_BYTES`].
async fn media_bytes(folder: &Path, relative: &Path) -> Result<Vec<u8>, Skipped> {
    use tokio::io::AsyncReadExt as _;
    let missing = |_| Skipped::Missing;
    let real = tokio::fs::canonicalize(folder.join(relative))
        .await
        .map_err(missing)?;
    if !real.starts_with(folder) {
        tracing::warn!("Telegram import: a media path leaves the export folder; skipped");
        return Err(Skipped::Missing);
    }
    // Before opening: opening a named pipe for reading blocks until a writer comes, and
    // an export (a tar, say) can carry one.
    let before = tokio::fs::metadata(&real).await.map_err(missing)?;
    if !before.is_file() {
        return Err(Skipped::Missing);
    }
    if before.len() > TELEGRAM_MEDIA_MAX_BYTES {
        return Err(Skipped::TooLarge(before.len()));
    }
    let file = tokio::fs::File::open(&real).await.map_err(missing)?;
    // Again on what was opened, in case the path changed in between.
    let meta = file.metadata().await.map_err(missing)?;
    if !meta.is_file() {
        return Err(Skipped::Missing);
    }
    if meta.len() > TELEGRAM_MEDIA_MAX_BYTES {
        return Err(Skipped::TooLarge(meta.len()));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    // Read at most one byte past the cap, in case it grew since.
    file.take(TELEGRAM_MEDIA_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(missing)?;
    let read = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if read > TELEGRAM_MEDIA_MAX_BYTES {
        return Err(Skipped::TooLarge(read));
    }
    Ok(bytes)
}

/// Pushes progress at most every [`PROGRESS_EVERY`], and always at the end.
struct Progress<'a> {
    push: &'a mut dyn FnMut(Event),
    account: AccountId,
    batch: String,
    total: u64,
    done: u64,
    last: tokio::time::Instant,
}

impl Progress<'_> {
    fn advance(&mut self, by: u64) {
        self.done = self.done.saturating_add(by).min(self.total);
        if self.last.elapsed() >= PROGRESS_EVERY || self.done == self.total {
            self.last = tokio::time::Instant::now();
            (self.push)(Event::TelegramCommitting {
                account: self.account.clone(),
                batch: self.batch.clone(),
                done_messages: self.done,
                total_messages: self.total,
            });
        }
    }
}

/// The staged chats that will be saved, with their Telegram chat.
fn chosen(
    staged: &StagedImport,
) -> impl Iterator<Item = (&super::stage::StagedChat, TelegramChat)> {
    staged
        .chats
        .iter()
        .filter(|c| c.choice != TelegramChoice::Skip && c.messages > 0)
        .filter_map(|c| {
            let telegram_id = c.key.parse::<i64>().ok()?;
            Some((
                c,
                TelegramChat {
                    telegram_id,
                    owner: c.owner,
                    kind: c.kind,
                    name: c.name.clone(),
                    messages: Vec::new(),
                    skipped: 0,
                },
            ))
        })
}

/// Why a Telegram chat can't go into a Signal chat of `signal` kind, if it can't. A
/// group's messages in a one-to-one chat would all read as from that one person, and
/// moving them out again couldn't tell the senders apart; a person's chat in a group
/// would read as from strangers to the group.
fn kinds_clash(name: &str, telegram: TelegramChatKind, signal: ChatKind) -> Option<String> {
    let group = matches!(
        telegram,
        TelegramChatKind::Group | TelegramChatKind::Channel
    );
    match (group, signal == ChatKind::Group) {
        (true, false) => Some(format!(
            "{name} is a Telegram group: match it to a Signal group, or keep it in Lunfa only"
        )),
        (false, true) => Some(format!(
            "{name} is a one-to-one Telegram chat: match it to a one-to-one Signal chat, or keep it in Lunfa only"
        )),
        _ => None,
    }
}

/// Why a Telegram chat can't go into the Signal chat `row`, if it can't: a kind that
/// doesn't fit ([`kinds_clash`]), or a message request or blocked chat. Importing into
/// a request would look like an answer to it, and history doesn't belong to a blocked
/// chat.
pub(super) fn target_refused(
    name: &str,
    telegram: TelegramChatKind,
    row: &ChatSummary,
) -> Option<String> {
    if row.request || row.blocked {
        return Some(format!(
            "{} is a message request or blocked: accept it first, or keep {name} in Lunfa only",
            row.title
        ));
    }
    kinds_clash(name, telegram, row.kind)
}

/// Where a staged chat goes, checked against the account's chats. A group goes only to
/// a Signal group and a one-to-one chat only to a one-to-one chat (or Note to Self).
fn target_of(
    choice: &TelegramChoice,
    chat: &TelegramChat,
    signal: &[ChatSummary],
) -> Result<Target, Stop> {
    match choice {
        TelegramChoice::Signal { chat: id } => match signal.iter().find(|c| c.id == *id) {
            Some(row)
                if let Some(why) = target_refused(&chat.name, chat.kind, row)
                    && !row.local_only =>
            {
                Err(Stop::Refused(ErrorCode::NotAllowed, why))
            }
            Some(row) if !row.local_only => Ok(Target::Signal(NewChat {
                id: id.clone(),
                kind: row.kind,
                title: row.title.clone(),
            })),
            _ => Err(Stop::Refused(
                ErrorCode::NotFound,
                format!(
                    "{} was matched to a chat this account no longer has: choose again",
                    chat.name
                ),
            )),
        },
        _ => Ok(Target::Local(NewChat {
            id: local_chat_id(chat.telegram_id),
            kind: local_kind(chat.kind),
            title: if chat.kind == TelegramChatKind::Saved {
                "Saved Messages (Telegram)".to_owned()
            } else {
                chat.name.clone()
            },
        })),
    }
}

/// Saves the staged import `batch` into `db`. On failure removes what it saved; the
/// staging stays.
async fn commit_db<B: Backend>(
    backend: &B,
    db: &AppDb,
    account: &AccountId,
    batch: &str,
    push: &mut dyn FnMut(Event),
    stop: &CancellationToken,
) -> Result<Counts, Stop> {
    let staged = db
        .telegram_staged()
        .await?
        .filter(|s| s.batch == batch)
        .ok_or_else(|| {
            Stop::Refused(
                ErrorCode::NotFound,
                "no such staged Telegram import".to_owned(),
            )
        })?;
    // What an interrupted commit of this batch left behind (the app was closed
    // halfway): its staging is still here, so it starts again from nothing.
    db.remove_telegram_import(batch).await?;
    let saved = save_staged(backend, db, account, &staged, push, stop).await;
    if saved.is_err() {
        // All or nothing, cancelled included.
        if let Err(err) = db.remove_telegram_import(batch).await {
            tracing::warn!(error = %err, "Telegram import: could not undo a failed commit");
        }
    }
    saved
}

/// [`commit_db`]'s work, once the batch is known to be staged.
async fn save_staged<B: Backend>(
    backend: &B,
    db: &AppDb,
    account: &AccountId,
    staged: &StagedImport,
    push: &mut dyn FnMut(Event),
    stop: &CancellationToken,
) -> Result<Counts, Stop> {
    let batch = staged.batch.as_str();
    let signal = backend
        .chats(account)
        .await
        .map_err(|err| Stop::Refused(ErrorCode::Backend, err.message))?;
    let me = match db.me().await? {
        Some(me) => me,
        None => RecipientId::try_from("tg:me").map_err(|_| DbError::Invalid("me"))?,
    };
    let chosen: Vec<_> = chosen(staged).collect();
    let targets = chosen
        .iter()
        .map(|(staged_chat, chat)| target_of(&staged_chat.choice, chat, &signal))
        .collect::<Result<Vec<_>, _>>()?;
    let folder = export_folder(&staged.path).await;
    let mut progress = Progress {
        push,
        account: account.clone(),
        batch: batch.to_owned(),
        total: chosen.iter().map(|(c, _)| c.messages).sum(),
        done: 0,
        last: tokio::time::Instant::now(),
    };
    let mut counts = Counts::default();
    for ((staged_chat, chat), target) in chosen.iter().zip(&targets) {
        let messages = db
            .telegram_staged_messages(batch, &staged_chat.key)
            .await?
            .unwrap_or_default();
        let mut saved_any = false;
        let mut saved_here = 0u64;
        let mut start = 0;
        while start < messages.len() {
            // Between chunks: a cancel undoes everything saved so far (in commit_db).
            if stop.is_cancelled() {
                return Err(Stop::Refused(
                    ErrorCode::Cancelled,
                    "the Telegram import was cancelled".to_owned(),
                ));
            }
            // A chunk: up to CHUNK_MESSAGES, and up to CHUNK_MEDIA_BYTES of media.
            let mut end = start;
            let mut bytes = 0u64;
            let mut files = Vec::new();
            while end < messages.len() && end - start < CHUNK_MESSAGES {
                let message = messages.get(end).ok_or(DbError::Invalid("chunk"))?;
                let data = match (&folder, message.file.as_ref().and_then(|f| f.path.as_ref())) {
                    (Some(folder), Some(path)) => media_bytes(folder, path).await,
                    _ => Err(Skipped::Missing),
                };
                let size = data
                    .as_ref()
                    .map_or(0, |d| u64::try_from(d.len()).unwrap_or(u64::MAX));
                if end > start && bytes.saturating_add(size) > CHUNK_MEDIA_BYTES {
                    break;
                }
                bytes = bytes.saturating_add(size);
                files.push(data);
                end += 1;
            }
            let mut tx = db.batch().await?;
            if !saved_any {
                match target {
                    Target::Local(new) => tx.save_local_chat(new).await?,
                    // Saved already but for a chat the backend knows before the database
                    // does: this saves it, or only its title.
                    Target::Signal(chat) => tx.save_chat(chat).await?,
                }
            }
            for (message, data) in messages
                .get(start..end)
                .unwrap_or_default()
                .iter()
                .zip(files)
            {
                let (author, name) = author(message, target, &me);
                if let Some(name) = name {
                    tx.save_recipient(&author, &name).await?;
                }
                let mut new = message.to_new_message(chat, target.id().clone(), author);
                if let Some(attachment) = new.attachments.first_mut() {
                    match &data {
                        Ok(data) => {
                            attachment.state = AttachmentState::Ready;
                            attachment.size_bytes = u64::try_from(data.len()).unwrap_or(u64::MAX);
                        }
                        // The real size, so the UI can say why it was left out; a file
                        // that isn't there keeps the size the export gives.
                        Err(Skipped::TooLarge(size)) => {
                            attachment.state = AttachmentState::Failed;
                            attachment.size_bytes = *size;
                        }
                        Err(Skipped::Missing) => attachment.state = AttachmentState::Failed,
                    }
                }
                let had_file = message.file.is_some();
                let data = data.ok();
                if tx
                    .save_imported(&new, batch, std::slice::from_ref(&data))
                    .await?
                {
                    counts.messages += 1;
                    saved_here += 1;
                    saved_any = true;
                    match (had_file, &data) {
                        (true, Some(_)) => counts.media += 1,
                        (true, None) => {
                            counts.skipped_media += 1;
                            if new
                                .attachments
                                .first()
                                .is_some_and(|a| a.size_bytes > TELEGRAM_MEDIA_MAX_BYTES)
                            {
                                counts.too_large_media += 1;
                            }
                        }
                        _ => {}
                    }
                }
            }
            tx.commit().await?;
            progress.advance(u64::try_from(end - start).unwrap_or(u64::MAX));
            start = end;
        }
        if saved_any {
            if !counts.chats.contains(target.id()) {
                counts.chats.push(target.id().clone());
            }
            counts.saved.push(TelegramSavedChat {
                key: staged_chat.key.clone(),
                name: staged_chat.name.clone(),
                kind: staged_chat.kind,
                chat: target.id().clone(),
                messages: saved_here,
            });
        }
    }
    let summary = TelegramImportSummary {
        batch: batch.to_owned(),
        imported_at_ms: crate::schedule::now_ms(),
        chats: u64::try_from(counts.chats.len()).unwrap_or(u64::MAX),
        messages: counts.messages,
        saved_chats: counts.saved.clone(),
    };
    db.finish_telegram_import(&summary, &counts.chats).await?;
    Ok(counts)
}

/// The demo's commit: the same choices, kept by the backend in memory. Media are
/// never copied here.
async fn commit_memory<B: Backend>(
    backend: &B,
    memory: &mut TelegramMemory,
    account: &AccountId,
    batch: &str,
    push: &mut dyn FnMut(Event),
) -> Result<Counts, Stop> {
    let Some((staged, data)) = memory
        .staged
        .get(account)
        .filter(|(staged, _)| staged.batch == batch)
        .cloned()
    else {
        return Err(Stop::Refused(
            ErrorCode::NotFound,
            "no such staged Telegram import".to_owned(),
        ));
    };
    let refused =
        |err: crate::backend::BackendError| Stop::Refused(ErrorCode::Backend, err.message);
    let signal = backend.chats(account).await.map_err(refused)?;
    let mut progress = Progress {
        push,
        account: account.clone(),
        batch: batch.to_owned(),
        total: chosen(&staged).map(|(c, _)| c.messages).sum(),
        done: 0,
        last: tokio::time::Instant::now(),
    };
    let mut counts = Counts::default();
    let chats = memory_chats(&staged, &data, &signal, &mut counts, &mut progress)?;
    backend
        .add_imported(account, batch, chats)
        .await
        .map_err(refused)?;
    memory.staged.remove(account);
    memory
        .saved
        .entry(account.clone())
        .or_default()
        .push(TelegramImportSummary {
            batch: batch.to_owned(),
            imported_at_ms: crate::schedule::now_ms(),
            chats: u64::try_from(counts.chats.len()).unwrap_or(u64::MAX),
            messages: counts.messages,
            saved_chats: counts.saved.clone(),
        });
    memory.kept.insert(batch.to_owned(), (staged, data));
    Ok(counts)
}

/// The demo's chats and messages for `staged`, as [`Backend::add_imported`] takes them.
fn memory_chats(
    staged: &StagedImport,
    data: &StagedMessages,
    signal: &[ChatSummary],
    counts: &mut Counts,
    progress: &mut Progress<'_>,
) -> Result<Vec<ImportedChat>, Stop> {
    let mut chats = Vec::new();
    for (staged_chat, chat) in chosen(staged) {
        let target = target_of(&staged_chat.choice, &chat, signal)?;
        let messages: Vec<Message> = data
            .iter()
            .find(|(key, _)| *key == staged_chat.key)
            .map(|(_, messages)| messages.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|m| {
                if let Some(file) = &m.file {
                    counts.skipped_media += 1;
                    if file.size_bytes > TELEGRAM_MEDIA_MAX_BYTES {
                        counts.too_large_media += 1;
                    }
                }
                Message {
                    id: m.id_in(&chat),
                    chat: target.id().clone(),
                    from_me: m.from_me,
                    sender_name: (!m.from_me).then(|| m.sender_name.clone()).flatten(),
                    text: m.body.clone(),
                    sent_at_ms: m.sent_at_ms,
                    status: None,
                    // The demo keeps no bytes: each file is listed as not imported, as
                    // the database path lists a file the export left out.
                    attachments: m
                        .file
                        .iter()
                        .filter_map(|file| {
                            Some(AttachmentSummary {
                                id: AttachmentId::try_from("0").ok()?,
                                content_type: file.content_type.clone(),
                                size_bytes: file.size_bytes,
                                width: file.width,
                                height: file.height,
                                blurhash: None,
                                file_name: file.file_name.clone(),
                                voice_note: file.voice_note,
                                gif: false,
                                state: AttachmentState::Failed,
                            })
                        })
                        .collect(),
                    extras: MessageExtras {
                        kind: m.kind,
                        edited_at_ms: m.edited_at_ms,
                        imported_from: Some("telegram".to_owned()),
                        ..MessageExtras::default()
                    },
                }
            })
            .collect();
        let row = match &target {
            Target::Signal(chat) => signal
                .iter()
                .find(|c| c.id == chat.id)
                .cloned()
                .ok_or_else(|| {
                    Stop::Refused(ErrorCode::NotFound, format!("no chat {}", chat.id))
                })?,
            Target::Local(new) => ChatSummary {
                id: new.id.clone(),
                kind: new.kind,
                title: new.title.clone(),
                last_message_preview: messages.last().map(|m| m.text.clone()),
                last_activity_ms: messages.last().map_or(0, |m| m.sent_at_ms),
                unread_count: 0,
                muted_until_ms: None,
                draft: None,
                scroll_anchor: None,
                request: false,
                blocked: false,
                expire_timer_s: None,
                local_only: true,
                send_blocked: None,
            },
        };
        let saved = u64::try_from(messages.len()).unwrap_or(u64::MAX);
        counts.messages += saved;
        progress.advance(saved);
        if !counts.chats.contains(&row.id) {
            counts.chats.push(row.id.clone());
        }
        counts.saved.push(TelegramSavedChat {
            key: staged_chat.key.clone(),
            name: staged_chat.name.clone(),
            kind: staged_chat.kind,
            chat: row.id.clone(),
            messages: saved,
        });
        chats.push(ImportedChat {
            chat: row,
            messages,
        });
    }
    Ok(chats)
}

/// Where staged and saved imports are kept, for one account.
pub(crate) enum ImportStore<'a> {
    /// The account's app database.
    Db(&'a AppDb),
    /// Memory, for the demo and fake backends.
    Memory(&'a mut TelegramMemory),
}

/// Answers [`Command::CommitTelegramImport`](crate::Command::CommitTelegramImport):
/// pushes progress, then each touched chat's row, then answers.
pub(crate) async fn commit<B: Backend>(
    backend: &B,
    store: ImportStore<'_>,
    request_id: RequestId,
    account: AccountId,
    batch: String,
    push: &mut dyn FnMut(Event),
    stop: &CancellationToken,
) -> Event {
    let done = match store {
        ImportStore::Db(db) => match commit_db(backend, db, &account, &batch, push, stop).await {
            Ok(counts) => {
                for chat in &counts.chats {
                    match db.chat(chat).await {
                        Ok(Some(row)) => push(Event::ChatUpdated {
                            account: account.clone(),
                            chat: row,
                        }),
                        Ok(None) => {}
                        Err(err) => tracing::warn!(error = %err, "could not read a chat row"),
                    }
                }
                Ok(counts)
            }
            Err(stop) => Err(stop),
        },
        ImportStore::Memory(memory) => {
            let done = commit_memory(backend, memory, &account, &batch, push).await;
            if let Ok(counts) = &done {
                push_rows(backend, &account, &counts.chats, push).await;
            }
            done
        }
    };
    match done {
        Ok(counts) => {
            tracing::info!(%account, messages = counts.messages, "Telegram import saved");
            Event::TelegramImported {
                request_id,
                account,
                batch,
                chats: u64::try_from(counts.chats.len()).unwrap_or(u64::MAX),
                messages: counts.messages,
                media: counts.media,
                skipped_media: counts.skipped_media,
                too_large_media: counts.too_large_media,
            }
        }
        Err(stop) => stopped(request_id, stop),
    }
}

/// Answers [`Command::ListTelegramImports`](crate::Command::ListTelegramImports).
pub(crate) async fn list(
    store: ImportStore<'_>,
    request_id: RequestId,
    account: AccountId,
) -> Event {
    let imports = match store {
        ImportStore::Db(db) => match db.telegram_imports().await {
            Ok(imports) => imports,
            Err(err) => return stopped(request_id, Stop::Db(err)),
        },
        ImportStore::Memory(memory) => {
            let mut imports = memory.saved.get(&account).cloned().unwrap_or_default();
            imports.reverse();
            imports
        }
    };
    Event::TelegramImports {
        request_id,
        account,
        imports,
    }
}

/// Answers [`Command::RemoveTelegramImport`](crate::Command::RemoveTelegramImport):
/// pushes each touched chat's row (or its removal), then answers.
pub(crate) async fn remove<B: Backend>(
    backend: &B,
    store: ImportStore<'_>,
    request_id: RequestId,
    account: AccountId,
    batch: String,
    push: &mut dyn FnMut(Event),
) -> Event {
    let removed = match store {
        ImportStore::Db(db) => match db.remove_telegram_import(&batch).await {
            Ok(removed) => {
                for chat in &removed.changed {
                    if let Ok(Some(row)) = db.chat(chat).await {
                        push(Event::ChatUpdated {
                            account: account.clone(),
                            chat: row,
                        });
                    }
                }
                removed
            }
            Err(err) => return stopped(request_id, Stop::Db(err)),
        },
        ImportStore::Memory(memory) => {
            let removed: RemovedImport = match backend.remove_imported(&account, &batch).await {
                Ok(removed) => removed,
                Err(err) => {
                    return stopped(request_id, Stop::Refused(ErrorCode::Backend, err.message));
                }
            };
            if let Some(saved) = memory.saved.get_mut(&account) {
                saved.retain(|s| s.batch != batch);
            }
            push_rows(backend, &account, &removed.changed, push).await;
            removed
        }
    };
    for chat in removed.removed {
        push(Event::ChatRemoved {
            account: account.clone(),
            chat,
        });
    }
    Event::TelegramImportRemoved {
        request_id,
        account,
        batch,
        messages: removed.messages,
    }
}

/// Answers [`Command::SetTelegramImportMatch`](crate::Command::SetTelegramImportMatch):
/// moves one saved chat's messages where `choice` says, pushes the rows that changed
/// (or their removal), then answers.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn rematch<B: Backend>(
    backend: &B,
    store: ImportStore<'_>,
    request_id: RequestId,
    account: AccountId,
    batch: String,
    key: String,
    choice: TelegramChoice,
    push: &mut dyn FnMut(Event),
) -> Event {
    let not_found = || {
        stopped(
            request_id,
            Stop::Refused(
                ErrorCode::NotFound,
                "no such chat in that saved Telegram import".to_owned(),
            ),
        )
    };
    let signal = match backend.chats(&account).await {
        Ok(signal) => signal,
        Err(err) => return stopped(request_id, Stop::Refused(ErrorCode::Backend, err.message)),
    };
    let moved = match store {
        ImportStore::Db(db) => {
            let saved = match db.telegram_saved_chats(&batch, Some(&key)).await {
                Ok(mut saved) => match saved.pop() {
                    Some(saved) => saved,
                    None => return not_found(),
                },
                Err(err) => return stopped(request_id, Stop::Db(err)),
            };
            let Ok(telegram_id) = key.parse::<i64>() else {
                return not_found();
            };
            let chat = TelegramChat {
                telegram_id,
                owner: None,
                kind: saved.kind,
                name: saved.name,
                messages: Vec::new(),
                skipped: 0,
            };
            let to = match choice {
                TelegramChoice::Skip => None,
                ref choice => match target_of(choice, &chat, &signal) {
                    Ok(Target::Signal(row)) => {
                        let peer = (row.kind == ChatKind::Direct)
                            .then(|| RecipientId::try_from(row.id.as_str()).ok())
                            .flatten();
                        Some(ChatMove {
                            chat: row,
                            local: false,
                            peer,
                        })
                    }
                    Ok(Target::Local(row)) => Some(ChatMove {
                        chat: row,
                        local: true,
                        peer: None,
                    }),
                    Err(stop) => return stopped(request_id, stop),
                },
            };
            match db.move_telegram_chat(&batch, &key, to.as_ref()).await {
                Ok(Some(moved)) => {
                    for chat in &moved.changed {
                        if let Ok(Some(row)) = db.chat(chat).await {
                            push(Event::ChatUpdated {
                                account: account.clone(),
                                chat: row,
                            });
                        }
                    }
                    (moved, to.map(|to| to.chat.id))
                }
                Ok(None) => return not_found(),
                Err(err) => return stopped(request_id, Stop::Db(err)),
            }
        }
        ImportStore::Memory(memory) => {
            match rematch_memory(backend, memory, &account, &batch, &key, &choice, &signal).await {
                Ok(Some((moved, to))) => {
                    push_rows(backend, &account, &moved.changed, push).await;
                    (moved, to)
                }
                Ok(None) => return not_found(),
                Err(stop) => return stopped(request_id, stop),
            }
        }
    };
    let (moved, to) = moved;
    for chat in moved.removed {
        push(Event::ChatRemoved {
            account: account.clone(),
            chat,
        });
    }
    Event::TelegramImportMatchSet {
        request_id,
        account,
        batch,
        chat: key,
        moved_to: to,
        messages: moved.messages,
        not_moved: moved.not_moved,
    }
}

/// The demo's [`rematch`]: the import is taken out and saved again with the new choice.
async fn rematch_memory<B: Backend>(
    backend: &B,
    memory: &mut TelegramMemory,
    account: &AccountId,
    batch: &str,
    key: &str,
    choice: &TelegramChoice,
    signal: &[ChatSummary],
) -> Result<Option<(RemovedImport, Option<ChatId>)>, Stop> {
    let refused =
        |err: crate::backend::BackendError| Stop::Refused(ErrorCode::Backend, err.message);
    let Some((mut staged, data)) = memory.kept.get(batch).cloned() else {
        return Ok(None);
    };
    let Some(index) = staged
        .chats
        .iter()
        .position(|c| c.key == key && c.choice != TelegramChoice::Skip)
    else {
        return Ok(None);
    };
    if let Some(row) = staged.chats.get_mut(index) {
        row.choice = choice.clone();
    }
    // Checked before anything is taken out.
    let mut counts = Counts::default();
    let mut ignore = |_: Event| {};
    let mut progress = Progress {
        push: &mut ignore,
        account: account.clone(),
        batch: batch.to_owned(),
        total: 0,
        done: 0,
        last: tokio::time::Instant::now(),
    };
    let chats = memory_chats(&staged, &data, signal, &mut counts, &mut progress)?;
    let mut moved = backend
        .remove_imported(account, batch)
        .await
        .map_err(refused)?;
    backend
        .add_imported(account, batch, chats)
        .await
        .map_err(refused)?;
    let to = counts
        .saved
        .iter()
        .find(|s| s.key == key)
        .map(|s| s.chat.clone());
    // The chats that came back are rows that changed, not ones that went.
    moved.removed.retain(|chat| !counts.chats.contains(chat));
    for chat in &counts.chats {
        if !moved.changed.contains(chat) {
            moved.changed.push(chat.clone());
        }
    }
    moved.messages = staged.chats.get(index).map_or(0, |c| c.messages);
    if let Some(saved) = memory.saved.get_mut(account)
        && let Some(summary) = saved.iter_mut().find(|s| s.batch == batch)
    {
        summary.chats = u64::try_from(counts.chats.len()).unwrap_or(u64::MAX);
        summary.messages = counts.messages;
        summary.saved_chats = counts.saved;
    }
    memory.kept.insert(batch.to_owned(), (staged, data));
    Ok(Some((moved, to)))
}

/// Pushes the backend's rows for `chats`.
async fn push_rows<B: Backend>(
    backend: &B,
    account: &AccountId,
    chats: &[ChatId],
    push: &mut dyn FnMut(Event),
) {
    match backend.chats(account).await {
        Ok(rows) => {
            for row in rows.into_iter().filter(|r| chats.contains(&r.id)) {
                push(Event::ChatUpdated {
                    account: account.clone(),
                    chat: row,
                });
            }
        }
        Err(err) => tracing::warn!(error = %err.message, "could not read the chat rows"),
    }
}

fn stopped(request_id: RequestId, stop: Stop) -> Event {
    let (code, message) = match stop {
        Stop::Refused(code, message) => (code, message),
        Stop::Db(err) => {
            tracing::warn!(error = %err, "Telegram import: app database failed");
            (
                ErrorCode::Backend,
                "could not use the app database".to_owned(),
            )
        }
    };
    Event::Error {
        request_id: Some(request_id),
        code,
        message,
    }
}

#[cfg(test)]
mod tests;
