//! Message requests (#208): which people we accepted and which are blocked, as our
//! phone or this device said last (schema 9's `chat_consent`). The chat list reads them
//! into [`crate::ChatSummary::request`] and [`crate::ChatSummary::blocked`]: a direct
//! chat is a request until it is accepted or we send something in it.

use sqlx::SqliteConnection;

use super::{AppDb, Batch, DbError};
use crate::chat::ChatId;

/// What [`AppDb::consent`] reads for one person.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Consent {
    /// We (or our phone) accepted their chat.
    pub accepted: bool,
    /// They are blocked.
    pub blocked: bool,
}

impl AppDb {
    /// What is kept for `chat`; the default (neither) when nothing is.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn consent(&self, chat: &ChatId) -> Result<Consent, DbError> {
        let row: Option<(bool, bool)> =
            sqlx::query_as("SELECT accepted, blocked FROM chat_consent WHERE chat = ?")
                .bind(chat.as_str())
                .fetch_optional(&self.pool)
                .await?;
        Ok(
            row.map_or_else(Consent::default, |(accepted, blocked)| Consent {
                accepted,
                blocked,
            }),
        )
    }

    /// Whether `chat` is accepted, so its person may get read receipts and typing: we
    /// accepted it, or sent something there, and they aren't blocked.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn is_accepted(&self, chat: &ChatId) -> Result<bool, DbError> {
        let consent = self.consent(chat).await?;
        if consent.blocked {
            return Ok(false);
        }
        Ok(consent.accepted || self.has_sent_in(chat).await?)
    }

    /// Keeps `consent` for `chat`. Returns whether it changed.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_consent(&self, chat: &ChatId, consent: Consent) -> Result<bool, DbError> {
        set_consent(&mut *self.pool.acquire().await?, chat, consent).await
    }

    /// Starts a one-to-one chat we open ourselves (`open_direct_chat`). A new one is saved
    /// with its activity at `now_ms`, so it comes first, and accepted, since we write
    /// first. One already there is left as it is: a message request is answered only by
    /// its own Accept, which tells the phone (#208). Returns whether it was new.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn start_chat(
        &self,
        chat: &crate::db::NewChat,
        now_ms: u64,
    ) -> Result<bool, DbError> {
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query(
            "INSERT INTO chats (id, kind, title, last_activity_ms) VALUES (?, ?, ?, ?) \
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(chat.id.as_str())
        .bind(super::write::kind_str(chat.kind))
        .bind(&chat.title)
        .bind(i64::try_from(now_ms).unwrap_or(i64::MAX))
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if !inserted {
            return Ok(false);
        }
        let blocked: Option<bool> =
            sqlx::query_scalar("SELECT blocked FROM chat_consent WHERE chat = ?")
                .bind(chat.id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        set_consent(
            &mut tx,
            &chat.id,
            Consent {
                accepted: true,
                blocked: blocked.unwrap_or(false),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(inserted)
    }

    /// Makes `blocked` the whole block list, as our phone's block list sync does:
    /// everyone in it is blocked, everyone else unblocked. Returns the chats that
    /// changed.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_block_list(&self, blocked: &[ChatId]) -> Result<Vec<ChatId>, DbError> {
        let mut tx = self.pool.begin().await?;
        let before: Vec<String> =
            sqlx::query_scalar("SELECT chat FROM chat_consent WHERE blocked = 1")
                .fetch_all(&mut *tx)
                .await?;
        let mut changed = Vec::new();
        for chat in &before {
            if !blocked.iter().any(|b| b.as_str() == chat) {
                sqlx::query("UPDATE chat_consent SET blocked = 0 WHERE chat = ?")
                    .bind(chat)
                    .execute(&mut *tx)
                    .await?;
                changed.push(
                    ChatId::try_from(chat.as_str())
                        .map_err(|_| DbError::Invalid("chat_consent.chat"))?,
                );
            }
        }
        for chat in blocked {
            if before.iter().any(|b| b == chat.as_str()) {
                continue;
            }
            sqlx::query(
                "INSERT INTO chat_consent (chat, accepted, blocked) VALUES (?, 0, 1) \
                 ON CONFLICT (chat) DO UPDATE SET blocked = 1",
            )
            .bind(chat.as_str())
            .execute(&mut *tx)
            .await?;
            drop_receipt_person(&mut tx, chat).await?;
            changed.push(chat.clone());
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// Deletes `chat` from this device: its messages, attachments, row and read mark,
    /// and its person's place on the read-receipt list (#85). What is kept about its
    /// person ([`AppDb::consent`]) stays, so a request deleted comes back as a request if
    /// they write again. Returns whether the chat was saved.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn remove_chat(&self, chat: &ChatId) -> Result<bool, DbError> {
        // Messages, and their attachments, reactions and mentions, go with the row
        // (ON DELETE CASCADE).
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM read_marks WHERE chat = ?")
            .bind(chat.as_str())
            .execute(&mut *tx)
            .await?;
        drop_receipt_person(&mut tx, chat).await?;
        let done = sqlx::query("DELETE FROM chats WHERE id = ?")
            .bind(chat.as_str())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(done.rows_affected() > 0)
    }
}

impl Batch {
    /// [`AppDb::set_consent`], in this batch: the history import keeps what the phone
    /// had.
    ///
    /// # Errors
    ///
    /// As [`AppDb::set_consent`]; the batch stays usable.
    pub async fn set_consent(&mut self, chat: &ChatId, consent: Consent) -> Result<bool, DbError> {
        set_consent(self.conn(), chat, consent).await
    }
}

/// Takes `chat`'s person off the read-receipt list (#85): blocking or deleting them
/// does, so no read receipt goes to someone blocked, nor to someone quietly forgotten.
async fn drop_receipt_person(conn: &mut SqliteConnection, chat: &ChatId) -> Result<(), DbError> {
    sqlx::query("DELETE FROM receipt_people WHERE chat = ?")
        .bind(chat.as_str())
        .execute(conn)
        .await?;
    Ok(())
}

async fn set_consent(
    conn: &mut SqliteConnection,
    chat: &ChatId,
    consent: Consent,
) -> Result<bool, DbError> {
    if consent.blocked {
        drop_receipt_person(&mut *conn, chat).await?;
    }
    let done = sqlx::query(
        "INSERT INTO chat_consent (chat, accepted, blocked) VALUES (?, ?, ?) \
         ON CONFLICT (chat) DO UPDATE SET accepted = excluded.accepted, \
             blocked = excluded.blocked \
         WHERE accepted != excluded.accepted OR blocked != excluded.blocked",
    )
    .bind(chat.as_str())
    .bind(consent.accepted)
    .bind(consent.blocked)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

#[cfg(test)]
mod tests;
