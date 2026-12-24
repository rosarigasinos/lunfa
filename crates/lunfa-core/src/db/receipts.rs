//! Read receipts for a few people (#85): the people on an account's list (schema 12's
//! `receipt_people`). With Signal's read-receipt setting off, they still get read
//! receipts for what we read in Lunfa, and we see their read ticks.

use super::{AppDb, DbError};
use crate::chat::ChatId;

impl AppDb {
    /// The people on the list, by their direct chat's id, sorted.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn receipt_people(&self) -> Result<Vec<ChatId>, DbError> {
        let rows: Vec<(String,)> = sqlx::query_as("SELECT chat FROM receipt_people ORDER BY chat")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(chat,)| ChatId::try_from(chat).ok())
            .collect())
    }

    /// Whether `chat`'s person is on the list and not blocked (blocking takes them off
    /// it, and this checks again).
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn is_receipt_person(&self, chat: &ChatId) -> Result<bool, DbError> {
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT 1 FROM receipt_people r WHERE r.chat = ? AND NOT EXISTS \
             (SELECT 1 FROM chat_consent c WHERE c.chat = r.chat AND c.blocked = 1)",
        )
        .bind(chat.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    /// Puts `chat`'s person on the list (`on`) or takes them off. Returns whether the
    /// list changed.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn set_receipt_person(&self, chat: &ChatId, on: bool) -> Result<bool, DbError> {
        let query = if on {
            "INSERT OR IGNORE INTO receipt_people (chat) VALUES (?)"
        } else {
            "DELETE FROM receipt_people WHERE chat = ?"
        };
        let done = sqlx::query(query)
            .bind(chat.as_str())
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{APP_DB_FILE, DbKey};

    fn person(n: u8) -> ChatId {
        ChatId::try_from(format!("aci:{n}")).unwrap()
    }

    #[tokio::test]
    async fn the_list_keeps_people_once_and_lets_them_go() {
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::open(&dir.path().join(APP_DB_FILE), &DbKey::from_bytes([9; 32]))
            .await
            .unwrap();
        assert!(db.receipt_people().await.unwrap().is_empty());
        assert!(db.set_receipt_person(&person(2), true).await.unwrap());
        assert!(db.set_receipt_person(&person(1), true).await.unwrap());
        assert!(!db.set_receipt_person(&person(1), true).await.unwrap());
        assert_eq!(
            db.receipt_people().await.unwrap(),
            vec![person(1), person(2)]
        );
        assert!(db.is_receipt_person(&person(2)).await.unwrap());
        assert!(db.set_receipt_person(&person(2), false).await.unwrap());
        assert!(!db.set_receipt_person(&person(2), false).await.unwrap());
        assert!(!db.is_receipt_person(&person(2)).await.unwrap());
        assert_eq!(db.receipt_people().await.unwrap(), vec![person(1)]);

        // Blocking or deleting someone takes them off the list.
        let blocked = crate::db::Consent {
            accepted: true,
            blocked: true,
        };
        db.set_consent(&person(1), blocked).await.unwrap();
        assert!(db.receipt_people().await.unwrap().is_empty());
        db.set_receipt_person(&person(3), true).await.unwrap();
        db.set_block_list(&[person(3)]).await.unwrap();
        assert!(db.receipt_people().await.unwrap().is_empty());
        db.set_block_list(&[]).await.unwrap();
        db.set_receipt_person(&person(4), true).await.unwrap();
        db.remove_chat(&person(4)).await.unwrap();
        assert!(db.receipt_people().await.unwrap().is_empty());
        db.close().await;
    }
}
