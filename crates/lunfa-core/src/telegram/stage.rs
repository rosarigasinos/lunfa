//! Staging a Telegram import (#81): an export is read into a staging area, each
//! Telegram chat gets a suggested Signal chat, and the user confirms or changes each
//! match. Nothing lands in any chat here; committing comes later.
//!
//! Defaults (the coordinator's call on 24/12, easy to change): a phone-number match and
//! Saved Messages → Note to Self are pre-selected; a name-only match is only suggested;
//! everything else, groups, channels and bots included, goes to a local read-only chat.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::commit::{self, ImportStore, TelegramMemory};
use super::{
    TELEGRAM_EXPORT_MAX_BYTES, TelegramChat, TelegramChatKind, TelegramError, TelegramExport,
    TelegramMessage, TelegramPerson, parse_export,
};
use crate::api::{Command, ErrorCode, Event};
use crate::backend::Backend;
use crate::chat::{ChatId, ChatKind, ChatSummary};
use crate::db::{AppDb, DbError};
use crate::ids::{AccountId, RequestId};

/// The path that stages the built-in made-up export, in the demo only.
pub const DEMO_TELEGRAM_PATH: &str = "demo:telegram";
/// The most characters of each preview line.
pub const TELEGRAM_PREVIEW_CHARS: usize = 80;
/// How many of a chat's last messages its preview shows.
pub const TELEGRAM_PREVIEW_LINES: usize = 2;

/// Where a Telegram chat's messages go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum TelegramChoice {
    /// Into this Signal chat, beside its messages, by time.
    Signal {
        /// The chat.
        chat: ChatId,
    },
    /// Into a chat of its own that only Lunfa shows, read only.
    Local,
    /// Not imported.
    Skip,
}

/// Why a Signal chat was suggested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchReason {
    /// The Telegram contact's phone number is the Signal contact's.
    Phone,
    /// Only the name is the same: shown, not pre-selected.
    Name,
    /// Saved Messages and Note to Self.
    NoteToSelf,
}

/// One Telegram chat in the staging area, as the import screen shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedChat {
    /// The Telegram chat's id, as text: what `set_telegram_match` names.
    pub key: String,
    /// Its name in Telegram.
    pub name: String,
    /// Its kind in Telegram.
    pub kind: TelegramChatKind,
    /// The Telegram account that exported it ([`TelegramChat::owner`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<i64>,
    /// How many messages would be imported.
    pub messages: u64,
    /// How many of them carry a photo or file.
    pub media: u64,
    /// The size of those files, as far as the export says.
    pub media_bytes: u64,
    /// Its oldest message's time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_ms: Option<u64>,
    /// Its newest message's time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ms: Option<u64>,
    /// Its last few messages' text, oldest first, each cut at
    /// [`TELEGRAM_PREVIEW_CHARS`] with "…", to help confirm a match.
    pub preview: Vec<String>,
    /// The Signal chat that seems to be the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<ChatId>,
    /// Why it was suggested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_by: Option<MatchReason>,
    /// Where its messages go. It starts on the suggestion when a phone number or Note
    /// to Self matched, on [`TelegramChoice::Skip`] for a chat with nothing to import,
    /// and on [`TelegramChoice::Local`] otherwise.
    pub choice: TelegramChoice,
}

/// A staged import: what the export holds, and the choices so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedImport {
    /// Its id. Opaque.
    pub batch: String,
    /// The export folder, read again for media at commit.
    pub path: PathBuf,
    /// The chats, newest activity first.
    pub chats: Vec<StagedChat>,
    /// Messages that won't be imported: unreadable, or nothing Lunfa can show (polls,
    /// locations, games).
    pub skipped_messages: u64,
    /// Chats that could not be read at all.
    pub skipped_chats: u64,
}

/// What [`stage`] keeps for each chat besides its row: its messages, for the commit.
pub type StagedMessages = Vec<(String, Vec<TelegramMessage>)>;

/// Turns an export into staged chats with their suggested matches.
///
/// `signal` is the account's chats, `phones` its contacts' phone numbers by their
/// direct chat (any format: digits are compared).
#[must_use]
pub fn stage(
    batch: String,
    path: PathBuf,
    export: TelegramExport,
    signal: &[ChatSummary],
    phones: &[(ChatId, String)],
) -> (StagedImport, StagedMessages) {
    let mut chats = Vec::with_capacity(export.chats.len());
    let mut data = Vec::with_capacity(export.chats.len());
    let mut skipped_messages = 0u64;
    for chat in export.chats {
        skipped_messages = skipped_messages.saturating_add(chat.skipped);
        let (suggestion, suggested_by) = match suggest(&chat, &export.contacts, signal, phones) {
            // Never a message request or a blocked chat: importing would accept it.
            (Some(id), _)
                if signal
                    .iter()
                    .any(|c| c.id == id && (c.request || c.blocked)) =>
            {
                (None, None)
            }
            found => found,
        };
        let choice = match (suggested_by, &suggestion) {
            // Nothing to bring over: a local chat would only be an empty row.
            _ if chat.messages.is_empty() => TelegramChoice::Skip,
            (Some(MatchReason::Phone | MatchReason::NoteToSelf), Some(id)) => {
                TelegramChoice::Signal { chat: id.clone() }
            }
            _ => TelegramChoice::Local,
        };
        let key = chat.telegram_id.to_string();
        chats.push(StagedChat {
            key: key.clone(),
            name: chat.name.clone(),
            kind: chat.kind,
            owner: chat.owner,
            messages: u64::try_from(chat.messages.len()).unwrap_or(u64::MAX),
            media: u64::try_from(chat.messages.iter().filter(|m| m.file.is_some()).count())
                .unwrap_or(u64::MAX),
            media_bytes: chat
                .messages
                .iter()
                .filter_map(|m| m.file.as_ref())
                .fold(0u64, |sum, f| sum.saturating_add(f.size_bytes)),
            first_ms: chat.messages.first().map(|m| m.sent_at_ms),
            last_ms: chat.messages.last().map(|m| m.sent_at_ms),
            preview: preview(&chat),
            suggestion,
            suggested_by,
            choice,
        });
        data.push((key, chat.messages));
    }
    chats.sort_by(|a, b| b.last_ms.cmp(&a.last_ms).then_with(|| a.key.cmp(&b.key)));
    (
        StagedImport {
            batch,
            path,
            chats,
            skipped_messages,
            skipped_chats: export.skipped_chats,
        },
        data,
    )
}

/// The Signal chat that seems to be this Telegram chat, and why.
fn suggest(
    chat: &TelegramChat,
    contacts: &[TelegramPerson],
    signal: &[ChatSummary],
    phones: &[(ChatId, String)],
) -> (Option<ChatId>, Option<MatchReason>) {
    match chat.kind {
        TelegramChatKind::Saved => {
            let note = signal.iter().find(|c| c.kind == ChatKind::NoteToSelf);
            return match note {
                Some(note) => (Some(note.id.clone()), Some(MatchReason::NoteToSelf)),
                None => (None, None),
            };
        }
        TelegramChatKind::Personal => {}
        // Groups, channels and bots stay local.
        _ => return (None, None),
    }
    // Their phone number: the contact with this user id, or the only one by this name.
    let by_id = contacts
        .iter()
        .find(|c| c.telegram_id == Some(chat.telegram_id));
    let contact =
        by_id.or_else(|| only(contacts.iter().filter(|c| same_name(&c.name, &chat.name))));
    if let Some(number) = contact.and_then(|c| c.phone.as_deref()).map(digits)
        && !number.is_empty()
    {
        let found = only(phones.iter().filter(|(_, p)| digits(p) == number));
        if let Some((id, _)) = found {
            return (Some(id.clone()), Some(MatchReason::Phone));
        }
    }
    let named = only(
        signal
            .iter()
            .filter(|c| c.kind == ChatKind::Direct && same_name(&c.title, &chat.name)),
    );
    match named {
        Some(found) => (Some(found.id.clone()), Some(MatchReason::Name)),
        None => (None, None),
    }
}

/// The one item, or `None` for none or several.
fn only<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

fn digits(text: &str) -> String {
    text.chars().filter(char::is_ascii_digit).collect()
}

/// Names compared without case, accents or extra spaces.
fn same_name(a: &str, b: &str) -> bool {
    let a = fold(a);
    !a.is_empty() && a == fold(b)
}

fn fold(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    use unicode_normalization::char::is_combining_mark;
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

fn preview(chat: &TelegramChat) -> Vec<String> {
    let mut lines: Vec<String> = chat
        .messages
        .iter()
        .rev()
        .filter(|m| m.kind == crate::chat::MessageKind::Text && !m.body.trim().is_empty())
        .take(TELEGRAM_PREVIEW_LINES)
        .map(|m| cut(m.body.trim()))
        .collect();
    lines.reverse();
    lines
}

fn cut(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    let mut chars = line.chars();
    let head: String = chars.by_ref().take(TELEGRAM_PREVIEW_CHARS).collect();
    if chars.next().is_some() || line.len() < text.len() {
        format!("{}…", head.trim_end())
    } else {
        head
    }
}

/// Where staged imports are kept: the account's app database, or memory for the demo.
pub(crate) enum StagingStore<'a> {
    /// Encrypted, like the rest of the database.
    Db(&'a AppDb),
    /// The demo and fake backends.
    Memory(&'a mut TelegramMemory),
}

impl<'a> StagingStore<'a> {
    /// The same store, for saving and removing imports.
    fn imports(self) -> ImportStore<'a> {
        match self {
            Self::Db(db) => ImportStore::Db(db),
            Self::Memory(memory) => ImportStore::Memory(memory),
        }
    }
}

impl StagingStore<'_> {
    /// Keeps `staged` as the account's one staged import, replacing any other.
    pub(crate) async fn replace(
        &mut self,
        account: &AccountId,
        staged: StagedImport,
        data: StagedMessages,
    ) -> Result<(), DbError> {
        match self {
            Self::Db(db) => db.save_telegram_staged(&staged, &data).await,
            Self::Memory(memory) => {
                memory.staged.insert(account.clone(), (staged, data));
                Ok(())
            }
        }
    }

    /// The account's staged import, if any.
    pub(crate) async fn get(&self, account: &AccountId) -> Result<Option<StagedImport>, DbError> {
        match self {
            Self::Db(db) => db.telegram_staged().await,
            Self::Memory(memory) => {
                Ok(memory.staged.get(account).map(|(staged, _)| staged.clone()))
            }
        }
    }

    /// Sets one chat's choice. `None` if the batch or chat is not there.
    pub(crate) async fn set_choice(
        &mut self,
        account: &AccountId,
        batch: &str,
        key: &str,
        choice: &TelegramChoice,
    ) -> Result<Option<StagedChat>, DbError> {
        match self {
            Self::Db(db) => db.set_telegram_choice(batch, key, choice).await,
            Self::Memory(memory) => Ok(memory
                .staged
                .get_mut(account)
                .filter(|(staged, _)| staged.batch == batch)
                .and_then(|(staged, _)| staged.chats.iter_mut().find(|c| c.key == key))
                .map(|chat| {
                    chat.choice = choice.clone();
                    chat.clone()
                })),
        }
    }

    /// Drops the batch, if it is there.
    pub(crate) async fn discard(
        &mut self,
        account: &AccountId,
        batch: &str,
    ) -> Result<(), DbError> {
        match self {
            Self::Db(db) => db.discard_telegram_staged(batch).await,
            Self::Memory(memory) => {
                if memory
                    .staged
                    .get(account)
                    .is_some_and(|(staged, _)| staged.batch == batch)
                {
                    memory.staged.remove(account);
                }
                Ok(())
            }
        }
    }
}

/// The batch id of the demo's staged import (memory only), so the API examples can
/// name it.
pub const DEMO_TELEGRAM_BATCH: &str = "tg-demo";
/// How often reading an export pushes [`Event::TelegramStaging`].
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(250);
/// How much of `result.json` is read at a time.
const READ_CHUNK: usize = 1024 * 1024;

/// Answers the Telegram staging commands, for `store`'s account. `progress` gets the
/// pushed [`Event::TelegramStaging`].
pub(crate) async fn handle<B: Backend>(
    backend: &B,
    mut store: StagingStore<'_>,
    command: Command,
    progress: &mut dyn FnMut(Event),
) -> Event {
    let request_id = command.request_id();
    let error = |code, message: String| Event::Error {
        request_id: Some(request_id),
        code,
        message,
    };
    let db_error = |err: DbError| {
        tracing::warn!(error = %err, "Telegram staging: app database failed");
        error(
            ErrorCode::Backend,
            "could not use the app database".to_owned(),
        )
    };
    match command {
        Command::StageTelegramImport { account, path, .. } => {
            let (json, folder) = if path == DEMO_TELEGRAM_PATH && backend.server().is_none() {
                (DEMO_TELEGRAM_EXPORT.as_bytes().to_vec(), PathBuf::new())
            } else {
                let folder = PathBuf::from(&path);
                match read_with_progress(&account, &folder, progress).await {
                    Ok(json) => (json, folder),
                    Err(err) => return refused(request_id, &err),
                }
            };
            let export = match tokio::task::spawn_blocking(move || parse_export(&json)).await {
                Ok(Ok(export)) => export,
                Ok(Err(err)) => return refused(request_id, &err),
                Err(_) => return error(ErrorCode::Backend, "reading the export failed".to_owned()),
            };
            let signal = match backend.chats(&account).await {
                Ok(chats) => chats,
                Err(err) => return error(ErrorCode::Backend, err.message),
            };
            let phones = backend
                .contact_phones(&account)
                .await
                .unwrap_or_else(|err| {
                    tracing::warn!(%account, error = %err.message, "no phone numbers to match by");
                    Vec::new()
                });
            let batch = if matches!(store, StagingStore::Memory(_)) {
                DEMO_TELEGRAM_BATCH.to_owned()
            } else {
                format!("tg-{}", crate::schedule::now_ms())
            };
            let (staged, data) = stage(batch, folder, export, &signal, &phones);
            tracing::info!(%account, chats = staged.chats.len(), "Telegram export staged");
            if let Err(err) = store.replace(&account, staged.clone(), data).await {
                return db_error(err);
            }
            staged_event(request_id, account, staged)
        }
        Command::GetTelegramStaged { account, .. } => match store.get(&account).await {
            Ok(Some(staged)) => staged_event(request_id, account, staged),
            Ok(None) => error(
                ErrorCode::NotFound,
                "no Telegram import is staged".to_owned(),
            ),
            Err(err) => db_error(err),
        },
        Command::SetTelegramMatch {
            account,
            batch,
            chat,
            choice,
            ..
        } => {
            if let TelegramChoice::Signal { chat: target } = &choice {
                let row = match backend.chats(&account).await {
                    Ok(chats) => match chats.into_iter().find(|c| c.id == *target) {
                        Some(row) => row,
                        None => return error(ErrorCode::NotFound, format!("no chat {target}")),
                    },
                    Err(err) => return error(ErrorCode::Backend, err.message),
                };
                let staged = match store.get(&account).await {
                    Ok(staged) => staged,
                    Err(err) => return db_error(err),
                };
                let clash = staged
                    .as_ref()
                    .filter(|s| s.batch == batch)
                    .and_then(|s| s.chats.iter().find(|c| c.key == chat))
                    .and_then(|c| super::commit::target_refused(&c.name, c.kind, &row));
                if let Some(why) = clash {
                    return error(ErrorCode::NotAllowed, why);
                }
            }
            match store.set_choice(&account, &batch, &chat, &choice).await {
                Ok(Some(row)) => Event::TelegramMatchSet {
                    request_id,
                    account,
                    batch,
                    chat: row,
                },
                Ok(None) => error(
                    ErrorCode::NotFound,
                    "no such staged Telegram chat".to_owned(),
                ),
                Err(err) => db_error(err),
            }
        }
        Command::CommitTelegramImport { account, batch, .. } => {
            commit::commit(
                backend,
                store.imports(),
                request_id,
                account,
                batch,
                progress,
                // Alone, nothing can cancel it: the running core can.
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
        }
        Command::ListTelegramImports { account, .. } => {
            commit::list(store.imports(), request_id, account).await
        }
        Command::SetTelegramImportMatch {
            account,
            batch,
            chat,
            choice,
            ..
        } => {
            commit::rematch(
                backend,
                store.imports(),
                request_id,
                account,
                batch,
                chat,
                choice,
                progress,
            )
            .await
        }
        Command::RemoveTelegramImport { account, batch, .. } => {
            commit::remove(
                backend,
                store.imports(),
                request_id,
                account,
                batch,
                progress,
            )
            .await
        }
        Command::DiscardTelegramImport { account, batch, .. } => {
            match store.discard(&account, &batch).await {
                Ok(()) => Event::TelegramImportDiscarded {
                    request_id,
                    account,
                    batch,
                },
                Err(err) => db_error(err),
            }
        }
        _ => error(
            ErrorCode::InvalidCommand,
            "not a Telegram command".to_owned(),
        ),
    }
}

/// The account a Telegram staging command is for, if it is one.
pub(crate) fn account_of(command: &Command) -> Option<&AccountId> {
    match command {
        Command::StageTelegramImport { account, .. }
        | Command::GetTelegramStaged { account, .. }
        | Command::SetTelegramMatch { account, .. }
        | Command::CommitTelegramImport { account, .. }
        | Command::SetTelegramImportMatch { account, .. }
        | Command::ListTelegramImports { account, .. }
        | Command::RemoveTelegramImport { account, .. }
        | Command::DiscardTelegramImport { account, .. } => Some(account),
        _ => None,
    }
}

fn staged_event(request_id: RequestId, account: AccountId, staged: StagedImport) -> Event {
    Event::TelegramStaged {
        request_id,
        account,
        batch: staged.batch,
        chats: staged.chats,
        skipped_messages: staged.skipped_messages,
        skipped_chats: staged.skipped_chats,
    }
}

fn refused(request_id: RequestId, err: &TelegramError) -> Event {
    let code = match err {
        TelegramError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => ErrorCode::NotFound,
        TelegramError::Io(_) => ErrorCode::Backend,
        TelegramError::TooLarge => ErrorCode::TooLarge,
        TelegramError::NotAnExport => ErrorCode::InvalidCommand,
    };
    Event::Error {
        request_id: Some(request_id),
        code,
        message: err.to_string(),
    }
}

/// Reads `folder/result.json` with progress, under the size cap.
async fn read_with_progress(
    account: &AccountId,
    folder: &std::path::Path,
    progress: &mut dyn FnMut(Event),
) -> Result<Vec<u8>, TelegramError> {
    use tokio::io::AsyncReadExt as _;
    let mut file = tokio::fs::File::open(folder.join(super::TELEGRAM_EXPORT_FILE)).await?;
    let total = file.metadata().await?.len();
    if total > TELEGRAM_EXPORT_MAX_BYTES {
        return Err(TelegramError::TooLarge);
    }
    let mut json = Vec::with_capacity(usize::try_from(total).unwrap_or(0));
    let mut chunk = vec![0u8; READ_CHUNK];
    let mut last = tokio::time::Instant::now();
    loop {
        let n = file.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        json.extend_from_slice(chunk.get(..n).unwrap_or_default());
        let done = u64::try_from(json.len()).unwrap_or(u64::MAX);
        if done > TELEGRAM_EXPORT_MAX_BYTES {
            return Err(TelegramError::TooLarge);
        }
        if last.elapsed() >= PROGRESS_EVERY {
            last = tokio::time::Instant::now();
            progress(Event::TelegramStaging {
                account: account.clone(),
                done_bytes: done,
                total_bytes: total,
            });
        }
    }
    progress(Event::TelegramStaging {
        account: account.clone(),
        done_bytes: u64::try_from(json.len()).unwrap_or(u64::MAX),
        total_bytes: total,
    });
    Ok(json)
}

/// A made-up export for the demo and its tests: one chat matched by phone, one by name
/// only, a group, Saved Messages and a channel. Never a real person's data.
pub const DEMO_TELEGRAM_EXPORT: &str = r#"{
  "personal_information": {"user_id": 9000, "first_name": "Demo", "last_name": ""},
  "contacts": {"list": [
    {"user_id": 9001, "first_name": "Sofía", "last_name": "", "phone_number": "+54 9 11 5555 0001"}
  ]},
  "chats": {"list": [
    {"name": "Sofía", "type": "personal_chat", "id": 9001, "messages": [
      {"id": 1, "type": "message", "date_unixtime": "1640995200", "from": "Sofía",
       "from_id": "user9001", "text": "¡Feliz año! 🎆"},
      {"id": 2, "type": "message", "date_unixtime": "1640995300", "from": "Demo",
       "from_id": "user9000", "text": "¡Igualmente! ¿Nos vemos el domingo?"},
      {"id": 3, "type": "message", "date_unixtime": "1640995400", "from": "Sofía",
       "from_id": "user9001", "photo": "photos/photo_1.jpg", "photo_file_size": 120000,
       "width": 1280, "height": 960, "text": ""}
    ]},
    {"name": "Martín", "type": "personal_chat", "id": 9002, "messages": [
      {"id": 4, "type": "message", "date_unixtime": "1650000000", "from": "Martín",
       "from_id": "user9002", "text": "¿Traés el carbón para el asado?"}
    ]},
    {"name": "Los del fútbol", "type": "private_supergroup", "id": 9003, "messages": [
      {"id": 5, "type": "service", "date_unixtime": "1600000000", "actor": "Martín",
       "actor_id": "user9002", "action": "create_group", "text": ""},
      {"id": 6, "type": "message", "date_unixtime": "1600000100", "from": "Martín",
       "from_id": "user9002", "text": "Jueves 21 h, cancha 3"},
      {"id": 7, "type": "message", "date_unixtime": "1600000200", "from": "Martín",
       "from_id": "user9002", "poll": {"question": "¿Venís?"}, "text": ""}
    ]},
    {"type": "saved_messages", "id": 9000, "messages": [
      {"id": 8, "type": "message", "date_unixtime": "1620000000", "from": "Demo",
       "from_id": "user9000", "text": "Lista: harina 000, levadura, sal"}
    ]},
    {"name": "Noticias", "type": "public_channel", "id": 9004, "messages": []}
  ]}
}"#;

/// The demo's contacts' phone numbers, by their Signal chat: the demo's Sofía has the
/// demo export's Sofía's number.
pub(crate) fn demo_phones() -> Vec<(ChatId, String)> {
    vec![(
        ChatId::new_unchecked(crate::fake::DEMO_ATTACHMENT_CHAT),
        "+5491155550001".to_owned(),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::parse_export;

    use crate::fake::summary;

    fn signal() -> Vec<ChatSummary> {
        vec![
            summary("aci:sofia", ChatKind::Direct, "Sofi"),
            summary("aci:martin", ChatKind::Direct, "martin"),
            summary("note", ChatKind::NoteToSelf, "Note to Self"),
        ]
    }

    fn staged() -> StagedImport {
        let export = parse_export(DEMO_TELEGRAM_EXPORT.as_bytes()).unwrap();
        let phones = vec![(
            ChatId::try_from("aci:sofia").unwrap(),
            "5491155550001".to_owned(),
        )];
        stage("b1".into(), PathBuf::from("x"), export, &signal(), &phones).0
    }

    fn chat<'a>(staged: &'a StagedImport, key: &str) -> &'a StagedChat {
        staged.chats.iter().find(|c| c.key == key).unwrap()
    }

    #[test]
    fn a_phone_match_is_chosen_a_name_match_only_suggested() {
        let staged = staged();
        let sofia = chat(&staged, "9001");
        assert_eq!(sofia.suggested_by, Some(MatchReason::Phone));
        assert_eq!(
            sofia.choice,
            TelegramChoice::Signal {
                chat: ChatId::try_from("aci:sofia").unwrap()
            }
        );
        let martin = chat(&staged, "9002");
        assert_eq!(martin.suggested_by, Some(MatchReason::Name));
        assert_eq!(martin.suggestion.as_ref().unwrap().as_str(), "aci:martin");
        assert_eq!(martin.choice, TelegramChoice::Local);
    }

    #[test]
    fn saved_messages_go_to_note_to_self_groups_stay_local_empty_ones_are_skipped() {
        let staged = staged();
        let saved = chat(&staged, "9000");
        assert_eq!(saved.suggested_by, Some(MatchReason::NoteToSelf));
        assert!(matches!(saved.choice, TelegramChoice::Signal { .. }));
        let group = chat(&staged, "9003");
        assert_eq!(
            (group.suggestion.as_ref(), group.choice.clone()),
            (None, TelegramChoice::Local)
        );
        // The channel has nothing to import: a local chat would be an empty row.
        let channel = chat(&staged, "9004");
        assert_eq!(
            (channel.messages, channel.choice.clone()),
            (0, TelegramChoice::Skip)
        );
    }

    #[test]
    fn counts_previews_and_order_help_the_screen() {
        let staged = staged();
        let keys: Vec<&str> = staged.chats.iter().map(|c| c.key.as_str()).collect();
        // Newest first; the empty channel last.
        assert_eq!(keys, vec!["9002", "9001", "9000", "9003", "9004"]);
        let sofia = chat(&staged, "9001");
        assert_eq!(
            (sofia.messages, sofia.media, sofia.media_bytes),
            (3, 1, 120_000)
        );
        assert_eq!(
            sofia.preview,
            vec!["¡Feliz año! 🎆", "¡Igualmente! ¿Nos vemos el domingo?"]
        );
        // The poll can't be shown.
        assert_eq!(staged.skipped_messages, 1);
        assert_eq!(
            cut(&"a".repeat(100)).chars().count(),
            TELEGRAM_PREVIEW_CHARS + 1
        );
        assert_eq!(cut("uno\ndos"), "uno…");
    }

    #[test]
    fn two_signal_chats_with_the_same_name_suggest_neither() {
        let export = parse_export(DEMO_TELEGRAM_EXPORT.as_bytes()).unwrap();
        let mut twins = signal();
        twins.push(summary("aci:martin2", ChatKind::Direct, "Martín"));
        let (staged, _) = stage("b".into(), PathBuf::new(), export, &twins, &[]);
        assert_eq!(chat(&staged, "9002").suggestion, None);
        // No phone list: Sofía's name differs ("Sofi"), so nothing either.
        assert_eq!(chat(&staged, "9001").suggestion, None);
    }
}
