//! A Telegram import being staged (#81), in the app database: encrypted like the rest
//! of it, and shown in no chat. See [`crate::telegram::stage`].

use std::path::PathBuf;

use super::{AppDb, Batch, DbError, NewChat, NewMessage, RecipientId, Saved};
use crate::chat::{AttachmentId, ChatId, MessageId};
use crate::telegram::TelegramChatKind;
use crate::telegram::TelegramMessage;
use crate::telegram::commit::{TelegramImportSummary, TelegramSavedChat};
use crate::telegram::stage::{StagedChat, StagedImport, StagedMessages, TelegramChoice};

/// Where [`AppDb::move_telegram_chat`] moves a Telegram chat's messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMove {
    /// The chat: a Signal chat's id, kind and title, or a Lunfa-only chat to make.
    pub chat: NewChat,
    /// Whether it is Lunfa-only (made if new).
    pub local: bool,
    /// For a Signal one-to-one chat: the person, who becomes the author of the messages
    /// not from us. Otherwise they keep their Telegram author, or get it back.
    pub peer: Option<RecipientId>,
}

fn kind_str(kind: TelegramChatKind) -> &'static str {
    match kind {
        TelegramChatKind::Personal => "personal",
        TelegramChatKind::Bot => "bot",
        TelegramChatKind::Saved => "saved",
        TelegramChatKind::Group => "group",
        TelegramChatKind::Channel => "channel",
    }
}

fn kind_from_str(kind: &str) -> Option<TelegramChatKind> {
    Some(match kind {
        "personal" => TelegramChatKind::Personal,
        "bot" => TelegramChatKind::Bot,
        "saved" => TelegramChatKind::Saved,
        "group" => TelegramChatKind::Group,
        "channel" => TelegramChatKind::Channel,
        _ => return None,
    })
}

/// What [`AppDb::remove_telegram_import`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovedImport {
    /// Messages removed.
    pub messages: u64,
    /// Chats that keep other messages: their rows changed.
    pub changed: Vec<ChatId>,
    /// Lunfa-only chats left empty, so removed too.
    pub removed: Vec<ChatId>,
    /// Messages a move left where they were: their author already has a message at
    /// every millisecond of that second in the new chat.
    pub not_moved: u64,
}

impl AppDb {
    /// Keeps `staged` as the one staged import, replacing any other.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if something can't be stored; [`DbError::Sql`] if the
    /// database cannot be written (nothing changes then).
    pub async fn save_telegram_staged(
        &self,
        staged: &StagedImport,
        data: &StagedMessages,
    ) -> Result<(), DbError> {
        let path = staged
            .path
            .to_str()
            .ok_or(DbError::Invalid("telegram export path"))?;
        let count = |n: u64, what| i64::try_from(n).map_err(|_| DbError::Invalid(what));
        let now = i64::try_from(crate::schedule::now_ms()).unwrap_or(0);
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM telegram_imports")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO telegram_imports \
             (batch, path, staged_at_ms, skipped_messages, skipped_chats) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&staged.batch)
        .bind(path)
        .bind(now)
        .bind(count(staged.skipped_messages, "skipped_messages")?)
        .bind(count(staged.skipped_chats, "skipped_chats")?)
        .execute(&mut *tx)
        .await?;
        for (position, chat) in staged.chats.iter().enumerate() {
            let messages = data
                .iter()
                .find(|(key, _)| *key == chat.key)
                .map(|(_, messages)| messages.as_slice())
                .unwrap_or_default();
            let row = serde_json::to_string(chat).map_err(|_| DbError::Invalid("staged chat"))?;
            let messages =
                serde_json::to_vec(messages).map_err(|_| DbError::Invalid("staged messages"))?;
            sqlx::query(
                "INSERT INTO telegram_staged_chats (batch, key, position, row, data) \
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&staged.batch)
            .bind(&chat.key)
            .bind(i64::try_from(position).map_err(|_| DbError::Invalid("position"))?)
            .bind(row)
            .bind(messages)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The staged import, if there is one.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read or holds a row it can't read.
    pub async fn telegram_staged(&self) -> Result<Option<StagedImport>, DbError> {
        let found: Option<(String, String, i64, i64)> = sqlx::query_as(
            "SELECT batch, path, skipped_messages, skipped_chats FROM telegram_imports LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some((batch, path, skipped_messages, skipped_chats)) = found else {
            return Ok(None);
        };
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT row FROM telegram_staged_chats WHERE batch = ? ORDER BY position",
        )
        .bind(&batch)
        .fetch_all(&self.pool)
        .await?;
        let chats = rows
            .iter()
            .map(|(row,)| {
                serde_json::from_str::<StagedChat>(row)
                    .map_err(|_| super::read::corrupt("telegram_staged_chats.row"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Some(StagedImport {
            batch,
            path: PathBuf::from(path),
            chats,
            skipped_messages: u64::try_from(skipped_messages).unwrap_or(0),
            skipped_chats: u64::try_from(skipped_chats).unwrap_or(0),
        }))
    }

    /// Sets where one staged chat goes. `None` if the batch or chat is not there.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read or written.
    pub async fn set_telegram_choice(
        &self,
        batch: &str,
        key: &str,
        choice: &TelegramChoice,
    ) -> Result<Option<StagedChat>, DbError> {
        let mut tx = self.pool.begin().await?;
        let row: Option<(String,)> =
            sqlx::query_as("SELECT row FROM telegram_staged_chats WHERE batch = ? AND key = ?")
                .bind(batch)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((row,)) = row else {
            return Ok(None);
        };
        let mut chat: StagedChat = serde_json::from_str(&row)
            .map_err(|_| super::read::corrupt("telegram_staged_chats.row"))?;
        chat.choice = choice.clone();
        let row = serde_json::to_string(&chat).map_err(|_| DbError::Invalid("staged chat"))?;
        sqlx::query("UPDATE telegram_staged_chats SET row = ? WHERE batch = ? AND key = ?")
            .bind(row)
            .bind(batch)
            .bind(key)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some(chat))
    }

    /// Drops a staged import and its messages. Nothing happens if it is not there.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn discard_telegram_staged(&self, batch: &str) -> Result<(), DbError> {
        sqlx::query("DELETE FROM telegram_imports WHERE batch = ?")
            .bind(batch)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// One staged chat's messages, as staged. `None` if the batch or chat is not there.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read or holds data it can't read.
    pub async fn telegram_staged_messages(
        &self,
        batch: &str,
        key: &str,
    ) -> Result<Option<Vec<TelegramMessage>>, DbError> {
        let data: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT data FROM telegram_staged_chats WHERE batch = ? AND key = ?",
        )
        .bind(batch)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;
        data.map(|data| {
            serde_json::from_slice(&data)
                .map_err(|_| super::read::corrupt("telegram_staged_chats.data"))
        })
        .transpose()
    }

    /// The account's own recipient id, if known ([`AppDb::set_me`]).
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn me(&self) -> Result<Option<RecipientId>, DbError> {
        let me: Option<String> = sqlx::query_scalar("SELECT value FROM account WHERE key = 'me'")
            .fetch_optional(&self.pool)
            .await?;
        Ok(me.and_then(|me| RecipientId::try_from(me.as_str()).ok()))
    }

    /// Records a saved import and drops its staging: the last step of a commit. Raises
    /// the read mark of each chat it touched over its imported messages, so old history
    /// doesn't arrive unread, but never past a Signal message not read yet.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written (nothing changes then).
    pub async fn finish_telegram_import(
        &self,
        summary: &TelegramImportSummary,
        chats: &[ChatId],
    ) -> Result<(), DbError> {
        let count = |n: u64, what| i64::try_from(n).map_err(|_| DbError::Invalid(what));
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO telegram_committed (batch, imported_at_ms, chats, messages) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(&summary.batch)
        .bind(count(summary.imported_at_ms, "imported_at_ms")?)
        .bind(count(summary.chats, "chats")?)
        .bind(count(summary.messages, "messages")?)
        .execute(&mut *tx)
        .await?;
        for chat in chats {
            sqlx::query(
                "UPDATE chats SET read_up_to_ms = max(read_up_to_ms, coalesce(min( \
                     (SELECT max(sent_at_ms) FROM messages \
                      WHERE chat = chats.id AND import_batch = ?), \
                     coalesce((SELECT min(sent_at_ms) - 1 FROM messages \
                               WHERE chat = chats.id AND from_me = 0 \
                                 AND import_batch IS NULL \
                                 AND sent_at_ms > chats.read_up_to_ms), \
                              9223372036854775807)), 0)) \
                 WHERE id = ?",
            )
            .bind(&summary.batch)
            .bind(chat.as_str())
            .execute(&mut *tx)
            .await?;
        }
        for saved in &summary.saved_chats {
            sqlx::query(
                "INSERT INTO telegram_saved_chats (batch, key, kind, name, chat) \
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&summary.batch)
            .bind(&saved.key)
            .bind(kind_str(saved.kind))
            .bind(&saved.name)
            .bind(saved.chat.as_str())
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("DELETE FROM telegram_imports WHERE batch = ?")
            .bind(&summary.batch)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The imports saved into the history, newest first.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn telegram_imports(&self) -> Result<Vec<TelegramImportSummary>, DbError> {
        let rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
            "SELECT batch, imported_at_ms, chats, messages FROM telegram_committed \
             ORDER BY imported_at_ms DESC, batch",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut imports = Vec::with_capacity(rows.len());
        for (batch, at, chats, messages) in rows {
            let saved_chats = self.telegram_saved_chats(&batch, None).await?;
            imports.push(TelegramImportSummary {
                batch,
                imported_at_ms: u64::try_from(at).unwrap_or(0),
                chats: u64::try_from(chats).unwrap_or(0),
                messages: u64::try_from(messages).unwrap_or(0),
                saved_chats,
            });
        }
        Ok(imports)
    }

    /// The chats saved import `batch` brought (only `key`, when given), with how many
    /// of their messages are where they are now.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn telegram_saved_chats(
        &self,
        batch: &str,
        key: Option<&str>,
    ) -> Result<Vec<TelegramSavedChat>, DbError> {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT key, kind, name, chat FROM telegram_saved_chats \
             WHERE batch = ? AND (? IS NULL OR key = ?) ORDER BY name, key",
        )
        .bind(batch)
        .bind(key)
        .bind(key)
        .fetch_all(&self.pool)
        .await?;
        let mut chats = Vec::with_capacity(rows.len());
        for (key, kind, name, chat) in rows {
            let chat = ChatId::try_from(chat.as_str())
                .map_err(|_| super::read::corrupt("telegram_saved_chats.chat"))?;
            let messages: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM messages WHERE import_batch = ? AND chat = ? \
                 AND id LIKE 'tg:%:' || ? || ':%'",
            )
            .bind(batch)
            .bind(chat.as_str())
            .bind(&key)
            .fetch_one(&self.pool)
            .await?;
            chats.push(TelegramSavedChat {
                key,
                name,
                kind: kind_from_str(&kind)
                    .ok_or_else(|| super::read::corrupt("telegram_saved_chats.kind"))?,
                chat,
                messages: u64::try_from(messages).unwrap_or(0),
            });
        }
        Ok(chats)
    }

    /// Moves the messages saved import `batch` brought from Telegram chat `key` to
    /// `to` (#87), or removes them when `to` is `None`. A Lunfa-only target is made if
    /// new; a Lunfa-only chat left empty goes. See [`ChatMove`] for how authors change.
    /// An imported message that would clash with one already in the new chat (same
    /// author, same time) is dropped: Signal's own copy wins. `None` when the import
    /// has no such chat.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written (nothing changes then).
    pub async fn move_telegram_chat(
        &self,
        batch: &str,
        key: &str,
        to: Option<&ChatMove>,
    ) -> Result<Option<RemovedImport>, DbError> {
        let Some(saved) = self.telegram_saved_chats(batch, Some(key)).await?.pop() else {
            return Ok(None);
        };
        let from = saved.chat;
        let mut moved = RemovedImport::default();
        if to.is_some_and(|to| to.chat.id == from) {
            return Ok(Some(moved));
        }
        let mut tx = self.batch().await?;
        if let Some(to) = to
            && to.local
        {
            tx.save_local_chat(&to.chat).await?;
        }
        let rows: Vec<(i64, String, i64, String, i64)> = sqlx::query_as(
            "SELECT seq, id, from_me, author, sent_at_ms FROM messages \
             WHERE import_batch = ? AND chat = ? AND id LIKE 'tg:%:' || ? || ':%'",
        )
        .bind(batch)
        .bind(from.as_str())
        .bind(key)
        .fetch_all(tx.conn())
        .await?;
        let in_chat = |id: &str| id.split(':').nth(2) == Some(key);
        let mut newest = 0i64;
        for (seq, _, from_me, author, sent) in rows.into_iter().filter(|(_, id, ..)| in_chat(id)) {
            let Some(to) = to else {
                sqlx::query("DELETE FROM messages WHERE seq = ?")
                    .bind(seq)
                    .execute(tx.conn())
                    .await?;
                moved.messages += 1;
                continue;
            };
            let author = if from_me == 1 {
                author
            } else if let Some(peer) = &to.peer {
                peer.as_str().to_owned()
            } else if author.starts_with("tg:") {
                author
            } else {
                // It was a Signal contact's: back to the Telegram person it was (in a
                // one-to-one chat, the chat's id is theirs; see `telegram_sender`).
                let person = RecipientId::try_from(format!("tg:user{key}").as_str())
                    .map_err(|_| DbError::Invalid("telegram sender"))?;
                tx.save_recipient(&person, &saved.name).await?;
                person.as_str().to_owned()
            };
            // As the commit does: when the author already has a message at that time,
            // a millisecond later, within the second. Never dropped: if no time is free
            // it stays where it was.
            let mut placed = None;
            for at in
                (0..=SAME_SECOND_MS).filter_map(|ms| sent.checked_add(i64::try_from(ms).ok()?))
            {
                let done = sqlx::query(
                    "UPDATE OR IGNORE messages SET chat = ?, author = ?, sent_at_ms = ? WHERE seq = ?",
                )
                .bind(to.chat.id.as_str())
                .bind(&author)
                .bind(at)
                .bind(seq)
                .execute(tx.conn())
                .await?;
                if done.rows_affected() > 0 {
                    placed = Some(at);
                    break;
                }
            }
            match placed {
                Some(at) => {
                    moved.messages += 1;
                    newest = newest.max(at);
                }
                None => moved.not_moved += 1,
            }
        }
        match to {
            Some(to) => {
                sqlx::query("UPDATE telegram_saved_chats SET chat = ? WHERE batch = ? AND key = ?")
                    .bind(to.chat.id.as_str())
                    .bind(batch)
                    .bind(key)
                    .execute(tx.conn())
                    .await?;
                sqlx::query(
                    "UPDATE chats SET last_activity_ms = max(last_activity_ms, ?) WHERE id = ?",
                )
                .bind(newest)
                .bind(to.chat.id.as_str())
                .execute(tx.conn())
                .await?;
                moved.changed.push(to.chat.id.clone());
            }
            None => {
                sqlx::query("DELETE FROM telegram_saved_chats WHERE batch = ? AND key = ?")
                    .bind(batch)
                    .bind(key)
                    .execute(tx.conn())
                    .await?;
            }
        }
        let gone = sqlx::query(
            "DELETE FROM chats WHERE id = ? AND local_only = 1 \
             AND NOT EXISTS (SELECT 1 FROM messages WHERE chat = chats.id)",
        )
        .bind(from.as_str())
        .execute(tx.conn())
        .await?;
        if gone.rows_affected() > 0 {
            moved.removed.push(from);
        } else {
            sqlx::query(
                "UPDATE chats SET last_activity_ms = coalesce( \
                     (SELECT max(sent_at_ms) FROM messages WHERE chat = chats.id), 0) \
                 WHERE id = ?",
            )
            .bind(from.as_str())
            .execute(tx.conn())
            .await?;
            moved.changed.push(from);
        }
        // The list's counts follow.
        sqlx::query(
            "UPDATE telegram_committed SET \
                 messages = (SELECT count(*) FROM messages WHERE import_batch = ?), \
                 chats = (SELECT count(DISTINCT chat) FROM telegram_saved_chats WHERE batch = ?) \
             WHERE batch = ?",
        )
        .bind(batch)
        .bind(batch)
        .bind(batch)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(Some(moved))
    }

    /// Removes everything an import brought: its messages (their media with them), the
    /// Lunfa-only chats it leaves empty, and its line in the list. Also undoes a commit
    /// that failed halfway. Nothing happens for a batch that brought nothing.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written (nothing changes then).
    pub async fn remove_telegram_import(&self, batch: &str) -> Result<RemovedImport, DbError> {
        let mut tx = self.pool.begin().await?;
        let chats: Vec<(String,)> = sqlx::query_as(
            "SELECT DISTINCT chat FROM messages WHERE import_batch = ? ORDER BY chat",
        )
        .bind(batch)
        .fetch_all(&mut *tx)
        .await?;
        let done = sqlx::query("DELETE FROM messages WHERE import_batch = ?")
            .bind(batch)
            .execute(&mut *tx)
            .await?;
        let mut removed = RemovedImport {
            messages: done.rows_affected(),
            ..RemovedImport::default()
        };
        for (chat,) in chats {
            let id =
                ChatId::try_from(chat.as_str()).map_err(|_| super::read::corrupt("chats.id"))?;
            let gone = sqlx::query(
                "DELETE FROM chats WHERE id = ? AND local_only = 1 \
                 AND NOT EXISTS (SELECT 1 FROM messages WHERE chat = chats.id)",
            )
            .bind(&chat)
            .execute(&mut *tx)
            .await?;
            if gone.rows_affected() > 0 {
                removed.removed.push(id);
            } else {
                // Its newest message may have been an imported one.
                sqlx::query(
                    "UPDATE chats SET last_activity_ms = coalesce( \
                         (SELECT max(sent_at_ms) FROM messages WHERE chat = chats.id), 0) \
                     WHERE id = ?",
                )
                .bind(&chat)
                .execute(&mut *tx)
                .await?;
                removed.changed.push(id);
            }
        }
        sqlx::query("DELETE FROM telegram_committed WHERE batch = ?")
            .bind(batch)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(removed)
    }

    /// The bytes an import keeps for an attachment, if it has any (#81). Attachments
    /// from Signal have none: they are fetched from Signal's servers.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn attachment_data(
        &self,
        message: &MessageId,
        attachment: &AttachmentId,
    ) -> Result<Option<Vec<u8>>, DbError> {
        let Ok(position) = attachment.as_str().parse::<u32>() else {
            return Ok(None);
        };
        Ok(sqlx::query_scalar(
            "SELECT d.data FROM attachment_data d JOIN messages m ON m.seq = d.message \
             WHERE m.id = ? AND d.position = ?",
        )
        .bind(message.as_str())
        .bind(i64::from(position))
        .fetch_optional(&self.pool)
        .await?)
    }
}

/// The furthest an imported message's time moves to stay unique: within its second
/// (Telegram exports keep whole seconds).
const SAME_SECOND_MS: u64 = 999;

impl Batch {
    /// Saves a Lunfa-only chat (#81): created read-only, or left as it is.
    ///
    /// # Errors
    ///
    /// As [`AppDb::save_chat`].
    pub async fn save_local_chat(&mut self, chat: &NewChat) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO chats (id, kind, title, local_only) VALUES (?, ?, ?, 1) \
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(chat.id.as_str())
        .bind(super::write::kind_str(chat.kind))
        .bind(&chat.title)
        .execute(self.conn())
        .await?;
        Ok(())
    }

    /// Saves one imported message from batch `batch`, with the bytes of its
    /// attachments where `files` has them. A message already saved by its id (a newer
    /// export of the same chat) is left alone. Telegram keeps whole seconds, so the
    /// author's other messages in the same second push its time on by a millisecond.
    /// `false` if it was not saved.
    ///
    /// # Errors
    ///
    /// As [`AppDb::save_message`].
    pub async fn save_imported(
        &mut self,
        message: &NewMessage,
        batch: &str,
        files: &[Option<Vec<u8>>],
    ) -> Result<bool, DbError> {
        let known: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM messages WHERE id = ?)")
            .bind(message.id.as_str())
            .fetch_one(self.conn())
            .await?;
        if known {
            return Ok(false);
        }
        let mut message = message.clone();
        let first = message.sent_at_ms;
        loop {
            let sent =
                i64::try_from(message.sent_at_ms).map_err(|_| DbError::Invalid("sent_at_ms"))?;
            let taken: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM messages WHERE author = ? AND sent_at_ms = ?)",
            )
            .bind(message.author.as_str())
            .bind(sent)
            .fetch_one(self.conn())
            .await?;
            if !taken {
                break;
            }
            if message.sent_at_ms >= first.saturating_add(SAME_SECOND_MS) {
                return Ok(false);
            }
            message.sent_at_ms += 1;
            message.received_at_ms = message.sent_at_ms;
        }
        if self.save_message(&message).await? != Saved::Inserted {
            return Ok(false);
        }
        let seq: i64 =
            sqlx::query_scalar("UPDATE messages SET import_batch = ? WHERE id = ? RETURNING seq")
                .bind(batch)
                .bind(message.id.as_str())
                .fetch_one(self.conn())
                .await?;
        for (position, data) in files.iter().enumerate() {
            let Some(data) = data else { continue };
            sqlx::query("INSERT INTO attachment_data (message, position, data) VALUES (?, ?, ?)")
                .bind(seq)
                .bind(i64::try_from(position).map_err(|_| DbError::Invalid("position"))?)
                .bind(data.as_slice())
                .execute(self.conn())
                .await?;
        }
        Ok(true)
    }
}
