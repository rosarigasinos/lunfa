//! The passphrase fallback (`SPEC.md`, "Storage and secrets"; #28): when there is no OS
//! keyring, a passphrase protects an account's app database key instead.
//!
//! The passphrase does not encrypt the database. Argon2id turns it into a wrapping key,
//! which encrypts the random [`DbKey`] with AES-256-GCM into [`WRAPPED_KEY_FILE`], next to
//! the database. Changing the passphrase, or moving to or from the keyring, rewraps the
//! key; the database is never re-encrypted. Followed from
//! `research/rust-qt-signal-stack.md` §5, as gurk and Whisperfish do it.
//!
//! **Parameters** ([`KdfParams::DEFAULT`]): Argon2id v1.3, 64 MiB of memory, 3 passes,
//! 1 lane, a 16-byte random salt and a 32-byte output. That is RFC 9106's second
//! recommended setting with one lane (the `argon2` crate is single-threaded), above
//! OWASP's minimum (19 MiB, 2 passes). It takes about a quarter of a second, so it runs
//! on tokio's blocking pool. The parameters are stored in the file, so they can be raised
//! later without breaking old files.
//!
//! **File format** (version 1), all integers big-endian:
//!
//! | Bytes | What |
//! |---|---|
//! | 8 | `LUNFAKEY` |
//! | 1 | format version, `1` |
//! | 4 | Argon2id memory, KiB |
//! | 4 | Argon2id passes |
//! | 4 | Argon2id lanes |
//! | 16 | salt |
//! | 12 | AES-GCM nonce |
//! | 48 | the encrypted key and its 16-byte tag |
//!
//! Everything before the nonce is the AES-GCM associated data, so changing the parameters
//! or the salt makes the file fail to open rather than silently derive another key.
//!
//! A wrong passphrase and a damaged file look the same to AES-GCM: both are
//! [`PassphraseError::WrongPassphrase`].

use std::fmt;
use std::io::Write as _;
use std::path::Path;

use aes_gcm::aead::{Aead as _, KeyInit as _, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use zeroize::Zeroizing;

use crate::db::DbKey;

/// The wrapped key's file name inside an account directory.
pub const WRAPPED_KEY_FILE: &str = "key.wrapped";

const MAGIC: &[u8; 8] = b"LUNFAKEY";
const VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = MAGIC.len() + 1 + 4 + 4 + 4 + SALT_LEN;
const FILE_LEN: usize = HEADER_LEN + NONCE_LEN + KEY_LEN + TAG_LEN;

/// The fewest characters a new passphrase may have.
pub const PASSPHRASE_MIN_CHARS: usize = 8;
/// The most bytes a passphrase may have: a bound on the work done before Argon2id.
pub const PASSPHRASE_MAX_BYTES: usize = 1024;

/// The highest Argon2id memory cost a file may ask for, in KiB (1 GiB). A file asking
/// for more is refused, so a tampered file can't make Lunfa allocate without bound.
const MAX_MEMORY_KIB: u32 = 1024 * 1024;
/// The most passes a file may ask for.
const MAX_PASSES: u32 = 16;
/// The most lanes a file may ask for.
const MAX_LANES: u32 = 16;

/// A passphrase. Wiped on drop; never printed. On the wire (the `use_passphrase`
/// command) it is a plain JSON string.
#[derive(Clone, PartialEq, Eq)]
pub struct Passphrase(Zeroizing<String>);

impl serde::Serialize for Passphrase {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for Passphrase {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

impl Passphrase {
    /// Takes the passphrase by value, so the caller's copy is the one wiped.
    #[must_use]
    pub fn new(text: String) -> Self {
        Self(Zeroizing::new(text))
    }

    fn bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl fmt::Debug for Passphrase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Passphrase(..)")
    }
}

/// Argon2id's cost settings, as stored in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    /// Memory, in KiB.
    pub memory_kib: u32,
    /// Passes over the memory.
    pub passes: u32,
    /// Lanes.
    pub lanes: u32,
}

impl KdfParams {
    /// What new files use: see the module documentation.
    pub const DEFAULT: Self = Self {
        memory_kib: 64 * 1024,
        passes: 3,
        lanes: 1,
    };

    fn argon2(self) -> Result<argon2::Argon2<'static>, PassphraseError> {
        if self.memory_kib > MAX_MEMORY_KIB || self.passes > MAX_PASSES || self.lanes > MAX_LANES {
            return Err(PassphraseError::BadFile(
                "its Argon2id settings are out of range",
            ));
        }
        let params = argon2::Params::new(self.memory_kib, self.passes, self.lanes, Some(KEY_LEN))
            .map_err(|_| PassphraseError::BadFile("its Argon2id settings are invalid"))?;
        Ok(argon2::Argon2::new(
            argon2::Algorithm::Argon2id,
            argon2::Version::V0x13,
            params,
        ))
    }
}

/// Why a key could not be wrapped or unwrapped. Never holds the key or the passphrase.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PassphraseError {
    /// The passphrase does not open the file, or the file was changed.
    #[error("the passphrase is wrong, or the key file was changed")]
    WrongPassphrase,
    /// A new passphrase is too short or too long.
    #[error(
        "a passphrase needs at least {PASSPHRASE_MIN_CHARS} characters and at most \
         {PASSPHRASE_MAX_BYTES} bytes"
    )]
    BadPassphrase,
    /// The file is not a key file this version of Lunfa can read.
    #[error("the key file is not readable: {0}")]
    BadFile(&'static str),
    /// There is no key file.
    #[error("there is no key file at {0}")]
    Missing(std::path::PathBuf),
    /// Reading or writing the file failed.
    #[error("the key file at {path}: {source}")]
    Io {
        /// Which file.
        path: std::path::PathBuf,
        /// What failed.
        source: std::io::Error,
    },
    /// The OS gave no randomness for the salt or nonce.
    #[error("no random bytes for the key file: {0}")]
    Random(getrandom::Error),
    /// The blocking task running Argon2id did not finish.
    #[error("the passphrase work did not finish")]
    Interrupted,
}

/// Wraps `key` with `passphrase`: the bytes of a key file. Slow (Argon2id); see
/// [`write_wrapped_key`] for the async version that also saves it.
///
/// # Errors
///
/// [`PassphraseError::BadPassphrase`] for a passphrase shorter than
/// [`PASSPHRASE_MIN_CHARS`] characters or longer than [`PASSPHRASE_MAX_BYTES`];
/// [`PassphraseError::Random`] if the OS has no random source.
pub fn wrap(
    key: &DbKey,
    passphrase: &Passphrase,
    params: KdfParams,
) -> Result<Vec<u8>, PassphraseError> {
    check_new(passphrase)?;
    let mut salt = [0u8; SALT_LEN];
    getrandom::fill(&mut salt).map_err(PassphraseError::Random)?;
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(PassphraseError::Random)?;
    wrap_with(key, passphrase, params, salt, nonce)
}

pub(crate) fn check_new(passphrase: &Passphrase) -> Result<(), PassphraseError> {
    let chars = passphrase.0.chars().count();
    if chars < PASSPHRASE_MIN_CHARS || passphrase.bytes().len() > PASSPHRASE_MAX_BYTES {
        return Err(PassphraseError::BadPassphrase);
    }
    Ok(())
}

fn wrap_with(
    key: &DbKey,
    passphrase: &Passphrase,
    params: KdfParams,
    salt: [u8; SALT_LEN],
    nonce: [u8; NONCE_LEN],
) -> Result<Vec<u8>, PassphraseError> {
    let mut file = Vec::with_capacity(FILE_LEN);
    file.extend_from_slice(MAGIC);
    file.push(VERSION);
    file.extend_from_slice(&params.memory_kib.to_be_bytes());
    file.extend_from_slice(&params.passes.to_be_bytes());
    file.extend_from_slice(&params.lanes.to_be_bytes());
    file.extend_from_slice(&salt);
    let cipher = wrapping_cipher(passphrase, params, &salt)?;
    let sealed = cipher
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: key.as_bytes(),
                aad: &file,
            },
        )
        .map_err(|_| PassphraseError::BadFile("the key could not be encrypted"))?;
    file.extend_from_slice(&nonce);
    file.extend_from_slice(&sealed);
    Ok(file)
}

/// Opens a key file's bytes with `passphrase`. Slow (Argon2id); see [`read_wrapped_key`]
/// for the async version that also reads the file.
///
/// # Errors
///
/// [`PassphraseError::WrongPassphrase`] if the passphrase does not open it (or the file
/// was changed); [`PassphraseError::BadFile`] if it is not a key file, or asks for
/// Argon2id settings out of range.
pub fn unwrap(file: &[u8], passphrase: &Passphrase) -> Result<DbKey, PassphraseError> {
    if passphrase.bytes().len() > PASSPHRASE_MAX_BYTES {
        return Err(PassphraseError::WrongPassphrase);
    }
    if file.len() != FILE_LEN {
        return Err(PassphraseError::BadFile("it has the wrong length"));
    }
    let (header, rest) = file.split_at(HEADER_LEN);
    let (magic, header_rest) = header.split_at(MAGIC.len());
    if magic != MAGIC {
        return Err(PassphraseError::BadFile("it is not a Lunfa key file"));
    }
    let (version, header_rest) = header_rest.split_at(1);
    if version != [VERSION] {
        return Err(PassphraseError::BadFile(
            "it was written by a newer version of Lunfa",
        ));
    }
    let (memory, header_rest) = header_rest.split_at(4);
    let (passes, header_rest) = header_rest.split_at(4);
    let (lanes, salt) = header_rest.split_at(4);
    let params = KdfParams {
        memory_kib: be_u32(memory),
        passes: be_u32(passes),
        lanes: be_u32(lanes),
    };
    let (nonce, sealed) = rest.split_at(NONCE_LEN);
    let nonce = Nonce::try_from(nonce).map_err(|_| PassphraseError::BadFile("bad nonce"))?;
    let cipher = wrapping_cipher(passphrase, params, salt)?;
    let key = Zeroizing::new(
        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: sealed,
                    aad: header,
                },
            )
            .map_err(|_| PassphraseError::WrongPassphrase)?,
    );
    DbKey::from_slice(&key).ok_or(PassphraseError::BadFile("the key has the wrong length"))
}

fn be_u32(bytes: &[u8]) -> u32 {
    let mut word = [0u8; 4];
    word.copy_from_slice(bytes);
    u32::from_be_bytes(word)
}

/// Argon2id(passphrase, salt) as an AES-256-GCM key.
fn wrapping_cipher(
    passphrase: &Passphrase,
    params: KdfParams,
    salt: &[u8],
) -> Result<Aes256Gcm, PassphraseError> {
    let mut derived = Zeroizing::new([0u8; KEY_LEN]);
    params
        .argon2()?
        .hash_password_into(passphrase.bytes(), salt, derived.as_mut_slice())
        .map_err(|_| PassphraseError::BadFile("its Argon2id settings are invalid"))?;
    Ok(Aes256Gcm::new(&Key::<Aes256Gcm>::from(*derived)))
}

/// Wraps `key` with `passphrase` and saves it as `account_dir`'s [`WRAPPED_KEY_FILE`],
/// replacing any older one in one step (written aside, synced, then renamed). Argon2id
/// runs on tokio's blocking pool.
///
/// # Errors
///
/// As [`wrap`], and [`PassphraseError::Io`] if the file can't be written.
pub async fn write_wrapped_key(
    account_dir: &Path,
    key: DbKey,
    passphrase: Passphrase,
) -> Result<(), PassphraseError> {
    let path = account_dir.join(WRAPPED_KEY_FILE);
    let aside = account_dir.join(format!("{WRAPPED_KEY_FILE}.new"));
    write_key_file(&aside, key, passphrase).await?;
    std::fs::rename(&aside, &path).map_err(|source| PassphraseError::Io { path, source })?;
    Ok(())
}

/// Wraps `key` with `passphrase` into a key file at `path`, written and synced but not
/// put in place: the app lock rewraps every account's key this way before renaming any
/// (`crate::app_lock`).
pub(crate) async fn write_key_file(
    path: &Path,
    key: DbKey,
    passphrase: Passphrase,
) -> Result<(), PassphraseError> {
    let bytes = tokio::task::spawn_blocking(move || wrap(&key, &passphrase, KdfParams::DEFAULT))
        .await
        .map_err(|_| PassphraseError::Interrupted)??;
    let io = |source| PassphraseError::Io {
        path: path.to_owned(),
        source,
    };
    let mut file = std::fs::File::create(path).map_err(io)?;
    file.write_all(&bytes).map_err(io)?;
    file.sync_all().map_err(io)?;
    Ok(())
}

/// Reads `account_dir`'s [`WRAPPED_KEY_FILE`] and opens it with `passphrase`. Argon2id
/// runs on tokio's blocking pool.
///
/// # Errors
///
/// [`PassphraseError::Missing`] if there is no key file; otherwise as [`unwrap`], and
/// [`PassphraseError::Io`] if it can't be read.
pub async fn read_wrapped_key(
    account_dir: &Path,
    passphrase: Passphrase,
) -> Result<DbKey, PassphraseError> {
    let path = account_dir.join(WRAPPED_KEY_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(PassphraseError::Missing(path));
        }
        Err(source) => return Err(PassphraseError::Io { path, source }),
    };
    tokio::task::spawn_blocking(move || unwrap(&bytes, &passphrase))
        .await
        .map_err(|_| PassphraseError::Interrupted)?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Small settings so the tests run quickly; the format is the same.
    const QUICK: KdfParams = KdfParams {
        memory_kib: 64,
        passes: 1,
        lanes: 1,
    };

    fn pass(text: &str) -> Passphrase {
        Passphrase::new(text.to_owned())
    }

    #[test]
    fn argon2id_matches_the_reference_implementation() {
        // From the Argon2 reference implementation's tests (phc-winner-argon2,
        // src/test.c): argon2id v1.3, t=2, m=2^16 KiB, p=1, "password", "somesalt".
        let params = KdfParams {
            memory_kib: 1 << 16,
            passes: 2,
            lanes: 1,
        };
        let mut out = [0u8; 32];
        params
            .argon2()
            .unwrap()
            .hash_password_into(b"password", b"somesalt", &mut out)
            .unwrap();
        let hex: String = out.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "09316115d5cf24ed5a15a31a3ba326e5cf32edc24702987c02b6566f61913cf7"
        );
    }

    /// A key file made outside Lunfa, with Python's argon2-cffi and pyca/cryptography:
    /// key `[7; 32]`, passphrase "correct horse", Argon2id m=64 KiB t=1 p=1, salt
    /// `[1; 16]`, nonce `[2; 12]`, the header as associated data.
    const KNOWN_FILE: &str = "4c554e46414b4559010000004000000001000000010101010101010101010101\
        0101010101020202020202020202020202197d931a576d6b194fb8ddc264c2b17cbb0286f165694cee\
        53f8ae89eddd97b1a5bcd9ab4d95a5d8990af5f586925fed";

    #[test]
    fn a_known_file_opens_to_its_key() {
        // Pins the whole format against an independent implementation: a change to it
        // breaks files already on disk.
        let key = DbKey::from_bytes([7; 32]);
        let file = wrap_with(&key, &pass("correct horse"), QUICK, [1; 16], [2; 12]).unwrap();
        let hex: String = file.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, KNOWN_FILE);
        assert_eq!(file.len(), FILE_LEN);
        let opened = unwrap(&file, &pass("correct horse")).unwrap();
        assert_eq!(opened.as_bytes(), key.as_bytes());
    }

    #[test]
    fn a_wrong_passphrase_or_a_changed_file_does_not_open() {
        let key = DbKey::from_bytes([7; 32]);
        let file = wrap(&key, &pass("correct horse"), QUICK).unwrap();
        assert!(matches!(
            unwrap(&file, &pass("correct hors3")),
            Err(PassphraseError::WrongPassphrase)
        ));
        // Every byte after the magic and version is checked: the settings and salt as
        // associated data, the nonce and the sealed key by the tag.
        for at in 9..FILE_LEN {
            let mut changed = file.clone();
            changed[at] ^= 1;
            assert!(
                unwrap(&changed, &pass("correct horse")).is_err(),
                "byte {at} changed and the file still opened"
            );
        }
    }

    #[test]
    fn files_this_version_cannot_read_are_refused() {
        let key = DbKey::from_bytes([7; 32]);
        let file = wrap(&key, &pass("correct horse"), QUICK).unwrap();
        let mut other = file.clone();
        other[0] = b'X';
        assert!(matches!(
            unwrap(&other, &pass("correct horse")),
            Err(PassphraseError::BadFile(_))
        ));
        let mut newer = file.clone();
        newer[8] = 2;
        assert!(matches!(
            unwrap(&newer, &pass("correct horse")),
            Err(PassphraseError::BadFile(_))
        ));
        assert!(matches!(
            unwrap(&file[..FILE_LEN - 1], &pass("correct horse")),
            Err(PassphraseError::BadFile(_))
        ));
        // A file asking for 4 GiB of memory is refused before any is allocated.
        let mut greedy = file;
        greedy[9..13].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(
            unwrap(&greedy, &pass("correct horse")),
            Err(PassphraseError::BadFile(_))
        ));
    }

    #[test]
    fn new_passphrases_need_eight_characters() {
        let key = DbKey::from_bytes([7; 32]);
        assert!(matches!(
            wrap(&key, &pass("seven77"), QUICK),
            Err(PassphraseError::BadPassphrase)
        ));
        // Characters, not bytes: eight letters with accents are enough.
        assert!(wrap(&key, &pass("ñandúñañ"), QUICK).is_ok());
        assert!(matches!(
            wrap(&key, &pass(&"x".repeat(PASSPHRASE_MAX_BYTES + 1)), QUICK),
            Err(PassphraseError::BadPassphrase)
        ));
    }

    #[test]
    fn the_passphrase_is_never_printed() {
        let text = format!("{:?}", pass("correct horse"));
        assert!(!text.contains("horse"), "{text}");
    }

    #[tokio::test]
    async fn the_key_file_round_trips_on_disk_with_the_default_settings() {
        let dir = tempfile::tempdir().unwrap();
        let key = DbKey::random().unwrap();
        let bytes = key.as_bytes().to_vec();
        write_wrapped_key(dir.path(), key, pass("correct horse"))
            .await
            .unwrap();
        assert!(!dir.path().join(format!("{WRAPPED_KEY_FILE}.new")).exists());
        let opened = read_wrapped_key(dir.path(), pass("correct horse"))
            .await
            .unwrap();
        assert_eq!(opened.as_bytes(), bytes);
        assert!(matches!(
            read_wrapped_key(dir.path(), pass("battery staple")).await,
            Err(PassphraseError::WrongPassphrase)
        ));
        let empty = tempfile::tempdir().unwrap();
        assert!(matches!(
            read_wrapped_key(empty.path(), pass("correct horse")).await,
            Err(PassphraseError::Missing(_))
        ));
    }
}
