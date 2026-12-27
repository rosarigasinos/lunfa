//! Signal on-device backups (#45, `SPEC.md` "History: import and backups"): the recovery
//! key that opens one.
//!
//! Signal for Android, iOS and Desktop write on-device backups into a `SignalBackups`
//! folder: one `signal-backup-YYYY-MM-DD-HH-MM-SS` folder per backup (`main`, the
//! encrypted Backups.proto frames; `metadata`; `files`, the list of media it uses) and
//! a shared `files` folder of deduplicated media. They are encrypted with keys derived
//! from the account's recovery key (libsignal's "account entropy pool"), the 64
//! letters and digits Signal shows under Settings > Chats > Backups.

use std::fmt;

use zeroize::Zeroizing;

/// The folder the demo backend imports a made-up backup from.
pub const DEMO_BACKUP_PATH: &str = "/demo/SignalBackups";
/// The made-up backup's name in the demo.
pub const DEMO_BACKUP_SNAPSHOT: &str = "signal-backup-2026-12-20-10-00-00";

/// The recovery key the demo's backup takes (any well-formed key does).
#[must_use]
pub fn demo_recovery_key() -> RecoveryKey {
    RecoveryKey(Zeroizing::new("0".repeat(RECOVERY_KEY_CHARS)))
}

/// The length of a recovery key, without spaces.
pub const RECOVERY_KEY_CHARS: usize = 64;

/// An account's recovery key. Wiped on drop; never printed. On the wire (the
/// `import_backup` command) a plain JSON string; [`RecoveryKey::new`] checks it.
#[derive(Clone, PartialEq, Eq)]
pub struct RecoveryKey(Zeroizing<String>);

/// Why a recovery key was refused. Never holds the key or a part of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidRecoveryKey {
    /// Not 64 letters and digits once spaces and dashes are taken out.
    #[error("a recovery key is {RECOVERY_KEY_CHARS} letters and digits; this one has {0}")]
    Length(usize),
    /// Something other than a letter, a digit, a space or a dash.
    #[error("a recovery key has only letters and digits")]
    Character,
}

impl RecoveryKey {
    /// Reads a recovery key as people type or paste it: Signal shows it in groups of
    /// four, so spaces, line breaks and dashes are dropped, and capitals made small.
    /// Takes the text by value, so the caller's copy is the one wiped.
    ///
    /// # Errors
    ///
    /// [`InvalidRecoveryKey`] if what is left is not 64 letters and digits.
    pub fn new(text: String) -> Result<Self, InvalidRecoveryKey> {
        let text = Zeroizing::new(text);
        let mut key = Zeroizing::new(String::with_capacity(RECOVERY_KEY_CHARS));
        for c in text.chars() {
            if c.is_whitespace() || c == '-' {
                continue;
            }
            if !c.is_ascii_alphanumeric() {
                return Err(InvalidRecoveryKey::Character);
            }
            key.push(c.to_ascii_lowercase());
        }
        if key.len() == RECOVERY_KEY_CHARS {
            Ok(Self(key))
        } else {
            Err(InvalidRecoveryKey::Length(key.len()))
        }
    }

    /// The 64 small letters and digits.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryKey(..)")
    }
}

impl serde::Serialize for RecoveryKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for RecoveryKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Zeroizing::new(String::deserialize(deserializer)?);
        Self::new(String::clone(&text)).map_err(serde::de::Error::custom)
    }
}

/// What a backup import does with the backup's photos and files
/// ([`crate::Command::ImportBackup`]'s `media`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupMedia {
    /// Copy them into the account's encrypted database, so they stay when the backup
    /// folder is moved or deleted. Costs their size on disk again
    /// ([`BackupInspected::media_bytes`]).
    #[default]
    Copy,
    /// Leave them in the backup folder and read them from there each time one is
    /// shown. They stop loading if the folder moves, is deleted or its drive is gone.
    InFolder,
}

/// What a backup holds, from [`crate::Command::InspectBackup`]: enough to warn about
/// the disk space a copy takes before the import starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BackupInspected {
    /// The backup's folder name, as [`BackupFound::snapshot`].
    pub snapshot: String,
    /// Photos and files the backup has in its media folder.
    pub media_files: u64,
    /// Their size on disk: what [`BackupMedia::Copy`] adds, give or take.
    pub media_bytes: u64,
    /// Photos and files the backup lists but its media folder lacks.
    pub missing_files: u64,
}

/// The demo's answer to [`crate::Command::InspectBackup`].
#[must_use]
pub fn demo_inspected() -> BackupInspected {
    BackupInspected {
        snapshot: DEMO_BACKUP_SNAPSHOT.to_owned(),
        media_files: 120,
        media_bytes: 380 * 1024 * 1024,
        missing_files: 0,
    }
}

/// A backup an import started from ([`crate::Event::BackupImportStarted`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFound {
    /// The backup's folder name, such as `signal-backup-2026-12-20-10-00-00`: which of
    /// the backups in the folder was picked (the newest).
    pub snapshot: String,
}

/// Where the demo backend "writes" a backup ([`crate::Command::CreateBackup`]): it
/// writes nothing.
pub const DEMO_BACKUP_TARGET: &str = "/demo/Backups";

/// Where making a backup is ([`crate::Event::BackupCreate`]). On the wire an object whose
/// `state` says which, with the state's fields beside it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BackupCreation {
    /// Asking the phone for the key a backup must carry (its media key). Keep Signal
    /// open on the phone; this waits up to [`MEDIA_KEY_WAIT_SECS`].
    WaitingForPhone,
    /// Writing the chats and messages.
    Writing {
        /// Messages written so far.
        done_messages: u64,
        /// Messages to write.
        total_messages: u64,
    },
    /// Reading the backup back with Signal's own checker before keeping it.
    Checking,
    /// The backup is written and checked, and Signal on a phone can restore it.
    Done {
        /// Its folder's name, such as `signal-backup-2026-12-26-10-00-00`, in the
        /// `SignalBackups` folder.
        snapshot: String,
        /// The `SignalBackups` folder it is in.
        folder: String,
        /// Chats in it.
        chats: u64,
        /// Messages in it.
        messages: u64,
        /// Messages left out: disappearing ones, view-once media, and kinds a backup
        /// from Lunfa doesn't hold yet (stickers, calls, group changes).
        skipped: u64,
        /// Photos and files it holds a copy of, in the shared `files` folder.
        #[serde(default)]
        files: u64,
        /// Photos and files it has no copy of, because Lunfa couldn't read them (gone
        /// from Signal's servers, or over [`crate::VIDEO_MAX_BYTES`]). Their messages
        /// stay, and a phone shows them as files it can't get, or downloads them if
        /// Signal still has them.
        files_left_out: u64,
    },
    /// Nothing was kept: a half-written backup is removed.
    Failed {
        /// Why.
        reason: BackupCreateFailure,
    },
}

/// Why making a backup stopped, in [`BackupCreation::Failed`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, strum::IntoStaticStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum BackupCreateFailure {
    /// The phone didn't send its media key in time: open Signal on it and try again.
    NoMediaKey,
    /// The account's history could not be read.
    NotRead,
    /// The folder could not be written: full, read-only or gone.
    NotWritten,
    /// Signal's checker refused what Lunfa wrote. A bug in Lunfa: please report it.
    CheckFailed,
}

/// How long making a backup waits for the phone's media key
/// ([`BackupCreation::WaitingForPhone`]).
pub const MEDIA_KEY_WAIT_SECS: u64 = 120;

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqr";

    #[test]
    fn a_key_is_read_as_signal_shows_it() {
        let grouped: String = KEY
            .as_bytes()
            .chunks(4)
            .map(|c| std::str::from_utf8(c).unwrap().to_ascii_uppercase())
            .collect::<Vec<_>>()
            .join(" ");
        let key = RecoveryKey::new(grouped).unwrap();
        assert_eq!(key.as_bytes(), KEY.as_bytes());
        assert_eq!(RecoveryKey::new(format!("{KEY}\n")).unwrap(), key);
    }

    #[test]
    fn a_wrong_key_is_refused_without_echoing_it() {
        assert_eq!(
            RecoveryKey::new("abc".to_owned()),
            Err(InvalidRecoveryKey::Length(3))
        );
        let bad = format!("{}!", KEY.get(1..).unwrap());
        let err = RecoveryKey::new(bad).unwrap_err();
        assert_eq!(err, InvalidRecoveryKey::Character);
        assert!(!err.to_string().contains("0123"));
        let key = RecoveryKey::new(KEY.to_owned()).unwrap();
        assert_eq!(format!("{key:?}"), "RecoveryKey(..)");
    }

    #[test]
    fn a_key_round_trips_through_json() {
        let key = RecoveryKey::new(KEY.to_owned()).unwrap();
        let json = serde_json::to_string(&key).unwrap();
        assert_eq!(serde_json::from_str::<RecoveryKey>(&json).unwrap(), key);
        assert!(serde_json::from_str::<RecoveryKey>("\"short\"").is_err());
    }
}
