//! Reading an account's whole history out, for a Signal backup made from Lunfa (#45,
//! `research/backup-creation.md`). Only what can go into one: chats with Signal people
//! and groups, never a Telegram import's local chats or messages (#81). The backend
//! turns these rows into Backups.proto frames.

use sqlx::Row as _;

use super::{AppDb, DbError, StoredAttachment};
use crate::chat::{ChatId, ChatKind, MessageId, MessageStatus};

/// One chat a backup holds ([`AppDb::export_chats`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportChat {
    /// The chat.
    pub id: ChatId,
    /// What kind.
    pub kind: ChatKind,
    /// Its title, as the chat list shows it.
    pub title: String,
    /// Muted until then (ms since the epoch); `u64::MAX` mutes it for good.
    pub muted_until_ms: Option<u64>,
    /// Its disappearing-message timer, in seconds.
    pub expire_timer_s: Option<u32>,
    /// Signal's version of that timer (#38).
    pub expire_timer_version: u32,
    /// Whether we accepted it: a group, or a person whose message request we answered or
    /// whom we wrote to (#208).
    pub accepted: bool,
    /// Whether it is blocked.
    pub blocked: bool,
}

/// One message a backup may hold ([`AppDb::export_messages`]). Holds its text: never
/// log it.
#[derive(Clone, PartialEq, Eq)]
pub struct ExportMessage {
    /// Its row: where it is in [`AppDb::export_order`].
    pub seq: i64,
    /// Its id, to read its attachments' bytes.
    pub id: MessageId,
    /// Its chat.
    pub chat: ChatId,
    /// Who wrote it, as a recipient id.
    pub author: String,
    /// True if we did.
    pub from_me: bool,
    /// When it was sent (the sender's clock).
    pub sent_at_ms: u64,
    /// When this device got it.
    pub received_at_ms: u64,
    /// Its text, if any.
    pub body: Option<String>,
    /// For ours: how far it got.
    pub status: Option<MessageStatus>,
    /// `text`, `sticker`, `group_update`, `call` or `story_reply`.
    pub kind: String,
    /// Deleted for everyone.
    pub deleted: bool,
    /// When it was last edited.
    pub edited_at_ms: Option<u64>,
    /// The message it replies to.
    pub quote: Option<ExportQuote>,
    /// Its disappearing-message timer, in seconds.
    pub expire_timer_s: Option<u32>,
    /// When it disappears, once its timer runs.
    pub expires_at_ms: Option<u64>,
    /// View-once media.
    pub view_once: bool,
    /// Its photos and files, in order, with what the backend saved to fetch them.
    pub files: Vec<StoredAttachment>,
    /// Read here (for messages from others).
    pub read: bool,
    /// Reactions, oldest first.
    pub reactions: Vec<ExportReaction>,
    /// Mentions in `body`, by UTF-16 range.
    pub mentions: Vec<ExportMention>,
}

impl std::fmt::Debug for ExportMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportMessage")
            .field("seq", &self.seq)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// The message an [`ExportMessage`] replies to, as the reply describes it.
#[derive(Clone, PartialEq, Eq)]
pub struct ExportQuote {
    /// Its author, as a recipient id.
    pub author: String,
    /// When it was sent.
    pub sent_at_ms: u64,
    /// The quoted text, if any.
    pub text: Option<String>,
    /// Whether it had attachments.
    pub has_attachments: bool,
}

impl std::fmt::Debug for ExportQuote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportQuote")
            .field("sent_at_ms", &self.sent_at_ms)
            .finish_non_exhaustive()
    }
}

/// One person's reaction to an [`ExportMessage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReaction {
    /// Who, as a recipient id.
    pub author: String,
    /// The emoji.
    pub emoji: String,
    /// When they reacted.
    pub sent_at_ms: u64,
}

/// An @mention in an [`ExportMessage`]'s body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportMention {
    /// Where it starts, in UTF-16 code units.
    pub start: u32,
    /// How long it is, in UTF-16 code units.
    pub length: u32,
    /// Who, as a recipient id.
    pub recipient: String,
}

/// The messages a backup can hold, as SQL on `messages m`: not in a local chat, not
/// imported from Telegram. A macro so the queries stay `concat!`ed constants.
macro_rules! exportable {
    () => {
        "m.import_batch IS NULL AND m.chat IN (SELECT id FROM chats WHERE local_only = 0)"
    };
}

fn as_u64(value: i64, what: &'static str) -> Result<u64, DbError> {
    u64::try_from(value).map_err(|_| DbError::Invalid(what))
}

fn as_u32(value: i64, what: &'static str) -> Result<u32, DbError> {
    u32::try_from(value).map_err(|_| DbError::Invalid(what))
}

impl AppDb {
    /// Every chat a backup can hold: all but local ones (#81).
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn export_chats(&self) -> Result<Vec<ExportChat>, DbError> {
        let rows = sqlx::query(
            "SELECT c.id, c.kind, c.title, c.muted_until_ms, c.expire_timer_s, \
                    c.expire_timer_version, \
                    c.kind != 'direct' OR coalesce(k.accepted, 0) = 1 OR EXISTS ( \
                        SELECT 1 FROM messages m WHERE m.chat = c.id AND m.from_me = 1 \
                        AND m.import_batch IS NULL), \
                    coalesce(k.blocked, 0) \
             FROM chats c LEFT JOIN chat_consent k ON k.chat = c.id \
             WHERE c.local_only = 0 ORDER BY c.id",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut chats = Vec::with_capacity(rows.len());
        for row in rows {
            let Ok(id) = ChatId::try_from(row.try_get::<String, _>(0)?) else {
                continue;
            };
            let kind = match row.try_get::<String, _>(1)?.as_str() {
                "direct" => ChatKind::Direct,
                "group" => ChatKind::Group,
                "note_to_self" => ChatKind::NoteToSelf,
                _ => return Err(DbError::Invalid("kind")),
            };
            chats.push(ExportChat {
                id,
                kind,
                title: row.try_get(2)?,
                muted_until_ms: row
                    .try_get::<Option<i64>, _>(3)?
                    .map(|ms| as_u64(ms, "muted_until_ms"))
                    .transpose()?,
                expire_timer_s: row
                    .try_get::<Option<i64>, _>(4)?
                    .map(|s| as_u32(s, "expire_timer_s"))
                    .transpose()?,
                expire_timer_version: as_u32(row.try_get(5)?, "expire_timer_version")?,
                accepted: row.try_get::<i64, _>(6)? != 0,
                blocked: row.try_get::<i64, _>(7)? != 0,
            });
        }
        Ok(chats)
    }

    /// Every person's name, by recipient id.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn export_recipients(&self) -> Result<Vec<(String, String)>, DbError> {
        Ok(
            sqlx::query_as("SELECT id, name FROM recipients ORDER BY id")
                .fetch_all(&self.pool)
                .await?,
        )
    }

    /// Every recipient id a message a backup can hold names: its author, the author of
    /// the message it quotes, who reacted to it and who it mentions.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn export_people(&self) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar(concat!(
            "SELECT author FROM messages m WHERE ",
            exportable!(),
            " UNION SELECT quote_author FROM messages m WHERE quote_author IS NOT NULL AND ",
            exportable!(),
            " UNION SELECT r.author FROM reactions r JOIN messages m ON m.seq = r.message WHERE ",
            exportable!(),
            " UNION SELECT n.recipient FROM mentions n JOIN messages m ON m.seq = n.message WHERE ",
            exportable!(),
        ))
        .fetch_all(&self.pool)
        .await?)
    }

    /// The messages a backup can hold, in the order it holds them: by time sent, the
    /// way they show. Only their rows: read them with [`AppDb::export_messages`], a page
    /// at a time.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn export_order(&self) -> Result<Vec<i64>, DbError> {
        Ok(sqlx::query_scalar(concat!(
            "SELECT m.seq FROM messages m WHERE ",
            exportable!(),
            " ORDER BY m.sent_at_ms, m.seq"
        ))
        .fetch_all(&self.pool)
        .await?)
    }

    /// The messages in `seqs` (from [`AppDb::export_order`]), in that order, with their
    /// reactions and mentions. One gone since is left out.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn export_messages(&self, seqs: &[i64]) -> Result<Vec<ExportMessage>, DbError> {
        let wanted = serde_json::to_string(seqs).map_err(|_| DbError::Invalid("seqs"))?;
        let mut conn = self.pool.acquire().await?;
        let rows = sqlx::query(
            "SELECT m.seq, m.chat, m.author, m.from_me, m.sent_at_ms, m.received_at_ms, \
                    m.body, m.status, m.kind, m.deleted, m.edited_at_ms, m.quote_author, \
                    m.quote_sent_at_ms, m.quote_text, m.quote_has_attachments, \
                    m.expire_timer_s, m.view_once, m.id, \
                    m.sent_at_ms <= c.read_up_to_ms, m.expires_at_ms \
             FROM messages m JOIN chats c ON c.id = m.chat \
             WHERE m.seq IN (SELECT value FROM json_each(?))",
        )
        .bind(&wanted)
        .fetch_all(&mut *conn)
        .await?;
        let mut found = std::collections::HashMap::with_capacity(rows.len());
        for row in rows {
            let seq: i64 = row.try_get(0)?;
            let Ok(chat) = ChatId::try_from(row.try_get::<String, _>(1)?) else {
                continue;
            };
            let Ok(id) = MessageId::try_from(row.try_get::<String, _>(17)?) else {
                continue;
            };
            let quote = match (
                row.try_get::<Option<String>, _>(11)?,
                row.try_get::<Option<i64>, _>(12)?,
            ) {
                (Some(author), Some(sent)) => Some(ExportQuote {
                    author,
                    sent_at_ms: as_u64(sent, "quote_sent_at_ms")?,
                    text: row.try_get(13)?,
                    has_attachments: row.try_get::<i64, _>(14)? != 0,
                }),
                _ => None,
            };
            let status: Option<String> = row.try_get(7)?;
            found.insert(
                seq,
                ExportMessage {
                    seq,
                    id,
                    chat,
                    author: row.try_get(2)?,
                    from_me: row.try_get::<i64, _>(3)? != 0,
                    sent_at_ms: as_u64(row.try_get(4)?, "sent_at_ms")?,
                    received_at_ms: as_u64(row.try_get(5)?, "received_at_ms")?,
                    body: row.try_get(6)?,
                    status: status.as_deref().and_then(super::write::status_from_str),
                    kind: row.try_get(8)?,
                    deleted: row.try_get::<i64, _>(9)? != 0,
                    edited_at_ms: row
                        .try_get::<Option<i64>, _>(10)?
                        .map(|ms| as_u64(ms, "edited_at_ms"))
                        .transpose()?,
                    quote,
                    expire_timer_s: row
                        .try_get::<Option<i64>, _>(15)?
                        .map(|s| as_u32(s, "expire_timer_s"))
                        .transpose()?,
                    expires_at_ms: row
                        .try_get::<Option<i64>, _>(19)?
                        .map(|ms| as_u64(ms, "expires_at_ms"))
                        .transpose()?,
                    view_once: row.try_get::<i64, _>(16)? != 0,
                    files: Vec::new(),
                    read: row.try_get::<i64, _>(18)? != 0,
                    reactions: Vec::new(),
                    mentions: Vec::new(),
                },
            );
        }
        let files = sqlx::query(
            "SELECT message, position, content_type, size_bytes, width, height, blurhash, \
                    file_name, voice_note, gif, state, pointer FROM attachments \
             WHERE message IN (SELECT value FROM json_each(?)) ORDER BY message, position",
        )
        .bind(&wanted)
        .fetch_all(&mut *conn)
        .await?;
        for row in files {
            if let Some(message) = found.get_mut(&row.try_get::<i64, _>("message")?) {
                message.files.push(StoredAttachment {
                    summary: super::read::attachment(&row)?,
                    pointer: row.try_get("pointer")?,
                });
            }
        }
        let reactions = sqlx::query(
            "SELECT message, author, emoji, sent_at_ms FROM reactions \
             WHERE message IN (SELECT value FROM json_each(?)) ORDER BY message, sent_at_ms",
        )
        .bind(&wanted)
        .fetch_all(&mut *conn)
        .await?;
        for row in reactions {
            if let Some(message) = found.get_mut(&row.try_get::<i64, _>(0)?) {
                message.reactions.push(ExportReaction {
                    author: row.try_get(1)?,
                    emoji: row.try_get(2)?,
                    sent_at_ms: as_u64(row.try_get(3)?, "sent_at_ms")?,
                });
            }
        }
        let mentions = sqlx::query(
            "SELECT message, start, length, recipient FROM mentions \
             WHERE message IN (SELECT value FROM json_each(?)) ORDER BY message, start",
        )
        .bind(&wanted)
        .fetch_all(&mut *conn)
        .await?;
        for row in mentions {
            if let Some(message) = found.get_mut(&row.try_get::<i64, _>(0)?) {
                message.mentions.push(ExportMention {
                    start: as_u32(row.try_get(1)?, "start")?,
                    length: as_u32(row.try_get(2)?, "length")?,
                    recipient: row.try_get(3)?,
                });
            }
        }
        Ok(seqs.iter().filter_map(|seq| found.remove(seq)).collect())
    }

    /// The account's media root backup key, once the phone sent it.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn media_root_key(&self) -> Result<Option<zeroize::Zeroizing<[u8; 32]>>, DbError> {
        let key: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT media_root_key FROM backup_keys WHERE id = 1")
                .fetch_optional(&self.pool)
                .await?;
        Ok(key.and_then(|key| {
            let key = zeroize::Zeroizing::new(key);
            <[u8; 32]>::try_from(key.as_slice())
                .ok()
                .map(zeroize::Zeroizing::new)
        }))
    }

    /// Saves the media root backup key the phone sent, replacing an older one.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_media_root_key(&self, key: &[u8; 32]) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO backup_keys (id, media_root_key) VALUES (1, ?) \
             ON CONFLICT (id) DO UPDATE SET media_root_key = excluded.media_root_key",
        )
        .bind(key.as_slice())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
