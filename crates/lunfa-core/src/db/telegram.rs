//! A Telegram import being staged (#81), in the app database: encrypted like the rest
//! of it, and shown in no chat. See [`crate::telegram::stage`].

use std::path::PathBuf;

use super::{AppDb, DbError};
use crate::telegram::stage::{StagedChat, StagedImport, StagedMessages, TelegramChoice};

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
}
