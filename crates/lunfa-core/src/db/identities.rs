//! Safety numbers: contacts' identity keys as last seen (`identities`), and the
//! decisions of [`crate::safety`] kept across restarts.

use super::{AppDb, DbError};
use crate::chat::ChatId;
use crate::safety::{IdentityRecord, Observed, Verified};

impl AppDb {
    /// What we know of `recipient`'s identity key (their direct chat's id).
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn identity(&self, recipient: &ChatId) -> Result<Option<IdentityRecord>, DbError> {
        let row: Option<(Vec<u8>, String, Option<i64>, bool)> = sqlx::query_as(
            "SELECT identity_key, verified, changed_at_ms, approved FROM identities \
             WHERE recipient = ?",
        )
        .bind(recipient.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|(key, verified, changed_at_ms, approved)| {
            Ok(IdentityRecord {
                key,
                verified: Verified::from_str(&verified)
                    .ok_or(DbError::Invalid("identities.verified"))?,
                changed_at_ms: changed_at_ms
                    .map(|at| {
                        u64::try_from(at).map_err(|_| DbError::Invalid("identities.changed_at_ms"))
                    })
                    .transpose()?,
                approved,
            })
        })
        .transpose()
    }

    /// Records `key` seen for `recipient` at `now_ms` ([`IdentityRecord::observe`]) and
    /// says what that was.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read or written.
    pub async fn observe_identity(
        &self,
        recipient: &ChatId,
        key: &[u8],
        now_ms: u64,
        phone_verified: Option<bool>,
    ) -> Result<(IdentityRecord, Observed), DbError> {
        let old = self.identity(recipient).await?;
        let (new, seen) = IdentityRecord::observe(old.as_ref(), key, now_ms, phone_verified);
        if old.as_ref() != Some(&new) {
            self.put_identity(recipient, &new).await?;
        }
        Ok((new, seen))
    }

    /// Accepts the change to `recipient`'s key ([`IdentityRecord::accept`]). Returns
    /// the record, or `None` if we know no key for them.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read or written.
    pub async fn accept_identity(
        &self,
        recipient: &ChatId,
    ) -> Result<Option<IdentityRecord>, DbError> {
        let Some(old) = self.identity(recipient).await? else {
            return Ok(None);
        };
        let new = old.accept();
        if new != old {
            self.put_identity(recipient, &new).await?;
        }
        Ok(Some(new))
    }

    async fn put_identity(
        &self,
        recipient: &ChatId,
        record: &IdentityRecord,
    ) -> Result<(), DbError> {
        let changed_at_ms = record
            .changed_at_ms
            .map(|at| i64::try_from(at).map_err(|_| DbError::Invalid("identities.changed_at_ms")))
            .transpose()?;
        sqlx::query(
            "INSERT INTO identities (recipient, identity_key, verified, changed_at_ms, approved) \
             VALUES (?, ?, ?, ?, ?) ON CONFLICT (recipient) DO UPDATE SET \
             identity_key = excluded.identity_key, verified = excluded.verified, \
             changed_at_ms = excluded.changed_at_ms, approved = excluded.approved",
        )
        .bind(recipient.as_str())
        .bind(&record.key)
        .bind(record.verified.as_str())
        .bind(changed_at_ms)
        .bind(record.approved)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{APP_DB_FILE, DbKey};

    #[tokio::test]
    async fn a_key_change_is_kept_across_a_restart_until_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_DB_FILE);
        let ana = ChatId::try_from("aci:00000000-0000-4000-8000-000000000042").unwrap();
        let db = AppDb::open(&path, &DbKey::from_bytes([1; 32]))
            .await
            .unwrap();
        assert_eq!(db.identity(&ana).await.unwrap(), None);
        let (_, seen) = db
            .observe_identity(&ana, b"a", 1_000, Some(true))
            .await
            .unwrap();
        assert_eq!(seen, Observed::First);
        let (_, seen) = db.observe_identity(&ana, b"b", 2_000, None).await.unwrap();
        assert_eq!(seen, Observed::Changed);
        db.close().await;

        let db = AppDb::open(&path, &DbKey::from_bytes([1; 32]))
            .await
            .unwrap();
        let kept = db.identity(&ana).await.unwrap().unwrap();
        assert_eq!(kept.verified, Verified::Unverified);
        assert_eq!(kept.changed_at_ms, Some(2_000));
        assert!(!kept.approved);
        let accepted = db.accept_identity(&ana).await.unwrap().unwrap();
        assert!(accepted.sending(2_001).is_ok());
        assert_eq!(db.identity(&ana).await.unwrap(), Some(accepted));
        let nobody = ChatId::try_from("aci:00000000-0000-4000-8000-000000000043").unwrap();
        assert_eq!(db.accept_identity(&nobody).await.unwrap(), None);
        db.close().await;
    }
}
