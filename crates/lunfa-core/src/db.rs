//! Lunfa's app database: one SQLCipher file per account ([`APP_DB_FILE`] in the account's
//! directory), holding chats, messages, reactions, attachments and the full-text index
//! (`SPEC.md`, "Storage and secrets"; #28). The schema is in `migrations/`.
//!
//! - **Always encrypted.** [`AppDb::open`] refuses to run on an SQLite build without
//!   SQLCipher ([`DbError::NotEncrypted`]), and a wrong key or a plaintext file is
//!   [`DbError::WrongKey`], never a fresh empty database over the old one.
//! - **The key** is a random 256 bits ([`DbKey`]) given to SQLCipher as a raw key, so
//!   SQLCipher skips its own passphrase KDF. Where it comes from (the OS keyring, or a
//!   passphrase through Argon2id) is the next slice of #28.
//! - **Never logged.** sqlx logs the statements it runs, and the key is set with one, so
//!   statement logging is off for this database.
//! - **Writing** ([`AppDb::save_message`] and the rest, in `db/write.rs`) merges, never
//!   duplicates, and moves read marks, statuses and reactions only forward.
//! - **Reading** ([`AppDb::chats`], [`AppDb::messages`], in `db/read.rs`) answers in the
//!   contract's types: the chat list and timeline pages.
//!
//! Known gap: sqlx keeps the key, as text, in the pool's connect options so it can open new
//! connections, and that copy is not wiped. SQLCipher needs the key for as long as the
//! database is open anyway.

use std::fmt;
use std::path::Path;

use sqlx::sqlite::{
    SqliteConnectOptions, SqliteConnection, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{ConnectOptions as _, Connection as _};
use zeroize::Zeroizing;

mod consent;
mod export;
mod history;
mod identities;
mod kept;
mod read;
mod receipts;
mod schedule;
mod search;
mod telegram;
mod write;

pub use consent::Consent;
pub use export::{ExportChat, ExportMention, ExportMessage, ExportQuote, ExportReaction};
pub use history::PendingHistory;
pub use kept::UnkeptAttachment;
pub use read::{ChatLocalState, PREVIEW_MAX_CHARS, StoredAttachment};
pub use search::{FoundMessage, SearchFrom};
pub use telegram::{ChatMove, RemovedImport};
pub use write::{
    Batch, Change, Expired, GroupCallState, NewAttachment, NewChat, NewExtras, NewMention,
    NewMessage, NewQuote, OpenGroupCall, PENDING_CHANGE_MAX_AGE_MS, RecipientId, Saved,
};

/// The app database's file name inside an account directory.
pub const APP_DB_FILE: &str = "lunfa.sqlite";

/// SQLite's result code for "file is not a database": what SQLCipher answers when the key
/// does not decrypt the file.
const SQLITE_NOTADB: &str = "26";

/// The HKDF info for [`DbKey::presage_store_key`]. Never change it: stores made with it
/// would no longer open.
pub const PRESAGE_STORE_KEY_INFO: &[u8] = b"lunfa/presage-store/v1";

/// The length of [`DbKey::pragma_value`]: `"x'`, 64 hex digits, `'"`.
const PRAGMA_KEY_LEN: usize = 3 + 64 + 2;

/// The 256-bit key that encrypts one account's app database. Wiped on drop; never printed.
pub struct DbKey(Zeroizing<[u8; 32]>);

impl DbKey {
    /// A key from its bytes. Takes them by value so the caller's copy can be wiped.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// A new random key from the OS's random source, made in place (no unwiped copy).
    ///
    /// # Errors
    ///
    /// If the OS has no random source to give.
    pub fn random() -> Result<Self, getrandom::Error> {
        let mut key = Zeroizing::new([0u8; 32]);
        getrandom::fill(key.as_mut_slice())?;
        Ok(Self(key))
    }

    /// A key copied from `bytes`, which must be exactly 32 long.
    #[must_use]
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        let mut key = Zeroizing::new([0u8; 32]);
        if bytes.len() != key.len() {
            return None;
        }
        key.copy_from_slice(bytes);
        Some(Self(key))
    }

    /// The key's bytes, to store it.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        self.0.as_slice()
    }

    /// The key for presage's store of the same account: HKDF-SHA256 of this key, with
    /// [`PRESAGE_STORE_KEY_INFO`]. One secret in the keyring (or `key.wrapped`) opens
    /// both databases, and neither key reveals the other.
    #[must_use]
    pub fn presage_store_key(&self) -> Self {
        let mut out = Zeroizing::new([0u8; 32]);
        hkdf::Hkdf::<sha2::Sha256>::new(None, self.0.as_slice())
            .expand(PRESAGE_STORE_KEY_INFO, out.as_mut_slice())
            .unwrap_or_else(|_| unreachable!("32 bytes is a valid HKDF-SHA256 length"));
        Self(out)
    }

    /// The value for `PRAGMA key` (SQLCipher's raw-key form, `"x'<64 hex digits>'"`), for
    /// a database the core doesn't open itself: presage's store.
    #[must_use]
    pub fn sqlcipher_pragma(&self) -> Zeroizing<String> {
        self.pragma_value()
    }

    /// The value for `PRAGMA key`: SQLCipher's raw-key form, `"x'<64 hex digits>'"`.
    fn pragma_value(&self) -> Zeroizing<String> {
        // Sized exactly: growing would leave an unwiped copy of the key behind.
        let mut value = Zeroizing::new(String::with_capacity(PRAGMA_KEY_LEN));
        value.push_str("\"x'");
        for byte in self.0.iter() {
            for nibble in [byte >> 4, byte & 0x0f] {
                let digit = if nibble < 10 {
                    b'0' + nibble
                } else {
                    b'A' + (nibble - 10)
                };
                value.push(char::from(digit));
            }
        }
        value.push_str("'\"");
        value
    }
}

impl fmt::Debug for DbKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DbKey(..)")
    }
}

/// Failure to open or use the app database. Messages never contain keys or content.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DbError {
    /// This build's SQLite has no SQLCipher, so the data would be stored in plaintext.
    #[error("this build's SQLite cannot encrypt (no SQLCipher); refusing to store data")]
    NotEncrypted,
    /// The key does not decrypt the file, or the file is not an encrypted Lunfa database.
    #[error("the key does not open this database, or it is not a Lunfa database")]
    WrongKey,
    /// A newer Lunfa made or updated this database: its schema has changes this build
    /// doesn't know, so it is left as it is.
    #[error("this data was made by a newer version of Lunfa: update Lunfa to open it")]
    NewerSchema,
    /// The schema could not be brought up to date.
    #[error("could not update the database schema")]
    Migrate(#[source] sqlx::migrate::MigrateError),
    /// A value can't be stored as given (a time or size past what SQLite holds, say).
    /// Says which field, never its value.
    #[error("cannot store this value: {0}")]
    Invalid(&'static str),
    /// The chat or message asked for is not in the database. Says which kind, never
    /// its id.
    #[error("no such {0} in the database")]
    NotFound(&'static str),
    /// Opening or querying the database failed.
    #[error("database error: {}", sql_cause(.0))]
    Sql(#[source] sqlx::Error),
    /// The file is shorter than one page, so a key can't be checked against it without
    /// its `-wal` log (which [`key_opens`] never reads).
    #[error(
        "the database file is too short to check a key against (its data may still be in its log)"
    )]
    TooShortToCheck,
}

/// What went wrong in `err`, for logs and error messages: SQLite's own message and code,
/// or the kind of failure. Never a stored value or a bound parameter (a decode error's
/// text can quote one), so it is safe to log.
fn sql_cause(err: &sqlx::Error) -> String {
    match err {
        sqlx::Error::Database(db) => match db.code() {
            Some(code) => format!("{} (SQLite code {code})", db.message()),
            None => db.message().to_owned(),
        },
        sqlx::Error::PoolTimedOut => {
            "timed out waiting for the connection (something else holds it)".to_owned()
        }
        sqlx::Error::PoolClosed => "the database was closed".to_owned(),
        sqlx::Error::WorkerCrashed => "the database worker stopped".to_owned(),
        sqlx::Error::Io(io) => format!("input/output error ({:?})", io.kind()),
        sqlx::Error::RowNotFound => "no such row".to_owned(),
        sqlx::Error::ColumnDecode { index, .. } => {
            format!("a stored value could not be read (column {index})")
        }
        sqlx::Error::ColumnNotFound(name) => format!("no column {name}"),
        sqlx::Error::Protocol(what) => what.clone(),
        _ => "unexpected failure".to_owned(),
    }
}

impl From<sqlx::Error> for DbError {
    fn from(err: sqlx::Error) -> Self {
        let not_a_database = err
            .as_database_error()
            .and_then(|db| db.code())
            .is_some_and(|code| code == SQLITE_NOTADB);
        if not_a_database {
            Self::WrongKey
        } else {
            Self::Sql(err)
        }
    }
}

/// One account's open app database. Cheap to clone: clones share the connection.
///
/// **Close it with [`AppDb::close`] before the process exits.** Dropping it leaves sqlx's
/// connection thread to close SQLite on its own, and if that races the process exiting,
/// SQLCipher frees its cipher state while the C runtime tears the libraries down, and the
/// process crashes with SIGSEGV (seen in CI on 08/12/2026).
#[derive(Debug, Clone)]
pub struct AppDb {
    pool: SqlitePool,
}

impl AppDb {
    /// Opens the database at `path` with `key`, creating it if the file does not exist,
    /// and brings its schema up to date.
    ///
    /// # Errors
    ///
    /// - [`DbError::NotEncrypted`] if SQLite was built without SQLCipher.
    /// - [`DbError::WrongKey`] if the file exists but `key` does not decrypt it, including
    ///   a plaintext SQLite file.
    /// - [`DbError::NewerSchema`] if a newer Lunfa has updated the file.
    /// - [`DbError::Migrate`] or [`DbError::Sql`] if the file cannot be opened or updated.
    pub async fn open(path: &Path, key: &DbKey) -> Result<Self, DbError> {
        // The key check connects with pragmas that don't read the file. Under a wrong key
        // the first read fails, and a connection that fails inside sqlx (in `connect`, or
        // in a pool after an error) is dropped there without being closed (see the type's
        // docs). `synchronous` reads the file, so only the pool sets it.
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .pragma("key", String::clone(&key.pragma_value()))
            // SQLCipher prints its own errors straight to stderr, past the log and its
            // redaction ("hmac check failed" three times for a wrong key). Lunfa says what
            // went wrong itself. The level is SQLCipher's, for the whole process.
            .pragma("cipher_log_level", "NONE")
            .foreign_keys(true)
            .disable_statement_logging();

        // Check the key on one connection of our own, closed whatever the outcome, before
        // any pool exists.
        let mut conn = SqliteConnection::connect_with(&options).await?;
        let checked = check_and_set_up(&mut conn).await;
        let closed = conn.close().await;
        checked?;
        closed?;

        // One connection: the core thread is the only writer, and reads are small.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.synchronous(SqliteSynchronous::Normal))
            .await?;
        let migrated = sqlx::migrate!().run(&pool).await;
        if let Err(err) = migrated {
            pool.close().await;
            return Err(match err {
                sqlx::migrate::MigrateError::Execute(sql) => DbError::from(sql),
                // Applied, but not among this build's migrations: a newer build's.
                sqlx::migrate::MigrateError::VersionMissing(_) => DbError::NewerSchema,
                other => DbError::Migrate(other),
            });
        }
        Ok(Self { pool })
    }

    /// The newest schema version applied.
    ///
    /// # Errors
    ///
    /// [`DbError::Sql`] if the database cannot be read.
    pub async fn schema_version(&self) -> Result<i64, DbError> {
        let version: Option<i64> =
            sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success")
                .fetch_one(&self.pool)
                .await?;
        Ok(version.unwrap_or(0))
    }

    /// Closes the database, waiting for its connection to finish.
    pub async fn close(self) {
        self.pool.close().await;
    }

    #[cfg(test)]
    fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

/// Fails unless SQLCipher is present and the key decrypts the file, then turns on WAL
/// (stored in the file, so every later connection uses it).
/// Whether `key` opens the app database at `path`, which must exist: reads it and
/// changes nothing. Opened immutable: SQLite reads the main file only, takes no locks
/// and makes no `-wal` or `-shm` file, so it never checkpoints the write-ahead log into
/// the file either (the last connection to close would, when Lunfa isn't running). The
/// key is checked on the file's first page, which a log never holds alone once the
/// database was closed once. For `--diagnose`, which must not touch a database it only
/// looks at.
///
/// # Errors
///
/// [`DbError::NotEncrypted`] without SQLCipher; [`DbError::Sql`] if the file can't be
/// opened (missing, unreadable).
pub async fn key_opens(path: &Path, key: &DbKey) -> Result<bool, DbError> {
    // immutable=1 reads the file alone: an empty or partial one would "open" with any
    // key, its data all in the log.
    if std::fs::metadata(path)
        .map_err(|err| DbError::Sql(err.into()))?
        .len()
        < KEY_CHECK_MIN_BYTES
    {
        return Err(DbError::TooShortToCheck);
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .immutable(true)
        .pragma("key", String::clone(&key.pragma_value()))
        .pragma("cipher_log_level", "NONE")
        .disable_statement_logging();
    let mut conn = SqliteConnection::connect_with(&options).await?;
    let checked = check_key(&mut conn).await;
    let closed = conn.close().await;
    match checked {
        Ok(()) => closed.map(|()| true).map_err(DbError::from),
        Err(DbError::WrongKey) => Ok(false),
        Err(err) => Err(err),
    }
}

/// SQLCipher's page (Lunfa keeps the default): a file with its first page written.
const KEY_CHECK_MIN_BYTES: u64 = 4096;

/// Fails with [`DbError::NotEncrypted`] without SQLCipher, and with
/// [`DbError::WrongKey`] if the connection's key doesn't decrypt the file.
async fn check_key(conn: &mut SqliteConnection) -> Result<(), DbError> {
    // Plain SQLite ignores `PRAGMA key` silently; only SQLCipher answers this.
    let version: Option<String> = sqlx::query_scalar("PRAGMA cipher_version")
        .fetch_optional(&mut *conn)
        .await?;
    if version.is_none_or(|v| v.is_empty()) {
        return Err(DbError::NotEncrypted);
    }
    // The first read of the file: fails with SQLITE_NOTADB under a wrong key.
    sqlx::query("SELECT count(*) FROM sqlite_master")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn check_and_set_up(conn: &mut SqliteConnection) -> Result<(), DbError> {
    check_key(conn).await?;
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
        .fetch_one(&mut *conn)
        .await?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(DbError::Sql(sqlx::Error::Protocol(format!(
            "the database stayed in journal mode {mode}, not WAL"
        ))));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A marker no SQLite page holds by chance: if it shows up in the file, it's plaintext.
    const MARKER: &str = "lunfa-plaintext-marker-7f3a";

    fn key(byte: u8) -> DbKey {
        DbKey::from_bytes([byte; 32])
    }

    async fn open_new(dir: &tempfile::TempDir) -> AppDb {
        AppDb::open(&dir.path().join(APP_DB_FILE), &key(1))
            .await
            .unwrap()
    }

    async fn exec(db: &AppDb, sql: &str) -> Result<(), sqlx::Error> {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(db.pool())
            .await
            .map(|_| ())
    }

    /// An older Lunfa that opens what a newer one updated says so, and leaves it as it is
    /// (the live run of 28/12 said only "could not update the database schema").
    #[tokio::test]
    async fn a_database_from_a_newer_lunfa_says_so_and_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_new(&dir).await;
        // What a newer build's migration leaves behind.
        exec(
            &db,
            "INSERT INTO _sqlx_migrations \
                 (version, description, success, checksum, execution_time) \
                 VALUES (99991231000000, 'from a newer lunfa', 1, x'00', 0)",
        )
        .await
        .unwrap();
        db.close().await;
        let err = AppDb::open(&dir.path().join(APP_DB_FILE), &key(1))
            .await
            .err()
            .expect("a newer schema doesn't open");
        assert!(matches!(err, DbError::NewerSchema), "{err:?}");
        assert!(err.to_string().contains("newer version of Lunfa"), "{err}");
        // Still there, untouched.
        let db = open_raw(&dir).await;
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM _sqlx_migrations WHERE version = 99991231000000",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(kept, 1);
        db.close().await;
    }

    /// The file as it is, opened with its key but not migrated.
    async fn open_raw(dir: &tempfile::TempDir) -> SqlitePool {
        let options = SqliteConnectOptions::new()
            .filename(dir.path().join(APP_DB_FILE))
            .pragma("key", String::clone(&key(1).pragma_value()));
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap()
    }

    /// A chat with one message from someone else, and one of ours.
    async fn sample(db: &AppDb) {
        exec(
            db,
            "INSERT INTO chats (id, kind, title, last_activity_ms) \
                 VALUES ('aci:a', 'direct', 'Ana', 20); \
             INSERT INTO messages (id, chat, author, from_me, sent_at_ms, received_at_ms, body) \
                 VALUES ('10:aci:a', 'aci:a', 'aci:a', 0, 10, 11, 'la canción de ayer'); \
             INSERT INTO messages \
                 (id, chat, author, from_me, sent_at_ms, received_at_ms, body, status) \
                 VALUES ('20:aci:me', 'aci:a', 'aci:me', 1, 20, 20, 'dale', 'sent');",
        )
        .await
        .unwrap();
    }

    #[test]
    fn the_key_is_never_printed() {
        assert_eq!(format!("{:?}", key(0xab)), "DbKey(..)");
    }

    #[test]
    fn the_key_pragma_is_sqlciphers_raw_key_form() {
        let mut bytes = [0u8; 32];
        bytes[0] = 0x2d;
        bytes[31] = 0xf9;
        let value = DbKey::from_bytes(bytes).pragma_value();
        assert_eq!(value.len(), PRAGMA_KEY_LEN);
        assert_eq!(value.capacity(), PRAGMA_KEY_LEN);
        assert!(value.starts_with("\"x'2D00"), "{}", value.as_str());
        assert!(value.ends_with("00F9'\""), "{}", value.as_str());
    }

    #[tokio::test]
    async fn a_new_database_is_created_with_the_schema() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_new(&dir).await;
        assert_eq!(db.schema_version().await.unwrap(), 20_261_227_200_000);
        sample(&db).await;
        db.close().await;
    }

    #[tokio::test]
    async fn reopening_with_the_same_key_keeps_the_data_and_migrates_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_new(&dir).await;
        sample(&db).await;
        db.close().await;

        let db = open_new(&dir).await;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM messages")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count, 2);
        let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(applied, 24);
        db.close().await;
    }

    #[tokio::test]
    async fn a_database_error_says_what_went_wrong_without_the_values() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_new(&dir).await;
        exec(&db, "CREATE TABLE t (v TEXT UNIQUE)").await.unwrap();
        exec(&db, "INSERT INTO t VALUES ('secret-value')")
            .await
            .unwrap();
        let err = DbError::from(
            exec(&db, "INSERT INTO t VALUES ('secret-value')")
                .await
                .unwrap_err(),
        );
        let text = err.to_string();
        assert!(text.contains("UNIQUE constraint failed"), "{text}");
        assert!(!text.contains("secret-value"), "{text}");

        let same = db.clone();
        db.close().await;
        let closed = DbError::from(exec(&same, "SELECT 1").await.unwrap_err());
        assert_eq!(
            closed.to_string(),
            "database error: the database was closed"
        );
    }

    #[tokio::test]
    async fn a_wrong_key_is_refused_and_the_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_DB_FILE);
        let db = open_new(&dir).await;
        sample(&db).await;
        db.close().await;
        let before = std::fs::read(&path).unwrap();

        let err = AppDb::open(&path, &key(2)).await.unwrap_err();
        assert!(matches!(err, DbError::WrongKey), "{err:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[tokio::test]
    async fn checking_a_key_changes_neither_the_file_nor_its_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_DB_FILE);
        let mut wal = path.clone().into_os_string();
        wal.push("-wal");
        let wal = std::path::PathBuf::from(wal);
        // Lengths and hashes, so a failure prints something readable.
        let digest = |bytes: &[u8]| {
            use sha2::Digest as _;
            (bytes.len(), sha2::Sha256::digest(bytes)[..8].to_vec())
        };
        let files = || {
            (
                digest(&std::fs::read(&path).unwrap()),
                std::fs::read(&wal).ok().map(|w| digest(&w)),
            )
        };
        // Lunfa running: the log holds frames not yet in the file.
        let db = open_new(&dir).await;
        sample(&db).await;
        assert!(
            std::fs::metadata(&wal).unwrap().len() > 0,
            "frames in the log"
        );
        let before = files();
        assert!(key_opens(&path, &key(1)).await.unwrap());
        assert!(!key_opens(&path, &key(2)).await.unwrap());
        assert_eq!(files(), before, "Lunfa running");
        // A file with all its data still in the log can't be checked: an error, not
        // "opens".
        let empty = dir.path().join("empty.sqlite");
        std::fs::write(&empty, b"").unwrap();
        assert!(matches!(
            key_opens(&empty, &key(1)).await,
            Err(DbError::TooShortToCheck)
        ));
        db.close().await;
        // Lunfa not running: the last close checkpointed; a check doesn't write either.
        let before = files();
        assert!(key_opens(&path, &key(1)).await.unwrap());
        assert!(!key_opens(&path, &key(2)).await.unwrap());
        assert_eq!(files(), before, "Lunfa not running");
    }

    #[tokio::test]
    async fn a_plaintext_sqlite_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_DB_FILE);
        // An ordinary, unencrypted database, as read-marks.sqlite is today.
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let plain = SqlitePool::connect_with(options).await.unwrap();
        sqlx::query("CREATE TABLE t (x INTEGER)")
            .execute(&plain)
            .await
            .unwrap();
        plain.close().await;

        let err = AppDb::open(&path, &key(1)).await.unwrap_err();
        assert!(matches!(err, DbError::WrongKey), "{err:?}");
    }

    #[tokio::test]
    async fn nothing_reaches_the_disk_in_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APP_DB_FILE);
        let db = open_new(&dir).await;
        exec(
            &db,
            &format!(
                "INSERT INTO chats (id, kind, title) VALUES ('aci:a', 'direct', '{MARKER}'); \
                 INSERT INTO messages (id, chat, author, from_me, sent_at_ms, received_at_ms, body) \
                     VALUES ('1:aci:a', 'aci:a', 'aci:a', 0, 1, 1, '{MARKER}');"
            ),
        )
        .await
        .unwrap();

        // The write-ahead log holds the newest pages before a checkpoint: check it too.
        let wal = dir.path().join(format!("{APP_DB_FILE}-wal"));
        for file in [&path, &wal] {
            let bytes = std::fs::read(file).unwrap();
            assert!(!bytes.is_empty(), "{}", file.display());
            assert!(
                !bytes.starts_with(b"SQLite format 3\0"),
                "{}",
                file.display()
            );
            assert!(
                !bytes.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()),
                "{} holds plaintext",
                file.display()
            );
        }
        db.close().await;
    }

    #[tokio::test]
    async fn search_finds_words_without_accents_and_follows_edits_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_new(&dir).await;
        sample(&db).await;
        let search = |term: &'static str| {
            let pool = db.pool().clone();
            async move {
                sqlx::query_scalar::<_, String>(
                    "SELECT m.id FROM messages_fts f JOIN messages m ON m.seq = f.rowid \
                     WHERE messages_fts MATCH ? ORDER BY m.seq",
                )
                .bind(term)
                .fetch_all(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(search("cancion").await, ["10:aci:a"]);
        assert_eq!(search("CANCIÓN").await, ["10:aci:a"]);

        exec(
            &db,
            "UPDATE messages SET body = 'otra cosa' WHERE id = '10:aci:a'",
        )
        .await
        .unwrap();
        assert!(search("cancion").await.is_empty());
        assert_eq!(search("cosa").await, ["10:aci:a"]);

        exec(&db, "DELETE FROM messages WHERE id = '10:aci:a'")
            .await
            .unwrap();
        assert!(search("cosa").await.is_empty());
        db.close().await;
    }

    #[tokio::test]
    async fn the_schema_rejects_what_the_contract_does_not_allow() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_new(&dir).await;
        sample(&db).await;
        for bad in [
            // An unknown chat kind.
            "INSERT INTO chats (id, kind, title) VALUES ('x', 'channel', 'X')",
            // A message in a chat that doesn't exist.
            "INSERT INTO messages (id, chat, author, from_me, sent_at_ms, received_at_ms) \
                 VALUES ('1:aci:b', 'aci:nobody', 'aci:b', 0, 1, 1)",
            // The same (author, sent time) twice: imports must merge, not duplicate.
            "INSERT INTO messages (id, chat, author, from_me, sent_at_ms, received_at_ms) \
                 VALUES ('other-id', 'aci:a', 'aci:a', 0, 10, 99)",
            // A delivery status on someone else's message.
            "INSERT INTO messages (id, chat, author, from_me, sent_at_ms, received_at_ms, status) \
                 VALUES ('2:aci:a', 'aci:a', 'aci:a', 0, 2, 2, 'read')",
            // A type SQLite would otherwise coerce (STRICT tables).
            "INSERT INTO messages (id, chat, author, from_me, sent_at_ms, received_at_ms) \
                 VALUES ('3:aci:a', 'aci:a', 'aci:a', 0, 'yesterday', 3)",
            // An unknown attachment state.
            "INSERT INTO attachments (message, position, content_type, size_bytes, state) \
                 VALUES (1, 0, 'image/jpeg', 10, 'lost')",
        ] {
            assert!(exec(&db, bad).await.is_err(), "accepted: {bad}");
        }
        db.close().await;
    }

    #[tokio::test]
    async fn deleting_a_chat_removes_its_messages_reactions_and_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_new(&dir).await;
        sample(&db).await;
        exec(
            &db,
            "INSERT INTO reactions (message, author, emoji, sent_at_ms) \
                 SELECT seq, 'aci:me', '❤️', 30 FROM messages WHERE id = '10:aci:a'; \
             INSERT INTO attachments (message, position, content_type, size_bytes) \
                 SELECT seq, 0, 'image/jpeg', 1000 FROM messages WHERE id = '10:aci:a'; \
             DELETE FROM chats WHERE id = 'aci:a';",
        )
        .await
        .unwrap();
        for table in ["messages", "reactions", "attachments"] {
            let count: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
            assert_eq!(count, 0, "{table}");
        }
        db.close().await;
    }

    #[tokio::test]
    async fn unread_counts_come_from_the_read_mark() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_new(&dir).await;
        sample(&db).await;
        let unread = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM messages m JOIN chats c ON c.id = m.chat \
                 WHERE m.chat = 'aci:a' AND m.from_me = 0 AND m.sent_at_ms > c.read_up_to_ms",
            )
            .fetch_one(db.pool())
            .await
            .unwrap()
        };
        assert_eq!(unread().await, 1);
        exec(
            &db,
            "UPDATE chats SET read_up_to_ms = 10 WHERE id = 'aci:a'",
        )
        .await
        .unwrap();
        assert_eq!(unread().await, 0);
        db.close().await;
    }
}
