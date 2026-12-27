//! The Link & Sync archive: its keys, its encryption and its frames
//! (`research/link-and-sync.md`).
//!
//! Adapted from faro (<https://github.com/harababurel/faro>,
//! `crates/faro-presage/src/transfer.rs` at rev 80662a2, its D164; AGPL-3.0, copyright
//! the faro contributors), and checked against libsignal's `rust/message-backup` at tag
//! v0.108.2 (`src/key.rs`, `src/frame.rs`, `src/frame/forward_secrecy.rs`; AGPL-3.0-only,
//! copyright Signal Messenger, LLC) and Signal Desktop's `getMessageBackupKey`
//! (`ts/services/backups/crypto.preload.ts`, rev c1bd1e3).
//!
//! An archive is laid out like this:
//!
//! ```text
//! [ "SBACKUP\x01" | varint length | metadata ]   optional, forward-secrecy backups only
//! IV (16) | AES-256-CBC, PKCS#7 ( gzip ( varint-delimited BackupInfo, Frame, Frame… ) ) | HMAC-SHA256 (32)
//! ```
//!
//! The HMAC covers the IV and the ciphertext. Both keys come from one HKDF-SHA256:
//! input key = the backup key, salt = none (or the forward-secrecy token),
//! info = a dated label followed by the 16-byte backup id, which libsignal derives from
//! the backup key and the account's ACI; the 64 bytes out are the HMAC key, then the AES
//! key. For Link & Sync, the backup key is the one-time `ephemeral_backup_key` that the
//! phone puts in the provisioning message, and there is no forward-secrecy token.
//!
//! Reading is lenient, as in faro: a small subset of `Backups.proto` decoded with prost,
//! so fields and frame kinds that newer phones add are counted and skipped, never
//! rejected. libsignal's own validator rejects them, so it can't be used here.
//!
//! **Only counts come out.** No message text, name, phone number or key is decoded:
//! every message this reader doesn't need is an empty prost message, so prost skips its
//! bytes without copying them.

use std::collections::{BTreeMap, HashSet};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};

use aes::cipher::{BlockModeDecrypt as _, KeyIvInit as _};
use hkdf::Hkdf;
use hmac::{KeyInit as _, Mac as _};
use presage::libsignal_service::libsignal_account_keys::BackupKey;
use presage::libsignal_service::protocol::Aci;
use prost::Message as _;
use sha2::Sha256;
use zeroize::Zeroizing;

/// The magic number that starts an archive with an unencrypted metadata header.
const MAGIC: &[u8; 8] = b"SBACKUP\x01";
/// HKDF info label without a forward-secrecy token (Link & Sync uses this one).
const INFO_LEGACY: &[u8] = b"20241007_SIGNAL_BACKUP_ENCRYPT_MESSAGE_BACKUP:";
/// HKDF info label with a forward-secrecy token.
const INFO_FORWARD_SECRECY: &[u8] = b"20250708_SIGNAL_BACKUP_ENCRYPT_MESSAGE_BACKUP:";
/// libsignal's bound on the metadata header, read before the HMAC is checked.
const MAX_METADATA_BYTES: u64 = 16 * 1024;
/// The IV in front of the ciphertext.
const IV_BYTES: usize = 16;
/// The HMAC-SHA256 at the end.
const HMAC_BYTES: usize = 32;

/// The largest archive Lunfa downloads and decrypts. It is held in memory whole.
pub(crate) const MAX_ARCHIVE_BYTES: u64 = 2 << 30;
/// The most decompressed bytes read from one archive, against decompression bombs.
const MAX_PLAIN_BYTES: u64 = 16 << 30;
/// The largest single frame accepted. Real frames are a few KiB at most.
const MAX_FRAME_BYTES: u64 = 16 << 20;
/// Bytes read at a time while authenticating and decrypting (a multiple of the AES block).
const CHUNK_BYTES: usize = 64 * 1024;
/// The AES block size.
const BLOCK_BYTES: usize = 16;
/// The same sizes as file offsets.
const IV_LEN: u64 = 16;
const HMAC_LEN: u64 = 32;
const BLOCK_LEN: u64 = 16;
/// The most bytes the unencrypted header can take: the magic, a varint, the metadata.
const HEADER_MAX: u64 = 8 + 10 + MAX_METADATA_BYTES;

type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;
type HmacSha256 = hmac::Hmac<Sha256>;

/// Why an archive could not be read. Never carries archive content.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// Bigger than Lunfa downloads and decrypts (2 GiB).
    #[error("the archive is larger than {} MiB", MAX_ARCHIVE_BYTES >> 20)]
    TooLarge,
    /// The unencrypted header is malformed.
    #[error("the archive's header is malformed")]
    Header,
    /// The HMAC does not match: the wrong key, or a damaged download.
    #[error("the archive failed authentication: wrong key, or a damaged download")]
    Authentication,
    /// The HMAC matched but the ciphertext did not decrypt (bad padding).
    #[error("the archive could not be decrypted")]
    Decrypt,
    /// The decrypted bytes are not a valid gzip stream.
    #[error("the archive could not be decompressed: {0}")]
    Decompress(io::Error),
    /// The decompressed bytes are not a valid frame stream.
    #[error("the archive's frames are malformed: {0}")]
    Frames(&'static str),
}

/// The two keys that authenticate and decrypt one archive. Wiped when dropped.
pub(crate) struct ArchiveKeys {
    hmac: Zeroizing<[u8; 32]>,
    aes: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for ArchiveKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ArchiveKeys(..)")
    }
}

impl ArchiveKeys {
    /// The keys for an archive made with `backup_key` for account `aci`, as libsignal's
    /// `MessageBackupKey::derive` makes them. Link & Sync passes the provisioning
    /// message's `ephemeral_backup_key` and no forward-secrecy token.
    pub(crate) fn derive(
        backup_key: &[u8; 32],
        aci: &Aci,
        forward_secrecy_token: Option<&[u8; 32]>,
    ) -> Self {
        let backup_key_v1: BackupKey = BackupKey(*backup_key);
        let backup_id = backup_key_v1.derive_backup_id(aci);
        let (salt, info) = match forward_secrecy_token {
            Some(token) => (Some(&token[..]), INFO_FORWARD_SECRECY),
            None => (None, INFO_LEGACY),
        };
        let mut okm = Zeroizing::new([0_u8; 64]);
        let mut hmac = Zeroizing::new([0_u8; 32]);
        let mut aes = Zeroizing::new([0_u8; 32]);
        // `expand_multi_info` fails only when asked for more than 255 hash lengths.
        if Hkdf::<Sha256>::new(salt, backup_key)
            .expand_multi_info(&[info, &backup_id.0], okm.as_mut_slice())
            .is_ok()
        {
            let (first, second) = okm.split_at(32);
            hmac.copy_from_slice(first);
            aes.copy_from_slice(second);
        }
        Self { hmac, aes }
    }

    /// `aes || hmac`, the layout libsignal-service's attachment cipher takes: a backup
    /// made by Lunfa is encrypted with it (`src/backup/write.rs`), and the tests encrypt
    /// with it, so decrypting is checked against another implementation.
    pub(crate) fn cipher_key(&self) -> Zeroizing<[u8; 64]> {
        let mut key = Zeroizing::new([0_u8; 64]);
        let (aes, hmac) = key.split_at_mut(32);
        aes.copy_from_slice(self.aes.as_slice());
        hmac.copy_from_slice(self.hmac.as_slice());
        key
    }
}

/// Counts from one archive. Only counts: nothing here can identify a person or quote a
/// message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveSummary {
    /// The `Backups.proto` version the phone wrote.
    pub version: u64,
    /// The archive's size as downloaded.
    pub encrypted_bytes: u64,
    /// The frame stream's size after decompression.
    pub plain_bytes: u64,
    /// Every frame, by kind (`account`, `recipient`, `chat`, `chat_item`, …). `unknown`
    /// is a kind this reader does not know, or an empty frame.
    pub frames: BTreeMap<&'static str, u64>,
    /// Recipients by kind (`contact`, `group`, `self`, …, `unknown`).
    pub recipients: BTreeMap<&'static str, u64>,
    /// Chats (conversations), one per `Chat` frame.
    pub chats: u64,
    /// Chats with at least one item.
    pub chats_with_items: u64,
    /// Chat items: messages, plus updates such as "the timer changed".
    pub items: u64,
    /// Chat items by kind (`standard_message`, `update_message`, …, `unknown`).
    pub item_kinds: BTreeMap<&'static str, u64>,
    /// Chat items by direction (`incoming`, `outgoing`, `directionless`, `unknown`).
    pub directions: BTreeMap<&'static str, u64>,
    /// Chat items that were edited (they carry earlier revisions).
    pub edited: u64,
    /// Chat items whose chat is not in the archive. Should be zero.
    pub orphan_items: u64,
}

impl ArchiveSummary {
    /// Chat items that are messages someone wrote: everything but chat updates
    /// (group changes, timer changes, calls and the like).
    #[must_use]
    pub fn messages(&self) -> u64 {
        let updates = self.item_kinds.get("update_message").copied().unwrap_or(0);
        self.items.saturating_sub(updates)
    }
}

/// Authenticates, decrypts and reads an archive downloaded from the transit CDN: what
/// the transfer does before importing, in one call for the tests.
#[cfg(test)]
pub(crate) fn read(encrypted: Vec<u8>, keys: &ArchiveKeys) -> Result<ArchiveSummary, ArchiveError> {
    let encrypted_bytes = u64::try_from(encrypted.len()).map_err(|_| ArchiveError::TooLarge)?;
    let compressed = decrypt(io::Cursor::new(encrypted), keys)?;
    let mut summary = summarize(compressed)?;
    summary.encrypted_bytes = encrypted_bytes;
    Ok(summary)
}

/// Authenticates an archive and returns its gzip stream, decrypted as it is read.
///
/// Two passes over `source`, so the archive is never held whole: the first checks the
/// HMAC over the whole file, and only then does the second decrypt, so nothing
/// unauthenticated comes out. `source` must not change between them (the transfer's
/// own file in the account directory, or bytes in memory).
pub(crate) fn decrypt<R: Read + Seek>(
    source: R,
    keys: &ArchiveKeys,
) -> Result<impl Read + use<R>, ArchiveError> {
    decrypt_unless(source, keys, &AtomicBool::new(false))
}

/// [`decrypt`], giving up between chunks of its HMAC pass once `stop` is set (a backup
/// import was cancelled: the pass reads the whole file, off the core's thread).
pub(crate) fn decrypt_unless<R: Read + Seek>(
    mut source: R,
    keys: &ArchiveKeys,
    stop: &AtomicBool,
) -> Result<impl Read + use<R>, ArchiveError> {
    let io_failed = |err: io::Error| ArchiveError::Decompress(err);
    let total = source.seek(SeekFrom::End(0)).map_err(io_failed)?;
    if total > MAX_ARCHIVE_BYTES {
        return Err(ArchiveError::TooLarge);
    }
    source.seek(SeekFrom::Start(0)).map_err(io_failed)?;
    let mut head = Vec::new();
    (&mut source)
        .take(HEADER_MAX)
        .read_to_end(&mut head)
        .map_err(io_failed)?;
    let header = u64::try_from(header_len(&head)?).map_err(|_| ArchiveError::Header)?;
    let body = total.saturating_sub(header);
    // The IV, at least one AES block, and the HMAC.
    if body < IV_LEN + BLOCK_LEN + HMAC_LEN {
        return Err(ArchiveError::Authentication);
    }
    let ciphertext = body - IV_LEN - HMAC_LEN;

    // Pass 1: the HMAC over the IV and the ciphertext.
    source.seek(SeekFrom::Start(header)).map_err(io_failed)?;
    let mut mac = HmacSha256::new_from_slice(keys.hmac.as_slice())
        .map_err(|_| ArchiveError::Authentication)?;
    let mut covered = (&mut source).take(body - HMAC_LEN);
    let mut chunk = vec![0_u8; CHUNK_BYTES];
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(ArchiveError::Decompress(io::Error::other(
                "the import was cancelled",
            )));
        }
        let n = covered.read(&mut chunk).map_err(io_failed)?;
        if n == 0 {
            break;
        }
        mac.update(chunk.get(..n).unwrap_or_default());
    }
    if covered.limit() != 0 {
        return Err(ArchiveError::Authentication);
    }
    let mut theirs = [0_u8; HMAC_BYTES];
    source.read_exact(&mut theirs).map_err(io_failed)?;
    mac.verify_slice(&theirs)
        .map_err(|_| ArchiveError::Authentication)?;
    if !ciphertext.is_multiple_of(BLOCK_LEN) {
        return Err(ArchiveError::Decrypt);
    }

    // Pass 2: decrypt.
    source.seek(SeekFrom::Start(header)).map_err(io_failed)?;
    let mut iv = [0_u8; IV_BYTES];
    source.read_exact(&mut iv).map_err(io_failed)?;
    let cipher = Aes256CbcDec::new_from_slices(keys.aes.as_slice(), &iv)
        .map_err(|_| ArchiveError::Decrypt)?;
    Ok(CbcReader {
        inner: source.take(ciphertext),
        cipher,
        out: Zeroizing::new(Vec::with_capacity(CHUNK_BYTES)),
        pos: 0,
        held: None,
        done: false,
    })
}

/// AES-256-CBC with PKCS#7 padding, decrypted as it is read. Holds back the last block
/// it decrypted until it knows whether it is the final one, which carries the padding.
struct CbcReader<R> {
    inner: io::Take<R>,
    cipher: Aes256CbcDec,
    /// Plain bytes ready to hand out, from `pos`.
    out: Zeroizing<Vec<u8>>,
    pos: usize,
    held: Option<Zeroizing<[u8; BLOCK_BYTES]>>,
    done: bool,
}

impl<R: Read> CbcReader<R> {
    /// Decrypts the next chunk into `out`.
    fn refill(&mut self) -> io::Result<()> {
        let mut chunk = Zeroizing::new(vec![0_u8; CHUNK_BYTES]);
        let mut filled = 0;
        while filled < CHUNK_BYTES {
            let n = self
                .inner
                .read(chunk.get_mut(filled..).unwrap_or_default())?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        self.out.clear();
        self.pos = 0;
        if filled == 0 {
            // The end: the held block is the last one, and carries the padding.
            let last = self
                .held
                .take()
                .ok_or_else(|| io::Error::other("the archive has no ciphertext"))?;
            let bad_padding = || io::Error::other("the archive's padding is invalid");
            let pad = last.last().copied().ok_or_else(bad_padding)?;
            let keep = BLOCK_BYTES
                .checked_sub(usize::from(pad))
                .filter(|_| pad > 0)
                .ok_or_else(bad_padding)?;
            let (plain, padding) = last.split_at(keep);
            if padding.iter().any(|b| *b != pad) {
                return Err(bad_padding());
            }
            self.out.extend_from_slice(plain);
            self.done = true;
            return Ok(());
        }
        if filled % BLOCK_BYTES != 0 {
            return Err(io::Error::other("the archive's ciphertext is cut short"));
        }
        if let Some(held) = self.held.take() {
            self.out.extend_from_slice(held.as_slice());
        }
        let blocks = chunk.get_mut(..filled).unwrap_or_default();
        // `filled` is a whole number of blocks (checked above).
        for block in blocks.as_chunks_mut::<BLOCK_BYTES>().0 {
            self.cipher.decrypt_block(block.into());
        }
        let (rest, last) = blocks.split_at(filled - BLOCK_BYTES);
        self.out.extend_from_slice(rest);
        let mut held = Zeroizing::new([0_u8; BLOCK_BYTES]);
        held.copy_from_slice(last);
        self.held = Some(held);
        Ok(())
    }
}

impl<R: Read> Read for CbcReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.out.len() {
            if self.done {
                return Ok(0);
            }
            self.refill()?;
        }
        let ready = self.out.get(self.pos..).unwrap_or_default();
        let n = ready.len().min(buf.len());
        buf.get_mut(..n)
            .unwrap_or_default()
            .copy_from_slice(ready.get(..n).unwrap_or_default());
        self.pos += n;
        Ok(n)
    }
}

/// How many bytes the unencrypted header takes: 0 if there is none. The metadata in it
/// (forward-secrecy material) is not needed to decrypt, and Link & Sync has none.
fn header_len(bytes: &[u8]) -> Result<usize, ArchiveError> {
    let Some(mut rest) = bytes.strip_prefix(MAGIC.as_slice()) else {
        return Ok(0);
    };
    let before = rest.len();
    let len = prost::encoding::decode_varint(&mut rest).map_err(|_| ArchiveError::Header)?;
    if len > MAX_METADATA_BYTES {
        return Err(ArchiveError::Header);
    }
    let len = usize::try_from(len).map_err(|_| ArchiveError::Header)?;
    let total = MAGIC
        .len()
        .checked_add(before.saturating_sub(rest.len()))
        .and_then(|n| n.checked_add(len))
        .ok_or(ArchiveError::Header)?;
    if total > bytes.len() {
        return Err(ArchiveError::Header);
    }
    Ok(total)
}

/// Decompresses a decrypted archive and counts its frames.
pub(crate) fn summarize(compressed: impl Read) -> Result<ArchiveSummary, ArchiveError> {
    let mut frames = FrameReader::new(compressed)?;
    let mut counter = Counter::default();
    while let Some(frame) = frames.next_frame()? {
        let frame = proto::Frame::decode(frame.as_slice())
            .map_err(|_| ArchiveError::Frames("a frame does not decode"))?;
        counter.frame(frame);
    }
    let mut summary = counter.finish();
    summary.version = frames.version;
    summary.plain_bytes = frames.plain_bytes();
    Ok(summary)
}

/// The frames of a decrypted archive, one at a time, decompressed as they are read.
///
/// Reads one gzip member and stops: phones pad the compressed stream with zeros before
/// encrypting it (libsignal's `src/padding.rs`), and those must be ignored.
pub(crate) struct FrameReader<R> {
    reader: BufReader<Limited<flate2::read::GzDecoder<R>>>,
    /// The `Backups.proto` version the phone wrote (from `BackupInfo`).
    pub(crate) version: u64,
}

impl<R: Read> FrameReader<R> {
    /// Reads the `BackupInfo` frame and stops before the first `Frame`.
    pub(crate) fn new(compressed: R) -> Result<Self, ArchiveError> {
        let gunzip = flate2::read::GzDecoder::new(compressed);
        let mut reader = BufReader::new(Limited {
            inner: gunzip,
            left: MAX_PLAIN_BYTES,
            read: 0,
        });
        let info = next_frame(&mut reader)?.ok_or(ArchiveError::Frames("no BackupInfo"))?;
        let info = proto::BackupInfo::decode(info.as_slice())
            .map_err(|_| ArchiveError::Frames("BackupInfo does not decode"))?;
        Ok(Self {
            reader,
            version: info.version,
        })
    }

    /// The next encoded `Frame`, or `None` at the end.
    pub(crate) fn next_frame(&mut self) -> Result<Option<Vec<u8>>, ArchiveError> {
        next_frame(&mut self.reader)
    }

    /// Decompressed bytes read so far.
    pub(crate) fn plain_bytes(&self) -> u64 {
        self.reader.get_ref().read
    }
}

/// The next varint-delimited frame, or `None` at the end of the stream.
fn next_frame(reader: &mut impl io::BufRead) -> Result<Option<Vec<u8>>, ArchiveError> {
    let Some(len) = read_varint(reader)? else {
        return Ok(None);
    };
    if len > MAX_FRAME_BYTES {
        return Err(ArchiveError::Frames("a frame is too large"));
    }
    let len = usize::try_from(len).map_err(|_| ArchiveError::Frames("a frame is too large"))?;
    let mut frame = vec![0_u8; len];
    reader
        .read_exact(&mut frame)
        .map_err(|err| match err.kind() {
            io::ErrorKind::UnexpectedEof => ArchiveError::Frames("the last frame is cut short"),
            _ => ArchiveError::Decompress(err),
        })?;
    Ok(Some(frame))
}

/// A protobuf varint, or `None` at a clean end of the stream.
fn read_varint(reader: &mut impl io::BufRead) -> Result<Option<u64>, ArchiveError> {
    let mut value = 0_u64;
    for index in 0..10_u32 {
        let byte = match reader.fill_buf().map_err(ArchiveError::Decompress)? {
            [] if index == 0 => return Ok(None),
            [] => return Err(ArchiveError::Frames("a frame length is cut short")),
            [first, ..] => *first,
        };
        reader.consume(1);
        value |= u64::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Ok(Some(value));
        }
    }
    Err(ArchiveError::Frames("a frame length is not a valid varint"))
}

/// Reads at most `left` bytes, then fails: bounds what a decompression bomb costs.
struct Limited<R> {
    inner: R,
    left: u64,
    read: u64,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let counted = u64::try_from(n).map_err(io::Error::other)?;
        self.left = self
            .left
            .checked_sub(counted)
            .ok_or_else(|| io::Error::other("the archive decompresses to too much data"))?;
        self.read = self.read.saturating_add(counted);
        Ok(n)
    }
}

/// Tallies frames as they stream past.
#[derive(Default)]
struct Counter {
    frames: BTreeMap<&'static str, u64>,
    recipients: BTreeMap<&'static str, u64>,
    chats: HashSet<u64>,
    chats_with_items: HashSet<u64>,
    items: u64,
    item_kinds: BTreeMap<&'static str, u64>,
    directions: BTreeMap<&'static str, u64>,
    edited: u64,
    orphan_items: u64,
}

fn bump(map: &mut BTreeMap<&'static str, u64>, key: &'static str) {
    let count = map.entry(key).or_default();
    *count = count.saturating_add(1);
}

impl Counter {
    fn frame(&mut self, frame: proto::Frame) {
        use proto::frame::Item;
        let kind = match frame.item {
            None => "unknown",
            Some(Item::Account(_)) => "account",
            Some(Item::Recipient(recipient)) => {
                bump(&mut self.recipients, recipient.kind());
                "recipient"
            }
            Some(Item::Chat(chat)) => {
                // A repeated id would be a broken archive; count each id once.
                self.chats.insert(chat.id);
                "chat"
            }
            Some(Item::ChatItem(item)) => {
                self.item(&item);
                "chat_item"
            }
            Some(Item::InstalledStickerPack(_)) => "installed_sticker_pack",
            Some(Item::AdHocCall(_)) => "ad_hoc_call",
            Some(Item::NotificationProfile(_)) => "notification_profile",
            Some(Item::ChatFolder(_)) => "chat_folder",
            Some(Item::HiddenStickerPack(_)) => "hidden_sticker_pack",
            Some(Item::FavoriteStickerList(_)) => "favorite_sticker_list",
        };
        bump(&mut self.frames, kind);
    }

    fn item(&mut self, item: &proto::ChatItem) {
        self.items = self.items.saturating_add(1);
        bump(&mut self.item_kinds, item.kind());
        bump(&mut self.directions, item.direction());
        if !item.revisions.is_empty() {
            self.edited = self.edited.saturating_add(1);
        }
        // Frames that are referred to come first, so a chat is known before its items.
        if self.chats.contains(&item.chat_id) {
            self.chats_with_items.insert(item.chat_id);
        } else {
            self.orphan_items = self.orphan_items.saturating_add(1);
        }
    }

    fn finish(self) -> ArchiveSummary {
        let count = |set: &HashSet<u64>| u64::try_from(set.len()).unwrap_or(u64::MAX);
        ArchiveSummary {
            frames: self.frames,
            recipients: self.recipients,
            chats: count(&self.chats),
            chats_with_items: count(&self.chats_with_items),
            items: self.items,
            item_kinds: self.item_kinds,
            directions: self.directions,
            edited: self.edited,
            orphan_items: self.orphan_items,
            ..ArchiveSummary::default()
        }
    }
}

/// The subset of `Backups.proto` that counting needs, with the field numbers of Signal
/// Desktop's `protos/Backups.proto` (rev c1bd1e3). Every message only counted is
/// [`proto::Opaque`]: prost skips its fields without reading them.
mod proto {
    /// Any message whose content this reader does not look at.
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Opaque {}

    /// The first frame of every archive.
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct BackupInfo {
        #[prost(uint64, tag = "1")]
        pub(super) version: u64,
    }

    /// One frame after [`BackupInfo`].
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Frame {
        #[prost(oneof = "frame::Item", tags = "1, 2, 3, 4, 5, 6, 7, 8, 9, 10")]
        pub(super) item: Option<frame::Item>,
    }

    pub(super) mod frame {
        /// `Frame.item`.
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Item {
            #[prost(message, tag = "1")]
            Account(super::Opaque),
            #[prost(message, tag = "2")]
            Recipient(super::Recipient),
            #[prost(message, tag = "3")]
            Chat(super::Chat),
            #[prost(message, tag = "4")]
            ChatItem(super::ChatItem),
            #[prost(message, tag = "5")]
            InstalledStickerPack(super::Opaque),
            #[prost(message, tag = "6")]
            AdHocCall(super::Opaque),
            #[prost(message, tag = "7")]
            NotificationProfile(super::Opaque),
            #[prost(message, tag = "8")]
            ChatFolder(super::Opaque),
            #[prost(message, tag = "9")]
            HiddenStickerPack(super::Opaque),
            #[prost(message, tag = "10")]
            FavoriteStickerList(super::Opaque),
        }
    }

    /// A contact, group, list or ourselves. Only its kind is read.
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Recipient {
        #[prost(oneof = "recipient::Destination", tags = "2, 3, 4, 5, 6, 7")]
        pub(super) destination: Option<recipient::Destination>,
    }

    pub(super) mod recipient {
        /// `Recipient.destination`.
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Destination {
            #[prost(message, tag = "2")]
            Contact(super::Opaque),
            #[prost(message, tag = "3")]
            Group(super::Opaque),
            #[prost(message, tag = "4")]
            DistributionList(super::Opaque),
            #[prost(message, tag = "5")]
            SelfRecipient(super::Opaque),
            #[prost(message, tag = "6")]
            ReleaseNotes(super::Opaque),
            #[prost(message, tag = "7")]
            CallLink(super::Opaque),
        }
    }

    impl Recipient {
        pub(super) fn kind(&self) -> &'static str {
            use recipient::Destination;
            match self.destination {
                None => "unknown",
                Some(Destination::Contact(_)) => "contact",
                Some(Destination::Group(_)) => "group",
                Some(Destination::DistributionList(_)) => "distribution_list",
                Some(Destination::SelfRecipient(_)) => "self",
                Some(Destination::ReleaseNotes(_)) => "release_notes",
                Some(Destination::CallLink(_)) => "call_link",
            }
        }
    }

    /// A conversation.
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct Chat {
        #[prost(uint64, tag = "1")]
        pub(super) id: u64,
    }

    /// A message or a chat update. Its content is never read.
    #[derive(Clone, PartialEq, prost::Message)]
    pub(super) struct ChatItem {
        #[prost(uint64, tag = "1")]
        pub(super) chat_id: u64,
        #[prost(message, repeated, tag = "6")]
        pub(super) revisions: Vec<Opaque>,
        #[prost(oneof = "chat_item::Direction", tags = "8, 9, 10")]
        pub(super) direction: Option<chat_item::Direction>,
        #[prost(
            oneof = "chat_item::Item",
            tags = "11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 22"
        )]
        pub(super) item: Option<chat_item::Item>,
    }

    pub(super) mod chat_item {
        /// `ChatItem.directionalDetails`.
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Direction {
            #[prost(message, tag = "8")]
            Incoming(super::Opaque),
            #[prost(message, tag = "9")]
            Outgoing(super::Opaque),
            #[prost(message, tag = "10")]
            Directionless(super::Opaque),
        }

        /// `ChatItem.item`.
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub(in super::super) enum Item {
            #[prost(message, tag = "11")]
            StandardMessage(super::Opaque),
            #[prost(message, tag = "12")]
            ContactMessage(super::Opaque),
            #[prost(message, tag = "13")]
            StickerMessage(super::Opaque),
            #[prost(message, tag = "14")]
            RemoteDeletedMessage(super::Opaque),
            #[prost(message, tag = "15")]
            UpdateMessage(super::Opaque),
            #[prost(message, tag = "16")]
            PaymentNotification(super::Opaque),
            #[prost(message, tag = "17")]
            GiftBadge(super::Opaque),
            #[prost(message, tag = "18")]
            ViewOnceMessage(super::Opaque),
            #[prost(message, tag = "19")]
            DirectStoryReplyMessage(super::Opaque),
            #[prost(message, tag = "20")]
            Poll(super::Opaque),
            #[prost(message, tag = "22")]
            AdminDeletedMessage(super::Opaque),
        }
    }

    impl ChatItem {
        pub(super) fn kind(&self) -> &'static str {
            use chat_item::Item;
            match self.item {
                None => "unknown",
                Some(Item::StandardMessage(_)) => "standard_message",
                Some(Item::ContactMessage(_)) => "contact_message",
                Some(Item::StickerMessage(_)) => "sticker_message",
                Some(Item::RemoteDeletedMessage(_)) => "remote_deleted_message",
                Some(Item::UpdateMessage(_)) => "update_message",
                Some(Item::PaymentNotification(_)) => "payment_notification",
                Some(Item::GiftBadge(_)) => "gift_badge",
                Some(Item::ViewOnceMessage(_)) => "view_once_message",
                Some(Item::DirectStoryReplyMessage(_)) => "direct_story_reply_message",
                Some(Item::Poll(_)) => "poll",
                Some(Item::AdminDeletedMessage(_)) => "admin_deleted_message",
            }
        }

        pub(super) fn direction(&self) -> &'static str {
            use chat_item::Direction;
            match self.direction {
                None => "unknown",
                Some(Direction::Incoming(_)) => "incoming",
                Some(Direction::Outgoing(_)) => "outgoing",
                Some(Direction::Directionless(_)) => "directionless",
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use presage::libsignal_service::attachment_cipher::encrypt_in_place;
    use presage::libsignal_service::libsignal_account_keys::AccountEntropyPool;

    use super::*;

    // libsignal's test vectors (`rust/message-backup/tests/test_cases.rs` at tag
    // v0.108.2): a fake account entropy pool and ACI, and the forward-secrecy token used
    // for the non-legacy files. See testdata/backup/README.md.
    /// "m" 64 times.
    const AEP: &str = "mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm";
    const ACI_BYTES: [u8; 16] = [0x11; 16];
    const FORWARD_SECRECY_TOKEN: [u8; 32] = [0xAB; 32];
    const LEGACY: &[u8] = include_bytes!("../testdata/backup/legacy-account.binproto.encrypted");
    const NEW: &[u8] = include_bytes!("../testdata/backup/new-account.binproto.encrypted");

    // libsignal's `src/key.rs` vectors: another fake pool and ACI, and the keys they give.
    const KEY_AEP: &str = "dtjs858asj6tv0jzsqrsmj0ubp335pisj98e9ssnss8myoc08drhtcktyawvx45l";
    const KEY_ACI: [u8; 16] = [
        0x65, 0x9a, 0xa5, 0xf4, 0xa2, 0x8d, 0xfc, 0xc1, 0x1e, 0xa1, 0xb9, 0x97, 0x53, 0x7a, 0x3d,
        0x95,
    ];
    const KEY_TOKEN: &[u8; 32] = b"i pass the knife to the axolotl!";
    const KEY_HMAC: &str = "20e6ab57b87e051f3e695e953cf8a261dd307e4f92ae2921673f1d397e07887b";
    const KEY_AES: &str = "602af6ecfc09d695a8d58da9f18225e967979c5e03543ca0224a03cca3d9735e";
    const KEY_HMAC_LEGACY: &str =
        "f425e22a607c529717e1e1b29f9fe139f9d1c7e7d01e371c7753c544a3026649";
    const KEY_AES_LEGACY: &str = "e143f4ad5668d8bfed2f88562f0693f53bda2c0e55c9d71730f30e24695fd6df";

    fn backup_key(aep: &str) -> [u8; 32] {
        let pool: AccountEntropyPool = aep.parse().unwrap();
        BackupKey::derive_from_account_entropy_pool(&pool).0
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn keys_match_libsignals_vectors() {
        let key = backup_key(KEY_AEP);
        let aci = Aci::from_uuid_bytes(KEY_ACI);

        let legacy = ArchiveKeys::derive(&key, &aci, None);
        assert_eq!(hex(legacy.hmac.as_slice()), KEY_HMAC_LEGACY);
        assert_eq!(hex(legacy.aes.as_slice()), KEY_AES_LEGACY);

        let forward = ArchiveKeys::derive(&key, &aci, Some(KEY_TOKEN));
        assert_eq!(hex(forward.hmac.as_slice()), KEY_HMAC);
        assert_eq!(hex(forward.aes.as_slice()), KEY_AES);
    }

    #[test]
    fn keys_are_not_printed() {
        let keys = ArchiveKeys::derive(&[7; 32], &Aci::from_uuid_bytes([1; 16]), None);
        assert_eq!(format!("{keys:?}"), "ArchiveKeys(..)");
    }

    #[test]
    fn libsignals_legacy_archive_decrypts_and_counts() {
        // Its source: BackupInfo v1, account data, the self recipient and its chat.
        let keys = ArchiveKeys::derive(&backup_key(AEP), &Aci::from_uuid_bytes(ACI_BYTES), None);
        let summary = read(LEGACY.to_vec(), &keys).unwrap();
        assert_eq!(summary.version, 1);
        assert_eq!(summary.encrypted_bytes, 592);
        assert_eq!(
            summary.frames,
            BTreeMap::from([("account", 1), ("chat", 1), ("recipient", 1)])
        );
        assert_eq!(summary.recipients, BTreeMap::from([("self", 1)]));
        assert_eq!(
            (summary.chats, summary.items, summary.messages()),
            (1, 0, 0)
        );
    }

    #[test]
    fn libsignals_forward_secrecy_archive_skips_its_header() {
        let keys = ArchiveKeys::derive(
            &backup_key(AEP),
            &Aci::from_uuid_bytes(ACI_BYTES),
            Some(&FORWARD_SECRECY_TOKEN),
        );
        assert!(NEW.starts_with(MAGIC));
        let summary = read(NEW.to_vec(), &keys).unwrap();
        assert_eq!(summary.version, 1);
        assert_eq!(summary.frames.get("account"), Some(&1));
        assert_eq!(summary.recipients.get("self"), Some(&1));
    }

    #[test]
    fn the_wrong_key_or_aci_fails_authentication() {
        let wrong_aci = ArchiveKeys::derive(&backup_key(AEP), &Aci::from_uuid_bytes([2; 16]), None);
        assert!(matches!(
            read(LEGACY.to_vec(), &wrong_aci),
            Err(ArchiveError::Authentication)
        ));
        let wrong_key = ArchiveKeys::derive(&[0; 32], &Aci::from_uuid_bytes(ACI_BYTES), None);
        assert!(matches!(
            read(LEGACY.to_vec(), &wrong_key),
            Err(ArchiveError::Authentication)
        ));
    }

    #[test]
    fn a_damaged_or_short_archive_fails_authentication() {
        let keys = ArchiveKeys::derive(&backup_key(AEP), &Aci::from_uuid_bytes(ACI_BYTES), None);
        let mut flipped = LEGACY.to_vec();
        if let Some(byte) = flipped.get_mut(40) {
            *byte ^= 1;
        }
        assert!(matches!(
            read(flipped, &keys),
            Err(ArchiveError::Authentication)
        ));
        let short = LEGACY.get(..60).unwrap().to_vec();
        assert!(matches!(
            read(short, &keys),
            Err(ArchiveError::Authentication)
        ));
        assert!(matches!(
            read(Vec::new(), &keys),
            Err(ArchiveError::Authentication)
        ));
    }

    #[test]
    fn a_malformed_header_is_refused() {
        let keys = ArchiveKeys::derive(&[1; 32], &Aci::from_uuid_bytes([1; 16]), None);
        let mut too_long = MAGIC.to_vec();
        prost::encoding::encode_varint(MAX_METADATA_BYTES + 1, &mut too_long);
        assert!(matches!(read(too_long, &keys), Err(ArchiveError::Header)));
        let mut past_the_end = MAGIC.to_vec();
        prost::encoding::encode_varint(100, &mut past_the_end);
        assert!(matches!(
            read(past_the_end, &keys),
            Err(ArchiveError::Header)
        ));
    }

    // A synthetic archive, built field by field from Backups.proto's numbers, so the
    // test does not share the reader's own structs.

    /// A length-delimited field.
    fn field(out: &mut Vec<u8>, tag: u32, body: &[u8]) {
        prost::encoding::encode_key(tag, prost::encoding::WireType::LengthDelimited, out);
        prost::encoding::encode_varint(u64::try_from(body.len()).unwrap(), out);
        out.extend_from_slice(body);
    }

    /// A varint field.
    fn number(out: &mut Vec<u8>, tag: u32, value: u64) {
        prost::encoding::encode_key(tag, prost::encoding::WireType::Varint, out);
        prost::encoding::encode_varint(value, out);
    }

    fn frame(out: &mut Vec<u8>, kind: u32, body: &[u8]) {
        let mut frame = Vec::new();
        field(&mut frame, kind, body);
        delimited(out, &frame);
    }

    fn delimited(out: &mut Vec<u8>, message: &[u8]) {
        prost::encoding::encode_varint(u64::try_from(message.len()).unwrap(), out);
        out.extend_from_slice(message);
    }

    fn recipient(id: u64, kind: u32, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        number(&mut out, 1, id);
        field(&mut out, kind, body);
        out
    }

    fn chat(id: u64, recipient: u64) -> Vec<u8> {
        let mut out = Vec::new();
        number(&mut out, 1, id);
        number(&mut out, 2, recipient);
        number(&mut out, 3, 1); // archived
        out
    }

    /// A chat item; `direction` 8, 9 or 10 and `kind` from `ChatItem.item`.
    fn item(chat: u64, direction: u32, kind: u32, body: &[u8], revisions: usize) -> Vec<u8> {
        let mut out = Vec::new();
        number(&mut out, 1, chat);
        number(&mut out, 2, 2); // author
        number(&mut out, 3, 1_700_000_000_000); // dateSent
        for _ in 0..revisions {
            field(&mut out, 6, &[]);
        }
        field(&mut out, direction, &[]);
        field(&mut out, kind, body);
        out
    }

    /// `StandardMessage { text: Text { body } }`.
    fn standard(body: &str) -> Vec<u8> {
        let mut text = Vec::new();
        field(&mut text, 1, body.as_bytes());
        let mut message = Vec::new();
        field(&mut message, 2, &text);
        message
    }

    fn sample_frames() -> Vec<u8> {
        let mut out = Vec::new();
        let mut info = Vec::new();
        number(&mut info, 1, 1);
        number(&mut info, 2, 1_700_000_000_000);
        field(&mut info, 4, b"test 1.0");
        number(&mut info, 99, 7); // a field from the future
        delimited(&mut out, &info);

        let mut account = Vec::new();
        field(&mut account, 1, &[9; 32]); // profile key
        field(&mut account, 2, b"someone.01"); // username
        frame(&mut out, 1, &account);

        let mut contact = Vec::new();
        number(&mut contact, 4, 15_550_000_000); // e164
        frame(&mut out, 2, &recipient(1, 5, &[])); // self
        frame(&mut out, 2, &recipient(2, 2, &contact));
        frame(&mut out, 2, &recipient(3, 3, &[]));
        frame(&mut out, 2, &recipient(4, 42, &[])); // a destination from the future

        frame(&mut out, 3, &chat(10, 1));
        frame(&mut out, 3, &chat(11, 2));
        frame(&mut out, 3, &chat(12, 3)); // no items

        frame(&mut out, 4, &item(10, 9, 11, &standard("note to self"), 0));
        frame(&mut out, 4, &item(11, 8, 11, &standard("hello"), 2));
        frame(&mut out, 4, &item(11, 9, 11, &standard("hi"), 0));
        frame(&mut out, 4, &item(11, 8, 13, &[], 0)); // sticker
        frame(&mut out, 4, &item(11, 10, 15, &[], 0)); // update
        frame(&mut out, 4, &item(11, 8, 30, &[], 0)); // an item kind from the future
        frame(&mut out, 4, &item(99, 8, 11, &standard("lost"), 0)); // chat 99 is missing

        frame(&mut out, 5, &[]); // installed sticker pack
        frame(&mut out, 8, &[]); // chat folder
        frame(&mut out, 77, &[]); // a frame kind from the future
        out
    }

    fn gzip(plain: &[u8], padding: usize) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(plain).unwrap();
        let mut compressed = encoder.finish().unwrap();
        compressed.resize(compressed.len() + padding, 0);
        compressed
    }

    fn encrypt(compressed: Vec<u8>, keys: &ArchiveKeys) -> Vec<u8> {
        let mut data = compressed;
        encrypt_in_place([3; 16], *keys.cipher_key(), &mut data);
        data
    }

    fn sample_keys() -> ArchiveKeys {
        ArchiveKeys::derive(&[5; 32], &Aci::from_uuid_bytes([6; 16]), None)
    }

    #[test]
    fn a_synthetic_archive_is_counted() {
        let keys = sample_keys();
        let plain = sample_frames();
        let archive = encrypt(gzip(&plain, 0), &keys);
        let summary = read(archive.clone(), &keys).unwrap();

        assert_eq!(summary.version, 1);
        assert_eq!(
            summary.encrypted_bytes,
            u64::try_from(archive.len()).unwrap()
        );
        assert_eq!(summary.plain_bytes, u64::try_from(plain.len()).unwrap());
        assert_eq!(
            summary.frames,
            BTreeMap::from([
                ("account", 1),
                ("chat", 3),
                ("chat_folder", 1),
                ("chat_item", 7),
                ("installed_sticker_pack", 1),
                ("recipient", 4),
                ("unknown", 1),
            ])
        );
        assert_eq!(
            summary.recipients,
            BTreeMap::from([("contact", 1), ("group", 1), ("self", 1), ("unknown", 1)])
        );
        assert_eq!(summary.chats, 3);
        assert_eq!(summary.chats_with_items, 2);
        assert_eq!(summary.items, 7);
        assert_eq!(summary.messages(), 6);
        assert_eq!(
            summary.item_kinds,
            BTreeMap::from([
                ("standard_message", 4),
                ("sticker_message", 1),
                ("unknown", 1),
                ("update_message", 1),
            ])
        );
        assert_eq!(
            summary.directions,
            BTreeMap::from([("directionless", 1), ("incoming", 4), ("outgoing", 2)])
        );
        assert_eq!(summary.edited, 1);
        assert_eq!(summary.orphan_items, 1);
    }

    #[test]
    fn streaming_decryption_matches_the_plaintext_at_every_chunk_edge() {
        let keys = sample_keys();
        // Around one and two chunks, and the full padding block a multiple of 16 needs.
        for len in [
            1,
            15,
            16,
            17,
            CHUNK_BYTES - 16,
            CHUNK_BYTES - 1,
            CHUNK_BYTES,
            CHUNK_BYTES + 1,
            2 * CHUNK_BYTES + 5,
        ] {
            let plain: Vec<u8> = (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect();
            let archive = encrypt(plain.clone(), &keys);
            let mut out = Vec::new();
            decrypt(io::Cursor::new(archive), &keys)
                .unwrap()
                .read_to_end(&mut out)
                .unwrap();
            assert_eq!(out, plain, "length {len}");
        }
    }

    #[test]
    fn a_set_stop_flag_ends_the_hmac_pass() {
        let keys = sample_keys();
        let archive = encrypt(gzip(&sample_frames(), 0), &keys);
        let stop = AtomicBool::new(true);
        let ended = decrypt_unless(io::Cursor::new(archive.clone()), &keys, &stop);
        assert!(matches!(ended, Err(ArchiveError::Decompress(_))));
        stop.store(false, Ordering::Relaxed);
        assert!(decrypt_unless(io::Cursor::new(archive), &keys, &stop).is_ok());
    }

    #[test]
    fn an_archive_is_read_from_a_file_and_a_damaged_file_fails_authentication() {
        let keys = sample_keys();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.enc");
        let mut archive = encrypt(gzip(&sample_frames(), 0), &keys);
        std::fs::write(&path, &archive).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let summary = summarize(decrypt(file, &keys).unwrap()).unwrap();
        assert_eq!(summary.items, 7);

        // The last ciphertext byte, which only the HMAC pass sees before decrypting.
        let last = archive.len() - HMAC_BYTES - 1;
        if let Some(byte) = archive.get_mut(last) {
            *byte ^= 1;
        }
        std::fs::write(&path, &archive).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        assert!(matches!(
            decrypt(file, &keys).err(),
            Some(ArchiveError::Authentication)
        ));
    }

    #[test]
    fn zero_padding_after_the_gzip_stream_is_ignored() {
        let keys = sample_keys();
        let plain = sample_frames();
        let padded = read(encrypt(gzip(&plain, 4096), &keys), &keys).unwrap();
        let unpadded = read(encrypt(gzip(&plain, 0), &keys), &keys).unwrap();
        assert_eq!(padded.items, unpadded.items);
        assert_eq!(padded.frames, unpadded.frames);
    }

    #[test]
    fn a_cut_frame_stream_is_malformed_not_a_panic() {
        let plain = sample_frames();
        for cut in [1, 2, 10, plain.len() / 2, plain.len() - 1] {
            let result = summarize(&*gzip(plain.get(..cut).unwrap(), 0));
            assert!(
                matches!(result, Err(ArchiveError::Frames(_))),
                "cut at {cut}: {result:?}"
            );
        }
        assert!(matches!(
            summarize(&*gzip(&[], 0)),
            Err(ArchiveError::Frames("no BackupInfo"))
        ));
    }

    #[test]
    fn not_gzip_is_a_decompression_error() {
        assert!(matches!(
            summarize(&b"plainly not gzip at all"[..]),
            Err(ArchiveError::Decompress(_))
        ));
    }

    #[test]
    fn an_oversized_frame_length_is_refused() {
        let mut plain = Vec::new();
        prost::encoding::encode_varint(MAX_FRAME_BYTES + 1, &mut plain);
        assert!(matches!(
            summarize(&*gzip(&plain, 0)),
            Err(ArchiveError::Frames("a frame is too large"))
        ));
        let endless = [0xff_u8; 11];
        assert!(matches!(
            summarize(&*gzip(&endless, 0)),
            Err(ArchiveError::Frames(_))
        ));
    }

    #[test]
    fn the_summary_holds_no_content() {
        // Text, usernames and numbers in the archive never reach the summary.
        let keys = sample_keys();
        let summary = read(encrypt(gzip(&sample_frames(), 0), &keys), &keys).unwrap();
        let printed = format!("{summary:?}");
        for secret in [
            "note to self",
            "hello",
            "someone.01",
            "15550000000",
            "test 1.0",
        ] {
            assert!(!printed.contains(secret), "{secret} leaked: {printed}");
        }
    }
}
