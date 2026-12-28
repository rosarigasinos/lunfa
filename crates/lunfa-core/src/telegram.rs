//! Reading a Telegram Desktop export (#81; `SPEC.md`, "History: import and backups",
//! source 3): "Export chat history" or "Export Telegram data" in machine-readable JSON,
//! `result.json` plus media folders. Lunfa never logs in to Telegram.
//!
//! This is the first stage only: the export is read into plain types, and each message
//! can be turned into the app database's [`NewMessage`]. Nothing here writes anywhere.
//! Matching Telegram chats to Signal ones, staging and committing come later.
//!
//! The export is untrusted input. It is read with a size cap; a message that can't be
//! read is skipped and counted, not fatal; a media path that leaves the export folder is
//! dropped. Nothing panics on any input (`tests::nothing_panics`).

use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;

use crate::chat::{AttachmentState, ChatId, MessageId, MessageKind, content_type_for};
use crate::db::{NewAttachment, NewExtras, NewMessage, RecipientId};

/// The export's index file, in the folder the user picks.
pub const TELEGRAM_EXPORT_FILE: &str = "result.json";
/// The largest `result.json` read. Text only (media are separate files); a very large
/// account's full export stays well below this.
pub const TELEGRAM_EXPORT_MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// The longest text kept from one message, in bytes; longer text is cut.
pub const TELEGRAM_TEXT_MAX_BYTES: usize = 64 * 1024;

/// What a Telegram export holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TelegramExport {
    /// The account that exported, when the export says (a full export does; a single
    /// chat's export doesn't, so there `from_me` is known only in personal chats).
    pub me: Option<TelegramPerson>,
    /// The account's contacts, for matching by phone number.
    pub contacts: Vec<TelegramPerson>,
    /// The chats, in the export's order.
    pub chats: Vec<TelegramChat>,
    /// Chats that could not be read (no id, or not a chat at all).
    pub skipped_chats: u64,
}

/// A Telegram user as the export names them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TelegramPerson {
    /// Their Telegram user id, when given.
    pub telegram_id: Option<i64>,
    /// First and last name, or the name shown.
    pub name: String,
    /// Their phone number as written in the export (digits and `+` only), if any.
    pub phone: Option<String>,
}

/// What kind of chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelegramChatKind {
    /// One to one with a person.
    Personal,
    /// One to one with a bot.
    Bot,
    /// Saved Messages: notes to ourselves.
    Saved,
    /// A group or supergroup.
    Group,
    /// A channel.
    Channel,
}

/// One chat and its messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramChat {
    /// Telegram's id for it: with the message id, what makes an imported message unique.
    pub telegram_id: i64,
    /// The Telegram user id of the account that exported it, when known: the export
    /// says, or one of our messages does. Part of an imported message's id, because a
    /// personal chat's message ids count per account.
    pub owner: Option<i64>,
    /// Its kind.
    pub kind: TelegramChatKind,
    /// Its name (the person's name for a personal chat).
    pub name: String,
    /// Its messages, oldest first.
    pub messages: Vec<TelegramMessage>,
    /// Messages that could not be read.
    pub skipped: u64,
}

/// One message. Serialised only into the encrypted staging area.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramMessage {
    /// Telegram's id, unique within its chat.
    pub telegram_id: i64,
    /// Who sent it, by Telegram's id (`user123`, `channel456`), if given.
    pub sender_id: Option<String>,
    /// Who sent it, by name.
    pub sender_name: Option<String>,
    /// Whether the exporting account sent it.
    pub from_me: bool,
    /// When it was sent.
    pub sent_at_ms: u64,
    /// When it was last edited, if it was.
    pub edited_at_ms: Option<u64>,
    /// Its text. A sticker's emoji; a service message's line ("Ana pinned a message").
    pub body: String,
    /// What kind of message.
    pub kind: MessageKind,
    /// The message it replies to, in the same chat.
    pub reply_to: Option<i64>,
    /// Who it was forwarded from, if it was.
    pub forwarded_from: Option<String>,
    /// Its photo or file, if any.
    pub file: Option<TelegramFile>,
}

/// A photo or file a message carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramFile {
    /// Where it is, relative to the export folder; `None` when the export left it out
    /// ("File not included") or its path leaves the folder.
    pub path: Option<PathBuf>,
    /// Its MIME type, from the export or from its name.
    pub content_type: String,
    /// Its size in bytes, when the export says.
    pub size_bytes: u64,
    /// Its name, for files (never for photos).
    pub file_name: Option<String>,
    /// A voice note.
    pub voice_note: bool,
    /// Width, for photos and videos.
    pub width: Option<u32>,
    /// Height, for photos and videos.
    pub height: Option<u32>,
}

/// Why an export can't be read at all.
#[derive(Debug, thiserror::Error)]
pub enum TelegramError {
    /// No `result.json`, or it can't be read.
    #[error("could not read the export: {0}")]
    Io(#[from] std::io::Error),
    /// `result.json` is larger than [`TELEGRAM_EXPORT_MAX_BYTES`].
    #[error("the export is larger than {TELEGRAM_EXPORT_MAX_BYTES} bytes")]
    TooLarge,
    /// Not JSON, or not a Telegram export.
    #[error("not a Telegram Desktop JSON export")]
    NotAnExport,
}

impl TelegramMessage {
    /// The app database's id for this message: from the exporting account and the
    /// Telegram chat and message ids, so a newer export of the same chat adds only new
    /// messages, and someone else's export of a chat with the same person doesn't clash.
    #[must_use]
    pub fn id_in(&self, chat: &TelegramChat) -> MessageId {
        telegram_message_id(chat.owner, chat.telegram_id, self.telegram_id)
    }

    /// This message as the app database saves it, in `chat` (the Signal or local chat
    /// it was matched to), from `author`. Media are listed but not yet stored
    /// ([`AttachmentState::NotDownloaded`], no pointer): the import copies them into the
    /// encrypted attachment store when it commits.
    #[must_use]
    pub fn to_new_message(
        &self,
        from: &TelegramChat,
        chat: ChatId,
        author: RecipientId,
    ) -> NewMessage {
        NewMessage {
            id: self.id_in(from),
            chat,
            author,
            from_me: self.from_me,
            sent_at_ms: self.sent_at_ms,
            received_at_ms: self.sent_at_ms,
            body: Some(self.body.clone()).filter(|b| !b.is_empty()),
            status: None,
            attachments: self
                .file
                .iter()
                .map(|file| NewAttachment {
                    content_type: file.content_type.clone(),
                    size_bytes: file.size_bytes,
                    width: file.width,
                    height: file.height,
                    blurhash: None,
                    file_name: file.file_name.clone(),
                    voice_note: file.voice_note,
                    gif: false,
                    state: AttachmentState::NotDownloaded,
                    pointer: None,
                })
                .collect(),
            extras: NewExtras {
                kind: self.kind,
                ..NewExtras::default()
            },
        }
    }
}

/// The app database's id for Telegram message `message` of Telegram chat `chat`, as
/// Telegram account `owner` exported it (`_` when the export doesn't say who).
#[must_use]
pub fn telegram_message_id(owner: Option<i64>, chat: i64, message: i64) -> MessageId {
    let owner = owner.map_or_else(|| "_".to_owned(), |id| id.to_string());
    MessageId::new_unchecked(&format!("tg:{owner}:{chat}:{message}"))
}

/// Reads `dir/result.json`.
///
/// # Errors
///
/// [`TelegramError`] if the file is missing, too large, or not an export. Single
/// messages that can't be read are skipped instead ([`TelegramChat::skipped`]).
pub fn read_export(dir: &Path) -> Result<TelegramExport, TelegramError> {
    let file = std::fs::File::open(dir.join(TELEGRAM_EXPORT_FILE))?;
    if file.metadata()?.len() > TELEGRAM_EXPORT_MAX_BYTES {
        return Err(TelegramError::TooLarge);
    }
    let mut json = Vec::new();
    file.take(TELEGRAM_EXPORT_MAX_BYTES.saturating_add(1))
        .read_to_end(&mut json)?;
    if u64::try_from(json.len()).unwrap_or(u64::MAX) > TELEGRAM_EXPORT_MAX_BYTES {
        return Err(TelegramError::TooLarge);
    }
    parse_export(&json)
}

/// Reads an export's `result.json` from memory: a full account export (`chats.list`)
/// or a single chat's (`messages` at the top). Chats and messages are kept as borrowed
/// raw JSON until each is read on its own, so memory stays near the input's size and a
/// bad message costs only itself.
///
/// # Errors
///
/// [`TelegramError::NotAnExport`] if it is not JSON or has neither shape.
pub fn parse_export(json: &[u8]) -> Result<TelegramExport, TelegramError> {
    let root: RawExport<'_> =
        serde_json::from_slice(json).map_err(|_| TelegramError::NotAnExport)?;
    let me = root
        .personal_information
        .and_then(|p| serde_json::from_str::<RawPerson>(p.get()).ok())
        .map(RawPerson::into_person);
    let contacts = root
        .contacts
        .and_then(|c| serde_json::from_str::<RawList<'_>>(c.get()).ok())
        .map(|c| {
            c.list
                .iter()
                .filter_map(|c| serde_json::from_str::<RawPerson>(c.get()).ok())
                .map(RawPerson::into_person)
                .collect()
        })
        .unwrap_or_default();
    let me_id = me.as_ref().and_then(|p| p.telegram_id);
    let list: Vec<&RawValue> = if let Some(chats) = root.chats {
        serde_json::from_str::<RawList<'_>>(chats.get())
            .map_err(|_| TelegramError::NotAnExport)?
            .list
    } else if root.messages.is_some() {
        vec![serde_json::from_slice::<&RawValue>(json).map_err(|_| TelegramError::NotAnExport)?]
    } else {
        return Err(TelegramError::NotAnExport);
    };
    let mut chats = Vec::with_capacity(list.len());
    let mut skipped_chats = 0u64;
    for value in list {
        match chat(value, me_id) {
            Some(read) => chats.push(read),
            None => skipped_chats = skipped_chats.saturating_add(1),
        }
    }
    Ok(TelegramExport {
        me,
        contacts,
        chats,
        skipped_chats,
    })
}

/// The top of an export, with everything big left unread.
#[derive(Deserialize)]
struct RawExport<'a> {
    #[serde(default, borrow)]
    personal_information: Option<&'a RawValue>,
    #[serde(default, borrow)]
    contacts: Option<&'a RawValue>,
    #[serde(default, borrow)]
    chats: Option<&'a RawValue>,
    #[serde(default, borrow)]
    messages: Option<&'a RawValue>,
}

/// `{"list": [...]}`, each item unread.
#[derive(Deserialize)]
struct RawList<'a> {
    #[serde(default, borrow)]
    list: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct RawPerson {
    #[serde(default)]
    user_id: Option<i64>,
    #[serde(default)]
    user_id_str: Option<String>,
    #[serde(default)]
    first_name: String,
    #[serde(default)]
    last_name: String,
    #[serde(default)]
    phone_number: Option<String>,
}

impl RawPerson {
    fn into_person(self) -> TelegramPerson {
        let name = format!("{} {}", self.first_name.trim(), self.last_name.trim());
        TelegramPerson {
            telegram_id: self
                .user_id
                .or_else(|| self.user_id_str.and_then(|s| s.parse().ok())),
            name: name.trim().to_owned(),
            phone: self.phone_number.as_deref().and_then(phone),
        }
    }
}

/// A phone number as the export writes it ("+31 6 1234 5678"), as `+` and digits; `None`
/// when it has no digits.
fn phone(text: &str) -> Option<String> {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() || (c == '+' && out.is_empty()) {
            out.push(c);
        }
    }
    out.chars().any(|c| c.is_ascii_digit()).then_some(out)
}

#[derive(Deserialize)]
struct RawChat<'a> {
    id: i64,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, borrow)]
    messages: Vec<&'a RawValue>,
}

fn chat(value: &RawValue, me: Option<i64>) -> Option<TelegramChat> {
    let raw: RawChat<'_> = serde_json::from_str(value.get()).ok()?;
    let kind = match raw.kind.as_str() {
        "personal_chat" => TelegramChatKind::Personal,
        "bot_chat" => TelegramChatKind::Bot,
        "saved_messages" => TelegramChatKind::Saved,
        "private_channel" | "public_channel" => TelegramChatKind::Channel,
        // Groups, supergroups, and kinds newer than this reader: shown as a group.
        _ => TelegramChatKind::Group,
    };
    let mut messages = Vec::with_capacity(raw.messages.len());
    let mut skipped = 0u64;
    for value in raw.messages {
        match message(value, kind, raw.id, me) {
            Some(m) => messages.push(m),
            None => skipped = skipped.saturating_add(1),
        }
    }
    messages.sort_by_key(|m| (m.sent_at_ms, m.telegram_id));
    // A single chat's export doesn't name us, but our own messages carry our id.
    let owner = me.or_else(|| {
        messages
            .iter()
            .filter(|m| m.from_me)
            .find_map(|m| m.sender_id.as_deref()?.strip_prefix("user")?.parse().ok())
    });
    Some(TelegramChat {
        telegram_id: raw.id,
        owner,
        kind,
        name: raw.name.unwrap_or_default(),
        messages,
        skipped,
    })
}

#[derive(Deserialize)]
struct RawMessage {
    id: i64,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    date_unixtime: Option<String>,
    #[serde(default)]
    edited_unixtime: Option<String>,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    from_id: Option<String>,
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    actor_id: Option<String>,
    #[serde(default)]
    action: Option<String>,
    /// Service messages: a new group title.
    #[serde(default)]
    title: Option<String>,
    /// Service messages: who was added or removed (`null` for a deleted account).
    #[serde(default)]
    members: Vec<Option<String>>,
    /// Service messages: how a call ended (`missed`, `busy`, `hangup`, …).
    #[serde(default)]
    discard_reason: Option<String>,
    /// Service messages: how long a call lasted.
    #[serde(default)]
    duration_seconds: Option<u64>,
    #[serde(default)]
    text: Value,
    #[serde(default)]
    reply_to_message_id: Option<i64>,
    #[serde(default)]
    forwarded_from: Option<String>,
    #[serde(default)]
    photo: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default)]
    file_size: Option<u64>,
    #[serde(default)]
    photo_file_size: Option<u64>,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    sticker_emoji: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
}

/// A service message's centred line, worded as a sentence: the common actions by name,
/// "… changed the group" for the rest.
fn service_line(raw: &RawMessage, who: &str) -> (MessageKind, String) {
    let action = raw.action.as_deref().unwrap_or_default();
    let members: Vec<&str> = raw
        .members
        .iter()
        .map(|m| m.as_deref().unwrap_or("Deleted Account"))
        .collect();
    let only_self = members.as_slice() == [who];
    let names = names_list(&members);
    let line = match action {
        "phone_call" => {
            let line = match (raw.discard_reason.as_deref(), raw.duration_seconds) {
                (Some("missed"), _) => "Missed call".to_owned(),
                (Some("busy"), _) => "Declined call".to_owned(),
                (_, Some(s)) if s >= 60 => format!("Call, {} min", s / 60),
                (_, Some(s)) if s > 0 => format!("Call, {s} s"),
                _ => "Call".to_owned(),
            };
            return (MessageKind::Call, line);
        }
        "group_call" => return (MessageKind::Call, format!("{who} started a group call")),
        "invite_to_group_call" => format!("{who} invited {names} to the group call"),
        "create_group" => format!("{who} created the group"),
        "create_channel" => format!("{who} created the channel"),
        "invite_members" if only_self || members.is_empty() => format!("{who} joined"),
        "invite_members" => format!("{who} added {names}"),
        "remove_members" if only_self || members.is_empty() => format!("{who} left"),
        "remove_members" => format!("{who} removed {names}"),
        "join_group_by_link" => format!("{who} joined using an invite link"),
        "edit_group_title" => match raw.title.as_deref().filter(|t| !t.is_empty()) {
            Some(title) => format!(
                "{who} changed the title to “{}”",
                title.chars().take(200).collect::<String>()
            ),
            None => format!("{who} changed the title"),
        },
        "edit_group_photo" => format!("{who} changed the group photo"),
        "delete_group_photo" => format!("{who} removed the group photo"),
        "pin_message" => format!("{who} pinned a message"),
        "migrate_to_supergroup" | "migrate_from_group" => {
            "The group was upgraded to a supergroup".to_owned()
        }
        "clear_history" => format!("{who} cleared the history"),
        "set_messages_ttl" => format!("{who} changed the disappearing messages timer"),
        _ => format!("{who} changed the group"),
    };
    (MessageKind::GroupUpdate, line)
}

/// "Ana", "Ana and Martín", "Ana, Martín and Lucía"; past [`NAMES_SHOWN`], "Ana, …,
/// Pedro and 295 others" (a bulk add can name hundreds).
fn names_list(names: &[&str]) -> String {
    /// The most names a line spells out.
    const NAMES_SHOWN: usize = 5;
    if names.len() > NAMES_SHOWN {
        let others = names.len() - NAMES_SHOWN;
        let shown = names.get(..NAMES_SHOWN).unwrap_or_default().join(", ");
        return format!("{shown} and {others} others");
    }
    match names {
        [] => "someone".to_owned(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn message(
    value: &RawValue,
    chat: TelegramChatKind,
    chat_id: i64,
    me: Option<i64>,
) -> Option<TelegramMessage> {
    let raw: RawMessage = serde_json::from_str(value.get()).ok()?;
    let sent_at_ms = time(raw.date_unixtime.as_deref(), raw.date.as_deref())?;
    let service = raw.kind == "service";
    let file = attachment(&raw);
    let (sender_id, sender_name) = if service {
        (raw.actor_id.clone(), raw.actor.clone())
    } else {
        (raw.from_id.clone(), raw.from.clone())
    };
    let from_me = match me {
        _ if chat == TelegramChatKind::Saved => true,
        Some(me) => sender_id.as_deref() == Some(format!("user{me}").as_str()),
        // A single chat's export doesn't name us, but a personal chat's id is the other
        // person's user id: whoever else wrote is us.
        None if chat == TelegramChatKind::Personal => {
            sender_id.is_some() && sender_id.as_deref() != Some(format!("user{chat_id}").as_str())
        }
        None => false,
    };
    let (kind, body) = if service {
        service_line(&raw, sender_name.as_deref().unwrap_or("Someone"))
    } else if raw.media_type.as_deref() == Some("sticker") {
        (
            MessageKind::Sticker,
            raw.sticker_emoji.clone().unwrap_or_default(),
        )
    } else {
        (MessageKind::Text, text(&raw.text))
    };
    if body.is_empty() && file.is_none() {
        // A message with nothing we can show (a poll, a game, a location): counted as
        // skipped rather than shown empty.
        return None;
    }
    Some(TelegramMessage {
        telegram_id: raw.id,
        sender_id,
        sender_name,
        from_me,
        sent_at_ms,
        edited_at_ms: raw
            .edited_unixtime
            .as_deref()
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|s| s.checked_mul(1000)),
        body,
        kind,
        reply_to: raw.reply_to_message_id,
        forwarded_from: raw.forwarded_from,
        file,
    })
}

/// When a message was sent: `date_unixtime` (seconds, exports since 2022), else `date`
/// ("2021-03-04T05:06:07", the exporting computer's local time, read as UTC).
fn time(unix: Option<&str>, date: Option<&str>) -> Option<u64> {
    if let Some(seconds) = unix.and_then(|s| s.parse::<u64>().ok()) {
        return seconds.checked_mul(1000);
    }
    let date = date?;
    let (day, clock) = date.split_once('T')?;
    let mut day = day.splitn(3, '-').map(str::parse::<i64>);
    let (y, m, d) = (day.next()?.ok()?, day.next()?.ok()?, day.next()?.ok()?);
    let mut clock = clock
        .splitn(3, ':')
        .map(|p| p.get(..2).unwrap_or(p).parse::<i64>());
    let (h, min, s) = (
        clock.next()?.ok()?,
        clock.next()?.ok()?,
        clock.next()?.ok()?,
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || min > 59 || s > 60 {
        return None;
    }
    let seconds = days_from_civil(y, m, d)
        .checked_mul(86_400)?
        .checked_add(h * 3600 + min * 60 + s)?;
    u64::try_from(seconds).ok()?.checked_mul(1000)
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// A message's text: a plain string, or a list of strings and entities (`{"type":
/// "bold", "text": "…"}`), joined. Cut at [`TELEGRAM_TEXT_MAX_BYTES`].
fn text(value: &Value) -> String {
    let mut out = String::new();
    match value {
        Value::String(s) => out.push_str(s),
        Value::Array(parts) => {
            for part in parts {
                match part {
                    Value::String(s) => out.push_str(s),
                    Value::Object(entity) => {
                        if let Some(Value::String(s)) = entity.get("text") {
                            out.push_str(s);
                        }
                    }
                    _ => {}
                }
                if out.len() > TELEGRAM_TEXT_MAX_BYTES {
                    break;
                }
            }
        }
        _ => {}
    }
    if out.len() > TELEGRAM_TEXT_MAX_BYTES {
        let mut end = TELEGRAM_TEXT_MAX_BYTES;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
    }
    out
}

fn attachment(raw: &RawMessage) -> Option<TelegramFile> {
    if let Some(photo) = &raw.photo {
        return Some(TelegramFile {
            path: inside(photo),
            content_type: content_type_for(photo).to_owned(),
            size_bytes: raw.photo_file_size.unwrap_or(0),
            file_name: None,
            voice_note: false,
            width: raw.width,
            height: raw.height,
        });
    }
    let file = raw.file.as_ref()?;
    let media = raw.media_type.as_deref();
    let named = raw
        .file_name
        .as_deref()
        .or_else(|| Path::new(file).file_name().and_then(|n| n.to_str()));
    let content_type = raw
        .mime_type
        .clone()
        .filter(|t| t.contains('/') && t.len() <= 128)
        .unwrap_or_else(|| content_type_for(named.unwrap_or(file)).to_owned());
    let media_kind = matches!(
        media,
        Some("video_file" | "animation" | "video_message" | "sticker")
    );
    Some(TelegramFile {
        path: inside(file),
        content_type,
        size_bytes: raw.file_size.unwrap_or(0),
        // Media keep no file name (as for Signal, #61).
        file_name: named
            .filter(|_| !media_kind && media != Some("voice_message"))
            .map(str::to_owned),
        voice_note: media == Some("voice_message"),
        width: raw.width.filter(|_| media_kind),
        height: raw.height.filter(|_| media_kind),
    })
}

/// A media path from the export, if it stays inside the export folder. Telegram writes
/// "(File not included. …)" for media it left out.
fn inside(path: &str) -> Option<PathBuf> {
    if path.starts_with('(') {
        return None;
    }
    let path = PathBuf::from(path);
    let mut parts = path.components().peekable();
    parts.peek()?;
    parts
        .all(|part| matches!(part, Component::Normal(_)))
        .then_some(path)
}

pub mod commit;
pub mod stage;

pub use commit::{TELEGRAM_MEDIA_MAX_BYTES, TelegramImportSummary, TelegramSavedChat};

#[cfg(test)]
mod tests;
