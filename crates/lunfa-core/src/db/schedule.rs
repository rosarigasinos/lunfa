//! Scheduled sends in the app database (#39): the core's
//! [`Scheduler`](crate::schedule) writes through to here so schedules survive restarts.

use super::{AppDb, DbError};
use crate::chat::{ChatId, MessageId, ScheduleId};
use crate::schedule::{ScheduleState, ScheduledSend};

type Row = (
    String,
    String,
    String,
    Option<String>,
    i64,
    String,
    Option<String>,
);

impl AppDb {
    /// Every scheduled send, soonest first.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read or holds a value it shouldn't.
    pub async fn scheduled_sends(&self) -> Result<Vec<ScheduledSend>, DbError> {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, chat, body, quote, send_at_ms, state, error \
             FROM scheduled_sends ORDER BY send_at_ms, id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(from_row).collect()
    }

    /// Saves `send`, replacing the one with its id.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] if its time does not fit; [`DbError::Sql`] if the database
    /// cannot be written.
    pub async fn save_scheduled_send(&self, send: &ScheduledSend) -> Result<(), DbError> {
        let at = i64::try_from(send.send_at_ms).map_err(|_| DbError::Invalid("send_at_ms"))?;
        let (state, error) = match &send.state {
            ScheduleState::Waiting => ("waiting", None),
            ScheduleState::Missed => ("missed", None),
            ScheduleState::Failed { error } => ("failed", Some(error.as_str())),
        };
        sqlx::query(
            "INSERT OR REPLACE INTO scheduled_sends \
             (id, chat, body, quote, send_at_ms, state, error) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(send.id.as_str())
        .bind(send.chat.as_str())
        .bind(&send.text)
        .bind(send.quote.as_ref().map(MessageId::as_str))
        .bind(at)
        .bind(state)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Removes a scheduled send. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be written.
    pub async fn remove_scheduled_send(&self, id: &ScheduleId) -> Result<bool, DbError> {
        let done = sqlx::query("DELETE FROM scheduled_sends WHERE id = ?")
            .bind(id.as_str())
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }
}

fn from_row(row: Row) -> Result<ScheduledSend, DbError> {
    let (id, chat, text, quote, at, state, error) = row;
    let bad = super::read::corrupt;
    let state = match state.as_str() {
        "waiting" => ScheduleState::Waiting,
        "missed" => ScheduleState::Missed,
        "failed" => ScheduleState::Failed {
            error: error.unwrap_or_default(),
        },
        _ => return Err(bad("scheduled_sends.state")),
    };
    Ok(ScheduledSend {
        id: ScheduleId::try_from(id).map_err(|_| bad("scheduled_sends.id"))?,
        chat: ChatId::try_from(chat).map_err(|_| bad("scheduled_sends.chat"))?,
        text,
        quote: quote
            .map(MessageId::try_from)
            .transpose()
            .map_err(|_| bad("scheduled_sends.quote"))?,
        send_at_ms: u64::try_from(at).map_err(|_| bad("scheduled_sends.send_at_ms"))?,
        state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{APP_DB_FILE, DbKey};

    #[tokio::test]
    async fn schedules_survive_a_reopen_and_can_be_replaced_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_DB_FILE);
        let key = DbKey::from_bytes([3; 32]);
        let db = AppDb::open(&path, &key).await.unwrap();
        let mut send = ScheduledSend {
            id: ScheduleId::try_from("sch-1").unwrap(),
            chat: ChatId::try_from("aci:ana").unwrap(),
            text: "feliz cumple 🎂".into(),
            quote: Some(MessageId::try_from("10:aci:ana").unwrap()),
            send_at_ms: 2_000,
            state: ScheduleState::Waiting,
        };
        db.save_scheduled_send(&send).await.unwrap();
        send.state = ScheduleState::Failed {
            error: "offline".into(),
        };
        db.save_scheduled_send(&send).await.unwrap();
        let mut early = send.clone();
        early.id = ScheduleId::try_from("sch-0").unwrap();
        early.send_at_ms = 1_000;
        early.quote = None;
        early.state = ScheduleState::Missed;
        db.save_scheduled_send(&early).await.unwrap();
        db.close().await;

        let db = AppDb::open(&path, &key).await.unwrap();
        assert_eq!(
            db.scheduled_sends().await.unwrap(),
            [early.clone(), send.clone()]
        );
        assert!(db.remove_scheduled_send(&send.id).await.unwrap());
        assert!(!db.remove_scheduled_send(&send.id).await.unwrap());
        assert_eq!(db.scheduled_sends().await.unwrap(), [early]);
        db.close().await;
    }
}
