//! Attachments whose bytes are kept in the database itself (`attachment_data`): a
//! Telegram import's (#81, `telegram.rs`) and a Signal backup's, copied out of the backup
//! folder so they stay when it is moved or deleted (#45).

use sqlx::Row as _;

use super::{AppDb, DbError};
use crate::chat::MessageId;

/// An attachment that has something to fetch it from but no bytes kept here: one a
/// backup import may copy in ([`AppDb::unkept_attachments`]).
pub struct UnkeptAttachment {
    /// Where it is in the paging order: pass the last one back as `after`.
    pub at: (i64, u32),
    /// Its message.
    pub message: MessageId,
    /// Its position in the message.
    pub position: u32,
    /// Its MIME type.
    pub content_type: String,
    /// Its size, decrypted.
    pub size_bytes: u64,
    /// What the backend saved to fetch it. Holds its key: never log it.
    pub pointer: Vec<u8>,
}

impl std::fmt::Debug for UnkeptAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnkeptAttachment")
            .field("message", &self.message)
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

impl AppDb {
    /// Up to `limit` attachments with a pointer and no bytes kept here, after `after`
    /// (an earlier page's last [`UnkeptAttachment::at`]), in a stable order.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn unkept_attachments(
        &self,
        after: Option<(i64, u32)>,
        limit: u32,
    ) -> Result<Vec<UnkeptAttachment>, DbError> {
        let (seq, position) = after.map_or((-1, -1), |(seq, p)| (seq, i64::from(p)));
        let rows = sqlx::query(
            "SELECT a.message, a.position, m.id, a.content_type, a.size_bytes, a.pointer \
             FROM attachments a JOIN messages m ON m.seq = a.message \
             WHERE a.pointer IS NOT NULL \
               AND (a.message, a.position) > (?, ?) \
               AND NOT EXISTS (SELECT 1 FROM attachment_data d \
                               WHERE d.message = a.message AND d.position = a.position) \
             ORDER BY a.message, a.position LIMIT ?",
        )
        .bind(seq)
        .bind(position)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        let mut found = Vec::with_capacity(rows.len());
        for row in rows {
            let seq: i64 = row.try_get(0)?;
            let position = u32::try_from(row.try_get::<i64, _>(1)?)
                .map_err(|_| DbError::Invalid("position"))?;
            let Ok(message) = MessageId::try_from(row.try_get::<String, _>(2)?) else {
                continue;
            };
            found.push(UnkeptAttachment {
                at: (seq, position),
                message,
                position,
                content_type: row.try_get(3)?,
                size_bytes: u64::try_from(row.try_get::<i64, _>(4)?)
                    .map_err(|_| DbError::Invalid("size_bytes"))?,
                pointer: row.try_get(5)?,
            });
        }
        Ok(found)
    }

    /// Keeps an attachment's decrypted bytes here, so it loads with no folder or
    /// network, and marks it ready. `false` if the attachment is gone or already kept.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn keep_attachment_data(
        &self,
        message: &MessageId,
        position: u32,
        data: &[u8],
    ) -> Result<bool, DbError> {
        let mut tx = self.pool.begin().await?;
        let kept = sqlx::query(
            "INSERT INTO attachment_data (message, position, data) \
             SELECT a.message, a.position, ? FROM attachments a \
             JOIN messages m ON m.seq = a.message WHERE m.id = ? AND a.position = ? \
             ON CONFLICT DO NOTHING",
        )
        .bind(data)
        .bind(message.as_str())
        .bind(i64::from(position))
        .execute(&mut *tx)
        .await?
        .rows_affected()
            > 0;
        if kept {
            sqlx::query(
                "UPDATE attachments SET state = 'ready' WHERE position = ? \
                 AND message = (SELECT seq FROM messages WHERE id = ?)",
            )
            .bind(i64::from(position))
            .bind(message.as_str())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(kept)
    }
}
