//! Read marks: for each chat, the time of the newest message read in it.
//!
//! presage's store keeps no read state, so Lunfa keeps it. The marks live in the
//! account's encrypted app database (its `read_marks` table) once the core has handed it
//! over. Before that, and for stores with no app database, they go to a small SQLite
//! file next to presage's store, [`MARKS_FILE`]. That file is unencrypted and lists
//! every chat id, which says who you talk to, so the first use with an app database
//! copies its marks there and deletes it (#28).
//!
//! A mark only moves forward: reading an older message never makes newer ones unread.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lunfa_core::db::AppDb;
use lunfa_core::{BackendError, ChatId};
use sqlx::Row as _;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use tokio::sync::{Mutex, watch};

/// The old marks file inside an account directory.
pub const MARKS_FILE: &str = "read-marks.sqlite";

/// One account's read marks. Cheap to clone: clones share one state.
#[derive(Debug, Clone)]
pub(crate) struct Marks {
    path: PathBuf,
    /// The account's app database, once the core hands it over.
    db: watch::Receiver<Option<AppDb>>,
    /// The marks file, while it is in use: no app database yet.
    file: Arc<Mutex<Option<SqlitePool>>>,
}

enum Backing {
    Db(AppDb),
    File(SqlitePool),
}

fn failed(what: &str) -> impl Fn(sqlx::Error) -> BackendError + '_ {
    move |err| BackendError::new(format!("could not {what} the read marks: {err}"))
}

fn db_failed(err: lunfa_core::db::DbError) -> BackendError {
    BackendError::new(format!("could not use the read marks: {err}"))
}

impl Marks {
    /// The marks of the account whose old marks file would be at `path`, kept in its app
    /// database once `db` holds one.
    pub(crate) fn new(path: &Path, db: watch::Receiver<Option<AppDb>>) -> Self {
        Self {
            path: path.to_owned(),
            db,
            file: Arc::new(Mutex::new(None)),
        }
    }

    /// Marks kept in the file at `path` only (tests, and stores with no app database).
    ///
    /// # Errors
    ///
    /// [`BackendError`] if the file cannot be opened or set up.
    #[cfg(test)]
    pub(crate) async fn open(path: &Path) -> Result<Self, BackendError> {
        let marks = Self::new(path, watch::channel(None).1);
        let pool = open_file(path).await?;
        *marks.file.lock().await = Some(pool);
        Ok(marks)
    }

    /// Closes the marks file, if open, and waits for it. Call before the process exits:
    /// a connection still closing on sqlx's worker thread races SQLite's exit cleanup.
    /// The app database is the core's to close.
    pub(crate) async fn close(&self) {
        if let Some(pool) = self.file.lock().await.take() {
            pool.close().await;
        }
    }

    /// Where the marks are now. The first call with an app database moves the file's
    /// marks into it and deletes the file.
    async fn backing(&self) -> Result<Backing, BackendError> {
        let db = self.db.borrow().clone();
        let mut file = self.file.lock().await;
        let Some(db) = db else {
            let pool = match &*file {
                Some(pool) => pool.clone(),
                None => {
                    let pool = open_file(&self.path).await?;
                    *file = Some(pool.clone());
                    pool
                }
            };
            return Ok(Backing::File(pool));
        };
        let exists = self.path.try_exists().unwrap_or(false);
        if file.is_some() || exists {
            let pool = match file.take() {
                Some(pool) => pool,
                None => open_file(&self.path).await?,
            };
            let rows = sqlx::query("SELECT chat, read_up_to FROM read_marks")
                .fetch_all(&pool)
                .await
                .map_err(failed("read"));
            pool.close().await;
            let marks: Vec<(ChatId, u64)> = rows?
                .iter()
                .filter_map(|row| {
                    let chat = ChatId::try_from(row.try_get::<String, _>(0).ok()?).ok()?;
                    let time = u64::try_from(row.try_get::<i64, _>(1).ok()?).ok()?;
                    Some((chat, time))
                })
                .collect();
            db.raise_read_marks(&marks).await.map_err(db_failed)?;
            remove_file(&self.path);
            tracing::info!(
                marks = marks.len(),
                "moved the read marks into the app database"
            );
        }
        Ok(Backing::Db(db))
    }

    /// The time of the newest message read in `chat`; 0 if none was.
    ///
    /// # Errors
    ///
    /// [`BackendError`] if the marks cannot be read.
    pub(crate) async fn get(&self, chat: &ChatId) -> Result<u64, BackendError> {
        match self.backing().await? {
            Backing::Db(db) => db.read_mark(chat).await.map_err(db_failed),
            Backing::File(pool) => {
                let row = sqlx::query("SELECT read_up_to FROM read_marks WHERE chat = ?")
                    .bind(chat.as_str())
                    .fetch_optional(&pool)
                    .await
                    .map_err(failed("read"))?;
                Ok(row
                    .and_then(|row| row.try_get::<i64, _>(0).ok())
                    .and_then(|time| u64::try_from(time).ok())
                    .unwrap_or(0))
            }
        }
    }

    /// Moves `chat`'s mark forward to `time`; an older `time` changes nothing. Returns
    /// the mark from before.
    ///
    /// # Errors
    ///
    /// [`BackendError`] if the marks cannot be written.
    pub(crate) async fn raise(&self, chat: &ChatId, time: u64) -> Result<u64, BackendError> {
        let pool = match self.backing().await? {
            Backing::Db(db) => {
                let before = db
                    .raise_read_marks(&[(chat.clone(), time)])
                    .await
                    .map_err(db_failed)?;
                return Ok(before.first().copied().unwrap_or(0));
            }
            Backing::File(pool) => pool,
        };
        let before = self.get(chat).await?;
        let time = i64::try_from(time)
            .map_err(|_| BackendError::new("a message time is out of range (a bug)"))?;
        sqlx::query(
            "INSERT INTO read_marks (chat, read_up_to) VALUES (?, ?) \
             ON CONFLICT (chat) DO UPDATE SET read_up_to = max(read_up_to, excluded.read_up_to)",
        )
        .bind(chat.as_str())
        .bind(time)
        .execute(&pool)
        .await
        .map_err(failed("save"))?;
        Ok(before)
    }
}

async fn open_file(path: &Path) -> Result<SqlitePool, BackendError> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .map_err(failed("open"))?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS read_marks (\
         chat TEXT PRIMARY KEY NOT NULL, \
         read_up_to INTEGER NOT NULL) STRICT",
    )
    .execute(&pool)
    .await
    .map_err(failed("set up"))?;
    Ok(pool)
}

/// Removes the old marks file and SQLite's files beside it.
fn remove_file(path: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match std::fs::remove_file(&name) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => tracing::warn!(error = %err, "could not delete the old read marks file"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn marks_only_move_forward_and_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MARKS_FILE);
        let chat = ChatId::try_from("note-to-self").unwrap();
        let other = ChatId::try_from("aci:00000000-0000-4000-8000-000000000001").unwrap();
        rt().block_on(async {
            let marks = Marks::open(&path).await.unwrap();
            assert_eq!(marks.get(&chat).await.unwrap(), 0);
            assert_eq!(marks.raise(&chat, 200).await.unwrap(), 0);
            assert_eq!(marks.raise(&chat, 100).await.unwrap(), 200);
            assert_eq!(marks.get(&chat).await.unwrap(), 200);
            assert_eq!(marks.raise(&chat, 300).await.unwrap(), 200);
            marks.close().await;

            let marks = Marks::open(&path).await.unwrap();
            assert_eq!(marks.get(&chat).await.unwrap(), 300);
            assert_eq!(marks.get(&other).await.unwrap(), 0);
            marks.close().await;
        });
    }

    #[test]
    fn marks_move_into_the_app_database_and_the_file_goes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MARKS_FILE);
        let chat = ChatId::try_from("note-to-self").unwrap();
        rt().block_on(async {
            let (tx, rx) = watch::channel(None);
            let marks = Marks::new(&path, rx);
            // No app database yet: the file holds them.
            assert_eq!(marks.raise(&chat, 200).await.unwrap(), 0);
            assert!(path.exists());

            let db = AppDb::open(
                &dir.path().join(lunfa_core::db::APP_DB_FILE),
                &lunfa_core::db::DbKey::from_bytes([4; 32]),
            )
            .await
            .unwrap();
            tx.send(Some(db.clone())).unwrap();
            assert_eq!(marks.get(&chat).await.unwrap(), 200, "kept");
            assert!(!path.exists(), "the plain file is gone");
            assert_eq!(db.read_mark(&chat).await.unwrap(), 200);
            assert_eq!(marks.raise(&chat, 100).await.unwrap(), 200);
            assert_eq!(marks.raise(&chat, 300).await.unwrap(), 200);
            assert_eq!(db.read_mark(&chat).await.unwrap(), 300);
            marks.close().await;
            db.close().await;
        });
    }
}
